//! First-run setup: what is ready, what is not and how to fix it, and saving the paths the app needs. `GET /setup/status`
//! checks the saved settings, `POST /setup/check` checks settings that are not saved yet, `PUT /setup/config` saves them.
//! Saved settings take effect after a restart, because the running API holds them.

use std::path::{Path as FsPath, PathBuf};
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use h3_comfy::{check_nodes, ComfyClient, Feature};
use h3_media::Tools;
use h3_project::builder_store::{load_comfy_api_key, save_comfy_api_key};
use h3_project::config::{load_hf_token, save_hf_token};
use h3_project::AppConfig;
use serde_json::{json, Value};

use crate::app::{blocking, body_object, Shared};
use crate::error::{success, ApiError, ApiResult};

/// The settings the setup can change.
const SETTINGS: [&str; 9] = [
    "comfy_url", "project_root", "ffmpeg_path", "ffprobe_path", "comfy_output_dir", "overlay_library_dir", "check_for_updates", "comfy_restart_after_crash", "comfy_start_file",
];

fn check(id: &str, label: &str, level: &str, detail: impl Into<String>, fix: &str) -> Value {
    json!({"id": id, "label": label, "level": level, "ok": level != "fail", "detail": detail.into(), "fix": fix})
}

/// The saved config with any of the sent settings applied.
fn with_overrides(base: &AppConfig, over: &serde_json::Map<String, Value>) -> Result<AppConfig, ApiError> {
    let mut cfg = base.clone();
    for (key, value) in over {
        if !SETTINGS.contains(&key.as_str()) {
            return Err(ApiError::validation(format!("Unknown setting '{key}'. Settings: {}.", SETTINGS.join(", "))));
        }
        if key == "check_for_updates" || key == "comfy_restart_after_crash" {
            let on = value.as_bool().ok_or_else(|| ApiError::validation(format!("{key} must be true or false.")))?;
            if key == "check_for_updates" {
                cfg.check_for_updates = on;
            } else {
                cfg.comfy_restart_after_crash = on;
            }
            continue;
        }
        let Some(text) = value.as_str() else {
            return Err(ApiError::validation(format!("{key} must be text.")));
        };
        let text = text.trim().to_string();
        match key.as_str() {
            "comfy_url" => {
                if !(text.starts_with("http://") || text.starts_with("https://")) {
                    return Err(ApiError::validation("comfy_url must start with http:// or https://, for example http://127.0.0.1:8188."));
                }
                cfg.comfy_url = text;
            }
            "project_root" => {
                if text.is_empty() {
                    return Err(ApiError::validation("project_root cannot be empty."));
                }
                cfg.project_root = PathBuf::from(text);
            }
            "ffmpeg_path" => cfg.ffmpeg_path = if text.is_empty() { "ffmpeg".into() } else { text },
            "ffprobe_path" => cfg.ffprobe_path = if text.is_empty() { "ffprobe".into() } else { text },
            "overlay_library_dir" => cfg.overlay_library_dir = text,
            "comfy_start_file" => cfg.comfy_start_file = text,
            _ => cfg.comfy_output_dir = text,
        }
    }
    cfg.llm.comfy_url = cfg.comfy_url.clone();
    Ok(cfg)
}

fn config_view(cfg: &AppConfig) -> Value {
    json!({
        "comfy_url": cfg.comfy_url,
        "project_root": cfg.project_root.display().to_string(),
        "ffmpeg_path": cfg.ffmpeg_path,
        "ffprobe_path": cfg.ffprobe_path,
        "comfy_output_dir": cfg.comfy_output_dir,
        "overlay_library_dir": cfg.overlay_library_dir,
        "api_bind": cfg.api_bind,
        "check_for_updates": cfg.check_for_updates,
        "comfy_restart_after_crash": cfg.comfy_restart_after_crash,
        "comfy_start_file": cfg.comfy_start_file,
    })
}

