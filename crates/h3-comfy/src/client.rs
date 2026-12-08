//! HTTP client for the ComfyUI endpoints the app uses.

use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::watch::WatchRules;

/// Errors from talking to ComfyUI.
#[derive(Debug, thiserror::Error)]
pub enum ComfyError {
    #[error("ComfyUI is not reachable at {url}: {source}")]
    Unreachable { url: String, source: reqwest::Error },
    #[error("ComfyUI returned HTTP {status} for {path}: {body}")]
    Status { status: u16, path: String, body: String },
    #[error("ComfyUI sent a response that could not be read for {path}: {source}")]
    Decode { path: String, source: reqwest::Error },
    /// ComfyUI refused the graph. `node_errors` holds its per node explanation.
    #[error("ComfyUI refused the workflow: {message}")]
    Queue { message: String, node_errors: Value },
    #[error("Workflow execution failed:
{0}")]
    Execution(String),
    #[error("The render was cancelled.")]
    Cancelled,
    #[error("Prompt {prompt_id} did not finish within {seconds:.0} seconds.")]
    Timeout { prompt_id: String, seconds: f64 },
    /// The ComfyUI that took the prompt can no longer finish it: it died, or it was restarted and does not have it.
    #[error("{0}")]
    Lost(String),
    /// ComfyUI's memory manager hit an access violation. The process may stay up, but must not render again until it is restarted.
    #[error("ComfyUI hit a comfy_aimdo access violation and must be restarted before it renders again.\n{0}")]
    Broken(String),
}

/// Subset of `GET /system_stats`.
#[derive(Debug, Clone, Deserialize)]
pub struct SystemStats {
    pub system: SystemInfo,
    #[serde(default)]
    pub devices: Vec<DeviceInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SystemInfo {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub comfyui_version: String,
    #[serde(default)]
    pub python_version: String,
    /// The command line ComfyUI was started with. Its first item is `main.py`.
    #[serde(default)]
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vram_total: u64,
    #[serde(default)]
    pub vram_free: u64,
}

/// Client bound to one ComfyUI base URL.
#[derive(Debug, Clone)]
pub struct ComfyClient {
    base: String,
    pub(crate) http: reqwest::Client,
    pub(crate) watch: WatchRules,
}

/// The HTTP client every `ComfyClient` shares. Building one sets up TLS and a connection pool, so it is done once and cloned (a clone is a
/// handle to the same pool). Idle connections are dropped well before ComfyUI's own keep-alive timeout closes them.
static SHARED_HTTP: OnceLock<reqwest::Client> = OnceLock::new();

fn shared_http() -> reqwest::Client {
    SHARED_HTTP
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(60))
                .pool_idle_timeout(Duration::from_secs(15))
                .build()
                .expect("reqwest client with static settings")
        })
        .clone()
}

impl ComfyClient {
    /// Create a client for `base_url` (for example `http://127.0.0.1:8188`).
    pub fn new(base_url: &str) -> Self {
        Self { base: base_url.trim_end_matches('/').to_string(), http: shared_http(), watch: WatchRules::default() }
    }

    /// The same client with other rules for when a wait gives up on ComfyUI.
    pub fn with_watch(mut self, rules: WatchRules) -> Self {
        self.watch = rules;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, ComfyError> {
        let url = format!("{}{}", self.base, path);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|source| ComfyError::Unreachable { url: self.base.clone(), source })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ComfyError::Status {
                status: status.as_u16(),
                path: path.to_string(),
                body: body.chars().take(500).collect(),
            });
        }
        resp.json::<T>()
            .await
            .map_err(|source| ComfyError::Decode { path: path.to_string(), source })
    }

    /// `GET path` as loose JSON.
    pub(crate) async fn get_value(&self, path: &str) -> Result<Value, ComfyError> {
        self.get_json(path).await
    }

    /// `POST path` with a JSON body (`Value::Null` sends no body). Returns the status and the response text, so the
    /// caller can read ComfyUI's own error explanation from a 400.
    pub(crate) async fn post_text(&self, path: &str, body: &Value) -> Result<(u16, String), ComfyError> {
        let url = format!("{}{}", self.base, path);
        let mut request = self.http.post(&url);
        if !body.is_null() {
            request = request.json(body);
        }
        let resp = request.send().await.map_err(|source| ComfyError::Unreachable { url: self.base.clone(), source })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, text))
    }

    /// `GET /internal/folder_paths`: absolute model and node folders. `None` on a ComfyUI that does not have it.
    pub async fn folder_paths(&self) -> Option<Value> {
        self.get_json::<Value>("/internal/folder_paths").await.ok()
    }

    /// `GET /system_stats`: health check, versions and GPU memory.
    pub async fn system_stats(&self) -> Result<SystemStats, ComfyError> {
        self.get_json("/system_stats").await
    }

    /// `GET /object_info/{class}`: one node class with its inputs. An empty object when ComfyUI has no such node.
    pub async fn object_info_for(&self, class_type: &str) -> Result<Value, ComfyError> {
        self.get_json(&format!("/object_info/{class_type}")).await
    }

    /// `GET /object_info`: every registered node class with its inputs.
    pub async fn object_info(&self) -> Result<Value, ComfyError> {
        self.get_json("/object_info").await
    }

    /// Whether the `nvidia-vfx` library (RTX Video Super Resolution) is installed in ComfyUI's Python, as the VRGDG node pack inside ComfyUI
    /// reports it in its custom node check. `None` when the pack does not say: it is not installed, it is older than the `nvidia_vfx` entry, or
    /// ComfyUI does not answer.
    pub async fn nvidia_vsr_installed(&self) -> Option<bool> {
        let status = self.get_json::<Value>("/vrgdg/video_builder/custom_nodes/status").await.ok()?;
        status.get("nodes")?.as_array()?.iter().find(|node| node["id"] == "nvidia_vfx")?.get("installed")?.as_bool()
    }
}