/// Is the project folder usable: an existing folder that can be written to, or one that can be created.
fn project_folder_check(root: &FsPath) -> Value {
    let label = "Project folder";
    if root.exists() {
        if !root.is_dir() {
            return check("project_folder", label, "fail", format!("{} is a file, not a folder.", root.display()), "Choose a folder.");
        }
        let probe = root.join(".h3-write-test");
        return match std::fs::write(&probe, b"x") {
            Ok(()) => {
                let _ = std::fs::remove_file(&probe);
                check("project_folder", label, "ok", root.display().to_string(), "")
            }
            Err(e) => check("project_folder", label, "fail", format!("{} cannot be written to: {e}", root.display()), "Choose a folder you can write to."),
        };
    }
    let mut parent = root.parent();
    while let Some(p) = parent {
        if p.exists() {
            return check("project_folder", label, "ok", format!("{} (will be created)", root.display()), "");
        }
        parent = p.parent();
    }
    check("project_folder", label, "fail", format!("{} cannot be created.", root.display()), "Choose a folder on an existing drive.")
}

fn ffmpeg_check(cfg: &AppConfig) -> Vec<Value> {
    let found = Tools::find(&cfg.ffmpeg_path, &cfg.ffprobe_path);
    match found {
        Err(e) => {
            // The Linux packages do not carry ffmpeg, so the hint says how to get it.
            let hint = if cfg!(target_os = "linux") { "Install ffmpeg (for example: sudo apt install ffmpeg), or set the paths of ffmpeg and ffprobe." } else { "Install ffmpeg and ffprobe, or set their paths." };
            vec![check("ffmpeg", "ffmpeg and ffprobe", "fail", e.to_string(), hint)]
        }
        Ok(tools) => {
            let info = tools.describe();
            let mut out = vec![check("ffmpeg", "ffmpeg and ffprobe", "ok", format!("{} ({})", info.version, info.source), "")];
            if !info.has_libx264 {
                out.push(check(
                    "ffmpeg_h264",
                    "H.264 software encoder",
                    "fail",
                    "This ffmpeg has no libx264, which trimming and stitching use.",
                    "Use an ffmpeg build with libx264 (a GPL build), or set the path to one.",
                ));
            }
            out
        }
    }
}

async fn comfy_checks(cfg: &AppConfig) -> Vec<Value> {
    let client = ComfyClient::new(cfg.comfy_base());
    let stats = tokio::time::timeout(Duration::from_secs(5), client.system_stats()).await;
    let Ok(Ok(stats)) = stats else {
        let why = match stats {
            Ok(Err(e)) => e.to_string(),
            _ => "no answer in 5 seconds".into(),
        };
        return vec![
            check("comfyui", "ComfyUI", "fail", format!("{} is not reachable ({why}).", cfg.comfy_base()), "Start ComfyUI and check the address."),
            check("nodes", "ComfyUI nodes", "skip", "Needs a running ComfyUI.", ""),
            check("output_folder", "ComfyUI output folder", "skip", "Needs a running ComfyUI.", ""),
        ];
    };
    let gpu = stats.devices.first().map(|d| format!(", {} ({} GB)", d.name, d.vram_total / 1_073_741_824)).unwrap_or_default();
    let mut out = vec![check("comfyui", "ComfyUI", "ok", format!("version {}{gpu}", stats.system.comfyui_version), "")];

    match tokio::time::timeout(Duration::from_secs(30), client.object_info()).await {
        Ok(Ok(info)) => {
            let report = check_nodes(&info);
            if report.missing.is_empty() {
                out.push(check("nodes", "ComfyUI nodes", "ok", format!("All required node classes are installed ({} nodes in total).", report.installed_count), ""));
            } else {
                let mut by_provider: Vec<(&str, Vec<&str>)> = Vec::new();
                for m in &report.missing {
                    match by_provider.iter_mut().find(|(p, _)| *p == m.provider) {
                        Some((_, list)) => list.push(m.class_type),
                        None => by_provider.push((m.provider, vec![m.class_type])),
                    }
                }
                let detail = by_provider.iter().map(|(p, nodes)| format!("{p}: {} missing ({})", nodes.len(), nodes.join(", "))).collect::<Vec<_>>().join("; ");
                let features: Vec<&str> = report.missing.iter().map(|m| m.feature).filter(|f| *f != Feature::Core).map(Feature::label).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                if report.core_ready() {
                    out.push(check("nodes", "ComfyUI nodes", "warn", format!("Optional features are not available ({}). {detail}", features.join(", ")), "Install the node packs listed to use those features."));
                } else {
                    out.push(check("nodes", "ComfyUI nodes", "fail", detail, "Install the missing node packs in ComfyUI and restart it."));
                }
            }
        }
        _ => out.push(check("nodes", "ComfyUI nodes", "warn", "ComfyUI did not return its node list.", "Try again in a moment.")),
    }

    match h3_pipeline::context::comfy_dirs(cfg).await {
        Ok(dirs) if FsPath::new(&dirs.output).is_dir() => out.push(check("output_folder", "ComfyUI output folder", "ok", dirs.output, "")),
        Ok(dirs) => out.push(check("output_folder", "ComfyUI output folder", "fail", format!("{} does not exist on this computer.", dirs.output), "The app must run on the same computer as ComfyUI. Set the output folder if it is somewhere else.")),
        Err(e) => out.push(check("output_folder", "ComfyUI output folder", "warn", e, "Set the ComfyUI output folder.")),
    }
    out
}

async fn llm_check(cfg: &AppConfig) -> Value {
    let runner = cfg.llm.runner.clone();
    match tokio::time::timeout(Duration::from_secs(8), h3_llm::describe_active(&cfg.llm)).await {
        Ok(Ok(info)) => check("llm", "LLM for prompt writing", "ok", format!("{} with model {}", info.runner, info.model), ""),
        Ok(Err(e)) => check("llm", "LLM for prompt writing", "warn", format!("{runner}: {e}"), "Prompts are written by an LLM. Start LM Studio, or set another runner in the LLM settings. Rendering does not need it."),
        Err(_) => check("llm", "LLM for prompt writing", "warn", format!("{runner}: no answer in 8 seconds"), "Check the LLM settings. Rendering does not need it."),
    }
}

/// "Restart ComfyUI after a crash" needs a start file on this computer.
fn restart_check(cfg: &AppConfig) -> Value {
    let label = "Restart ComfyUI after a crash";
    let file = cfg.comfy_start_file.trim();
    if h3_comfy::process::local_port(cfg.comfy_base()).is_none() {
        return check("comfy_restart", label, "warn", "ComfyUI is on another computer, so the app cannot restart it.", "Turn the setting off, or point the app at a ComfyUI on this computer.");
    }
    if file.is_empty() || !FsPath::new(file).is_file() {
        return check("comfy_restart", label, "warn", if file.is_empty() { "No start file is set.".to_string() } else { format!("{file} was not found.") }, "Choose the file you start ComfyUI with, such as run_nvidia_gpu.bat.");
    }
    check("comfy_restart", label, "ok", format!("An agent can restart ComfyUI with {file}."), "")
}

async fn report(state: &crate::app::AppState, cfg: AppConfig) -> Value {
    let first_run = !state.config_path.exists();
    let mut checks = comfy_checks(&cfg).await;
    checks.push(project_folder_check(&cfg.project_root));
    let c = cfg.clone();
    checks.extend(blocking(move || ffmpeg_check(&c)).await.unwrap_or_default());
    checks.push(llm_check(&cfg).await);
    if cfg.comfy_restart_after_crash {
        checks.push(restart_check(&cfg));
    }
    let ready = checks.iter().all(|c| c["level"] != "fail");
    // The Video Builder keeps its projects in ComfyUI's output folder. The setup suggests it as the project folder.
    let suggested_root = checks.iter().find(|c| c["id"] == "output_folder" && c["level"] == "ok").and_then(|c| c["detail"].as_str()).map(str::to_string);
    json!({"first_run": first_run, "suggested_project_root": suggested_root, "config": config_view(&cfg), "config_path": state.config_path.display().to_string(), "checks": checks, "ready": ready})
}

/// `GET /setup/status`: the saved settings, checked.
pub async fn status(State(state): Shared) -> ApiResult {
    Ok(success(report(&state, state.cfg.clone()).await, None))
}

/// `POST /setup/check`: settings that are not saved yet, checked.
pub async fn check_settings(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let cfg = with_overrides(&state.cfg, &body_object(body)?)?;
    Ok(success(report(&state, cfg).await, None))
}

/// `GET /setup/config`: the saved settings, without the checks `GET /setup/status` runs. The file is read, so a setting that applies at once
/// (`check_for_updates`) shows what was just saved.
pub async fn config(State(state): Shared) -> ApiResult {
    let path = state.config_path.clone();
    let saved = blocking(move || AppConfig::load(&path)).await?.unwrap_or_else(|_| state.cfg.clone());
    Ok(success(config_view(&saved), None))
}

/// `PUT /setup/config`: save the settings to the config file. They are used after the app restarts.
pub async fn save(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let sent = body_object(body)?;
    if sent.is_empty() {
        return Err(ApiError::validation(format!("Send the settings to change: {}.", SETTINGS.join(", "))));
    }
    // The file is read again, because the LLM settings in it change while the app runs.
    let path = state.config_path.clone();
    let saved = blocking(move || -> Result<AppConfig, ApiError> {
        let on_disk = AppConfig::load(&path).map_err(|e| ApiError::internal(e.to_string()))?;
        let cfg = with_overrides(&on_disk, &sent)?;
        cfg.save(&path).map_err(|e| ApiError::internal(e.to_string()))?;
        Ok(cfg)
    })
    .await??;
    Ok(success(json!({"saved": true, "restart_required": true, "config": config_view(&saved)}), None))
}

// -- the Hugging Face token (model downloads) ------------------------------------------------------------------------------

/// Where Hugging Face answers. The model installer sends the token only to this host.
pub(crate) const HF_BASE: &str = "https://huggingface.co";

/// A Hugging Face token as it was pasted, without the spaces around it, or what is wrong with it. An empty string stays empty (it clears the saved token).
/// The Builder's Models dialog (`vrgdg/models.rs`) checks the same way. It also keeps a line break out of the Authorization header.
pub(crate) fn checked_hf_token(raw: &str) -> Result<String, &'static str> {
    let token = raw.trim();
    if !token.is_empty() && (!token.starts_with("hf_") || token.chars().any(char::is_whitespace) || token.chars().count() > 400) {
        return Err("That does not look like a Hugging Face token. It starts with hf_. Paste the whole token without spaces.");
    }
    Ok(token.to_string())
}

/// `GET /setup/hf_token`: whether a Hugging Face token is saved. The token is never returned.
pub async fn hf_token_status(State(state): Shared) -> ApiResult {
    let config_path = state.config_path.clone();
    let configured = blocking(move || !load_hf_token(&config_path).is_empty()).await?;
    Ok(success(json!({"configured": configured}), None))
}

/// `PUT /setup/hf_token`: save (or, with an empty string, clear) the token the model installer downloads with. It is what lets the Models dialog install
/// the files Hugging Face keeps behind a login (the Flux Klein 9B diffusion model), and Hugging Face counts such downloads against the account instead of
/// the shared limit of anonymous ones. It stays on this computer, in a file of its own next to the config file, and no reply ever carries it.
pub async fn hf_token_save(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let body = body_object(body)?;
    let Some(token) = body.get("api_key").and_then(Value::as_str) else {
        return Err(ApiError::validation("api_key is required; use an empty string to clear it."));
    };
    let token = checked_hf_token(token).map_err(ApiError::validation)?;
    let config_path = state.config_path.clone();
    blocking(move || save_hf_token(&config_path, &token)).await?.map_err(|e| ApiError::internal(format!("The token could not be saved: {e}")))?;
    hf_token_status(State(state)).await
}

/// Ask Hugging Face (at `base`) whose token `token` is. Gives the account name.
pub(crate) async fn hf_whoami(base: &str, token: &str) -> Result<String, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let response = client.get(format!("{base}/api/whoami-v2")).bearer_auth(token).send().await.map_err(|e| format!("Could not reach Hugging Face: {e}"))?;
    match response.status().as_u16() {
        200 => {
            let account: Value = response.json().await.unwrap_or(Value::Null);
            Ok(account.get("name").and_then(Value::as_str).unwrap_or_default().to_string())
        }
        401 | 403 => Err("Hugging Face did not accept that token. Check that you copied the whole token and that it was not revoked.".into()),
        code => Err(format!("Hugging Face answered {code}.")),
    }
}

/// `POST /setup/hf_token/test`: ask Hugging Face who the saved token belongs to, or the one in `api_key` when it is sent.
pub async fn hf_token_test(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let body = body_object(body)?;
    let sent = body.get("api_key").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let config_path = state.config_path.clone();
    let token = if sent.is_empty() { blocking(move || load_hf_token(&config_path)).await? } else { sent };
    if token.is_empty() {
        return Err(ApiError::validation("No Hugging Face token is saved. Paste one and try again."));
    }
    let user = hf_whoami(HF_BASE, &token).await.map_err(ApiError::validation)?;
    Ok(success(json!({"connected": true, "user": user}), None))
}

// -- the ComfyUI API key (API Nodes video) -----------------------------------------------------------------------------------

/// `GET /setup/comfy_api_key`: whether a ComfyUI API key is saved. The key is never returned.
pub async fn comfy_key_status(State(state): Shared) -> ApiResult {
    let output = state.builder_env().output;
    let configured = blocking(move || !load_comfy_api_key(&output).is_empty()).await?;
    Ok(success(json!({"configured": configured}), None))
}

/// `PUT /setup/comfy_api_key`: save (or, with an empty string, clear) the key the API Nodes video engine signs in to ComfyUI with. It stays on
/// this computer, in a file of its own. The Builder page never receives it: the server adds it to a job on its way to ComfyUI.
pub async fn comfy_key_save(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let body = body_object(body)?;
    let Some(key) = body.get("api_key").and_then(Value::as_str) else {
        return Err(ApiError::validation("api_key is required; use an empty string to clear it."));
    };
    let key = key.trim().to_string();
    if key.chars().any(char::is_whitespace) || key.chars().count() > 400 {
        return Err(ApiError::validation("That does not look like a ComfyUI API key. Paste the whole key without spaces."));
    }
    let output = state.builder_env().output;
    blocking(move || save_comfy_api_key(&output, &key)).await?.map_err(|e| ApiError::internal(format!("The key could not be saved: {e}")))?;
    comfy_key_status(State(state)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A localhost server that answers the next request with `status` and `body`, and keeps the request text.
    async fn serve(status: &'static str, body: &'static str) -> (String, Arc<Mutex<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(String::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let mut buffer = vec![0u8; 4096];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            *log.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).to_lowercase();
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        (base, seen)
    }

    #[tokio::test]
    async fn hugging_face_names_the_owner_of_a_token_it_accepts() {
        let (base, seen) = serve("200 OK", r#"{"type":"user","name":"vrgdg-fan"}"#).await;
        assert_eq!(hf_whoami(&base, "hf_abc123").await.unwrap(), "vrgdg-fan");
        let request = seen.lock().unwrap().clone();
        assert!(request.starts_with("get /api/whoami-v2 "), "{request}");
        assert!(request.contains("authorization: bearer hf_abc123"), "{request}");
    }

    #[tokio::test]
    async fn a_token_hugging_face_turns_down_gets_a_plain_message_without_the_token() {
        let (base, _) = serve("401 Unauthorized", r#"{"error":"Invalid credentials"}"#).await;
        let message = hf_whoami(&base, "hf_wrong").await.unwrap_err();
        assert!(message.contains("did not accept that token") && !message.contains("hf_wrong"), "{message}");
        let (base, _) = serve("500 Internal Server Error", "{}").await;
        assert_eq!(hf_whoami(&base, "hf_abc").await.unwrap_err(), "Hugging Face answered 500.");
        assert!(hf_whoami("http://127.0.0.1:9", "hf_abc").await.unwrap_err().starts_with("Could not reach Hugging Face"));
    }
}
