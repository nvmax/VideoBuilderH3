//! Running a graph: queue it, wait for it, read what it produced. Port of `agent_api/orchestrator/comfy_client.py`.
//! Waiting polls `/history/{id}` once a second, like the pack, so it survives a restart of the app mid render and does
//! not depend on a socket. Live step progress comes from the socket in `progress.rs` and only adds what is shown meanwhile.
//! A wait also ends when ComfyUI can no longer finish the prompt (see `watch.rs`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::client::{ComfyClient, ComfyError};
use crate::process::local_port;
use crate::progress::{Live, ProgressFeed};
use crate::watch::{listed, Watch};

/// What `POST /prompt` answered.
#[derive(Debug, Clone)]
pub struct Queued {
    pub prompt_id: String,
    pub number: i64,
}

/// Every prompt the app queues carries a client id that starts with this.
pub const APP_CLIENT_ID: &str = "vrgdg_h3_studio";

impl ComfyClient {
    /// Send a prompt graph to ComfyUI. A graph ComfyUI cannot validate comes back as [`ComfyError::Queue`].
    pub async fn queue_prompt(&self, prompt: &Value) -> Result<Queued, ComfyError> {
        self.queue_prompt_as(prompt, APP_CLIENT_ID).await
    }

    /// [`Self::queue_prompt`] under a client id of the caller's, so that the socket opened with the same id (`progress_feed`) gets this prompt's progress.
    pub async fn queue_prompt_as(&self, prompt: &Value, client_id: &str) -> Result<Queued, ComfyError> {
        let body = json!({"prompt": prompt, "client_id": client_id});
        let (status, text) = self.post_text("/prompt", &body).await?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if status >= 400 {
            let message = parsed
                .get("error")
                .map(|e| e.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| e.to_string()))
                .unwrap_or_else(|| format!("HTTP {status}: {}", text.chars().take(500).collect::<String>()));
            let node_errors = parsed.get("node_errors").cloned().unwrap_or(Value::Null);
            return Err(ComfyError::Queue { message: describe_node_errors(&message, &node_errors), node_errors });
        }
        if let Some(errors) = parsed.get("node_errors").filter(|e| e.as_object().is_some_and(|o| !o.is_empty())) {
            return Err(ComfyError::Queue { message: describe_node_errors("Workflow node validation failed", errors), node_errors: errors.clone() });
        }
        let prompt_id = parsed.get("prompt_id").and_then(Value::as_str).unwrap_or("").to_string();
        if prompt_id.is_empty() {
            return Err(ComfyError::Queue { message: "ComfyUI did not return a prompt id.".into(), node_errors: Value::Null });
        }
        Ok(Queued { prompt_id, number: parsed.get("number").and_then(Value::as_i64).unwrap_or(0) })
    }

    /// `GET /history/{id}`. Empty until the prompt has run.
    pub async fn history(&self, prompt_id: &str) -> Value {
        self.get_value(&format!("/history/{prompt_id}")).await.unwrap_or(Value::Null)
    }

    /// `GET /queue`: running and pending prompts.
    pub async fn queue_state(&self) -> Value {
        self.get_value("/queue").await.unwrap_or_else(|_| json!({"queue_running": [], "queue_pending": []}))
    }

    /// `GET /queue`, with the error when ComfyUI does not give it, for a decision that an empty queue would change.
    pub async fn queue_listing(&self) -> Result<Value, ComfyError> {
        self.get_value("/queue").await
    }

    /// How long ComfyUI's log has had no new line. A sampling step prints one, so a long silence means nothing moved. `None` when the log cannot be read.
    pub async fn log_silence(&self) -> Option<Duration> {
        let log = self.get_value("/internal/logs/raw").await.ok()?;
        let last = log.get("entries")?.as_array()?.last()?.get("t")?.as_str()?;
        let written = chrono::NaiveDateTime::parse_from_str(last, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
        (chrono::Local::now().naive_local() - written).to_std().ok()
    }

    /// `POST /interrupt`: stop the prompt that is running.
    pub async fn interrupt(&self) -> bool {
        self.post_text("/interrupt", &Value::Null).await.map(|(status, _)| status == 200).unwrap_or(false)
    }

    /// Remove pending prompts from the queue.
    pub async fn delete_queue_items(&self, prompt_ids: &[String]) -> bool {
        if prompt_ids.is_empty() {
            return true;
        }
        self.post_text("/queue", &json!({"delete": prompt_ids})).await.map(|(status, _)| status == 200).unwrap_or(false)
    }

    /// Stop the given prompts if ComfyUI still has them, such as the ones an app that stopped left behind: a running prompt is interrupted and a waiting
    /// one is taken out of the queue. An id ComfyUI does not list is left alone, so no other prompt is interrupted by mistake. Returns the ids it stopped.
    pub async fn cancel_prompts(&self, prompt_ids: &[String]) -> Vec<String> {
        let state = self.queue_state().await;
        let ids_in = |key: &str| -> Vec<String> {
            state.get(key).and_then(Value::as_array).map(|items| items.iter().filter_map(|item| item.get(1).and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default()
        };
        let (running, pending) = (ids_in("queue_running"), ids_in("queue_pending"));
        let mut stopped = Vec::new();
        let waiting: Vec<String> = prompt_ids.iter().filter(|id| pending.contains(id)).cloned().collect();
        if !waiting.is_empty() && self.delete_queue_items(&waiting).await {
            stopped.extend(waiting);
        }
        if let Some(id) = prompt_ids.iter().find(|id| running.contains(id)) {
            if self.interrupt().await {
                stopped.push(id.clone());
            }
        }
        stopped
    }

    /// Poll until the prompt finishes. Returns its history entry. Setting `cancel` interrupts ComfyUI and returns
    /// [`ComfyError::Cancelled`]. A ComfyUI that died or no longer has the prompt gives [`ComfyError::Lost`]. `on_status` hears each poll.
    pub async fn wait_for_prompt(
        &self,
        prompt_id: &str,
        timeout: Duration,
        poll: Duration,
        cancel: &Arc<AtomicBool>,
        mut on_status: impl FnMut(&str),
    ) -> Result<Value, ComfyError> {
        self.wait_loop(prompt_id, timeout, poll, cancel, |_| on_status("Waiting for ComfyUI to finish...")).await
    }

    /// [`Self::wait_for_prompt`] that says how far the prompt is. `on_live` hears every poll with what the socket `feed` knows (nothing before ComfyUI says
    /// anything, or without a feed) and how long the wait has lasted, so a caller can always show a clock that moves. `graph` is the prompt that was queued.
    #[allow(clippy::too_many_arguments)]
    pub async fn wait_for_prompt_live(
        &self,
        prompt_id: &str,
        graph: &Value,
        feed: Option<&ProgressFeed>,
        timeout: Duration,
        poll: Duration,
        cancel: &Arc<AtomicBool>,
        mut on_live: impl FnMut(&Live, Duration),
    ) -> Result<Value, ComfyError> {
        self.wait_loop(prompt_id, timeout, poll, cancel, |elapsed| {
            let live = feed.and_then(|feed| feed.live(prompt_id, graph)).unwrap_or_default();
            on_live(&live, elapsed);
        })
        .await
    }

    async fn wait_loop(&self, prompt_id: &str, timeout: Duration, poll: Duration, cancel: &Arc<AtomicBool>, mut tick: impl FnMut(Duration)) -> Result<Value, ComfyError> {
        let started = Instant::now();
        let mut watch = Watch::default();
        while started.elapsed() < timeout {
            if cancel.load(Ordering::Relaxed) {
                self.interrupt().await;
                self.delete_queue_items(&[prompt_id.to_string()]).await;
                return Err(ComfyError::Cancelled);
            }
            match self.get_value(&format!("/history/{prompt_id}")).await {
                Ok(history) if history.as_object().is_some_and(|o| !o.is_empty()) => {
                    watch.fine();
                    if let Some(error) = prompt_error(&history, prompt_id) {
                        return Err(if needs_restart(&history, prompt_id) { ComfyError::Broken(error) } else { ComfyError::Execution(error) });
                    }
                    if prompt_finished(&history, prompt_id) {
                        return Ok(history);
                    }
                }
                Ok(_) => self.check_still_queued(&mut watch, prompt_id).await?,
                Err(ComfyError::Unreachable { source, .. }) if source.is_connect() => self.check_still_running(&mut watch).await?,
                // A slow or odd answer: ComfyUI may be busy.
                Err(_) => {}
            }
            tick(started.elapsed());
            tokio::time::sleep(poll).await;
        }
        Err(ComfyError::Timeout { prompt_id: prompt_id.to_string(), seconds: timeout.as_secs_f64() })
    }

    /// ComfyUI answers but has no result yet. A prompt that is not in its queue either will never get one: ComfyUI was restarted.
    async fn check_still_queued(&self, watch: &mut Watch, prompt_id: &str) -> Result<(), ComfyError> {
        if !watch.queue_check_due(&self.watch, Instant::now()) {
            return Ok(());
        }
        let Ok(queue) = self.get_value("/queue").await else { return Ok(()) };
        match listed(&queue, prompt_id) {
            Some(false) if watch.prompt_missing(&self.watch, Instant::now()) => Err(ComfyError::Lost(
                "ComfyUI crashed or was restarted: it no longer has this job (or the job was removed from its queue).".into(),
            )),
            Some(true) => {
                watch.fine();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// ComfyUI refuses connections, which it also does while it starts. Only a missing process means it died. Another computer's processes cannot be seen.
    async fn check_still_running(&self, watch: &mut Watch) -> Result<(), ComfyError> {
        let Some(port) = local_port(self.base_url()) else { return Ok(()) };
        if !watch.process_check_due(&self.watch, Instant::now()) {
            return Ok(());
        }
        let alive = self.watch.alive;
        if tokio::task::spawn_blocking(move || alive(port)).await.unwrap_or(true) {
            watch.fine();
        } else if watch.no_process(&self.watch, Instant::now()) {
            return Err(ComfyError::Lost("ComfyUI crashed: its process is gone, so this job will never finish.".into()));
        }
        Ok(())
    }
}

/// Whether a failed prompt left ComfyUI unfit to render: an access violation inside its memory manager (comfy-aimdo).
pub fn needs_restart(history: &Value, prompt_id: &str) -> bool {
    let messages = entry(history, prompt_id).get("status").and_then(|s| s.get("messages")).and_then(Value::as_array);
    messages.into_iter().flatten().any(|message| {
        let Some(pair) = message.as_array().filter(|p| p.first().and_then(Value::as_str) == Some("execution_error")) else { return false };
        let Some(data) = pair.get(1) else { return false };
        let text = |key: &str| data.get(key).map(Value::to_string).unwrap_or_default().to_lowercase();
        let all = format!("{} {}", text("exception_message"), text("traceback"));
        all.contains("access violation") && ["aimdo", "vbar_fault", "model_prefetch", "pin_modules"].iter().any(|mark| all.contains(mark))
    })
}

/// Text that nodes such as Show Text put in the prompt's outputs.
pub fn extract_texts(history: &Value, prompt_id: &str) -> Vec<String> {
    let mut texts = Vec::new();
    let Some(outputs) = entry(history, prompt_id).get("outputs").and_then(Value::as_object) else { return texts };
    for out in outputs.values().filter(|o| o.is_object()) {
        let direct = out.get("text").filter(|t| !t.is_null() && !t.as_str().is_some_and(str::is_empty) && !t.as_array().is_some_and(Vec::is_empty));
        let value = direct.or_else(|| out.get("ui").and_then(|u| u.get("text")));
        match value {
            Some(Value::Array(items)) => texts.extend(items.iter().filter_map(|i| match i {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                Value::Null | Value::Bool(false) | Value::String(_) => None,
                other => Some(other.to_string()),
            })),
            Some(Value::String(s)) if !s.trim().is_empty() => texts.push(s.clone()),
            _ => {}
        }
    }
    texts
}

/// ComfyUI's per node errors as readable lines under the headline.
fn describe_node_errors(message: &str, node_errors: &Value) -> String {
    let Some(map) = node_errors.as_object().filter(|m| !m.is_empty()) else { return message.to_string() };
    let mut lines = vec![message.to_string()];
    for (node_id, info) in map {
        let class = info.get("class_type").and_then(Value::as_str).unwrap_or("?");
        for error in info.get("errors").and_then(Value::as_array).into_iter().flatten() {
            let text = error.get("message").and_then(Value::as_str).unwrap_or("");
            let details = error.get("details").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("- node {node_id} ({class}): {text} {details}").trim_end().to_string());
        }
    }
    lines.join("\n")
}

fn entry<'a>(history: &'a Value, prompt_id: &str) -> &'a Value {
    history.get(prompt_id).unwrap_or(history)
}

/// Execution exceptions and node errors in a history entry, as text. `None` when the prompt is fine.
pub fn prompt_error(history: &Value, prompt_id: &str) -> Option<String> {
    let root = entry(history, prompt_id).as_object()?;
    let mut messages: Vec<String> = Vec::new();
    if let Some(status) = root.get("status").and_then(Value::as_object) {
        let state = status.get("status_str").and_then(Value::as_str).unwrap_or("").to_lowercase();
        if !state.is_empty() && state != "success" && state != "completed" {
            messages.push(format!("status: {state}"));
        }
        for message in status.get("messages").and_then(Value::as_array).into_iter().flatten() {
            if let Some(text) = message.as_str() {
                messages.push(text.to_string());
            } else if message.is_object() {
                messages.push(message.to_string());
            } else if let Some(pair) = message.as_array() {
                // ComfyUI's own events are `[name, data]` pairs. Only a failed node says anything useful.
                if pair.first().and_then(Value::as_str) == Some("execution_error") {
                    let data = pair.get(1).cloned().unwrap_or(Value::Null);
                    let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or("").to_string();
                    let reason: String = text("exception_message").chars().take(600).collect();
                    messages.push(format!("node {} ({}): {}", text("node_id"), text("node_type"), reason.trim()));
                }
            }
        }
        if let Some(text) = status.get("exception_message").filter(|v| !v.is_null()) {
            messages.push(text.as_str().map(str::to_string).unwrap_or_else(|| text.to_string()));
        }
    }
    if let Some(error) = root.get("error").filter(|v| !v.is_null() && *v != &json!("")) {
        messages.push(error.as_str().map(str::to_string).unwrap_or_else(|| error.to_string()));
    }
    if messages.is_empty() {
        return None;
    }
    // A failed node can print whole tensors. The start of the text names the problem.
    let text = messages.join("\n");
    if text.chars().count() > 3000 {
        return Some(format!("{}\n... (cut, {} characters in all)", text.chars().take(3000).collect::<String>(), text.chars().count()));
    }
    Some(text)
}

/// Whether the prompt has stopped running, successfully or not.
pub fn prompt_finished(history: &Value, prompt_id: &str) -> bool {
    let Some(root) = entry(history, prompt_id).as_object() else { return false };
    if root.is_empty() {
        return false;
    }
    if let Some(status) = root.get("status").and_then(Value::as_object) {
        let state = status.get("status_str").and_then(Value::as_str).unwrap_or("").to_lowercase();
        if matches!(state.as_str(), "success" | "completed" | "error" | "failed") {
            return true;
        }
    }
    root.get("outputs").and_then(Value::as_object).is_some_and(|o| !o.is_empty()) || root.get("error").is_some_and(|e| !e.is_null())
}

/// Videos a prompt saved. Some graphs save more than one (2 Pass Advanced also saves its Pass 1 backup), so `node_id`
/// limits the result to the video the caller wants when that node produced one.
pub fn extract_videos(history: &Value, prompt_id: &str, node_id: Option<&str>) -> Vec<Value> {
    let root = entry(history, prompt_id);
    let Some(outputs) = root.get("outputs").and_then(Value::as_object) else { return vec![] };
    let from_node = |out: &Value| -> Vec<Value> {
        let mut found = Vec::new();
        for key in ["videos", "gifs", "animated"] {
            if let Some(list) = out.get(key).and_then(Value::as_array) {
                found.extend(list.iter().cloned());
            }
        }
        found
    };
    if let Some(id) = node_id {
        if let Some(out) = outputs.get(id) {
            let wanted = from_node(out);
            if !wanted.is_empty() {
                return wanted;
            }
        }
    }
    outputs.values().flat_map(from_node).collect()
}

/// Images a prompt produced, in node order (`filename`, `subfolder`, `type`). `nodes` limits the result to those nodes
/// when any of them produced an image.
pub fn extract_images(history: &Value, prompt_id: &str, nodes: &[String]) -> Vec<Value> {
    let root = entry(history, prompt_id);
    let Some(outputs) = root.get("outputs").and_then(Value::as_object) else { return vec![] };
    let images_of = |out: &Value| -> Vec<Value> { out.get("images").and_then(Value::as_array).cloned().unwrap_or_default() };
    let wanted: Vec<Value> = nodes.iter().filter_map(|id| outputs.get(id)).flat_map(images_of).collect();
    if !wanted.is_empty() {
        return wanted;
    }
    outputs.values().flat_map(images_of).collect()
}

/// Where ComfyUI keeps its files.
#[derive(Debug, Clone)]
pub struct ComfyDirs {
    pub output: String,
    pub input: String,
    pub temp: String,
}

impl ComfyDirs {
    /// Work the folders out from how ComfyUI was started and where it keeps its custom nodes.
    ///
    /// ComfyUI reports its command line, but `main.py` is often relative (`ComfyUI\main.py` in the portable build). The
    /// absolute `custom_nodes` folder from `/internal/folder_paths` anchors it: `main.py` lives next to that folder, and
    /// the folder ComfyUI was started in is what is left above it. `--output-directory` and friends are resolved against
    /// that folder, else the folders are `output`, `input` and `temp` next to `main.py`. Returns `None` when neither
    /// source gives an absolute location.
    pub fn detect(argv: &[String], folder_paths: Option<&Value>) -> Option<Self> {
        use std::path::{Path, PathBuf};
        let from_nodes: Option<PathBuf> = folder_paths
            .and_then(|f| f.get("custom_nodes"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
            .filter(|p| p.is_absolute());
        let main = argv.first().map(PathBuf::from);
        let main_dir = from_nodes.or_else(|| main.as_ref().filter(|m| m.is_absolute()).and_then(|m| m.parent().map(Path::to_path_buf)))?;
        // The folder ComfyUI was started in: `main_dir` without the relative folder part of `main.py`'s path.
        let start_dir = {
            let relative = main.as_ref().filter(|m| m.is_relative()).and_then(|m| m.parent()).filter(|p| !p.as_os_str().is_empty());
            match relative {
                Some(rel) if main_dir.ends_with(rel) => {
                    let mut up = main_dir.clone();
                    for _ in rel.components() {
                        up.pop();
                    }
                    up
                }
                _ => main_dir.clone(),
            }
        };
        let option = |name: &str| -> Option<String> {
            let mut it = argv.iter();
            while let Some(arg) = it.next() {
                if arg == name {
                    return it.next().cloned();
                }
                if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                    return Some(value.to_string());
                }
            }
            None
        };
        let resolve = |value: &str| -> String {
            let path = Path::new(value);
            if path.is_absolute() { value.to_string() } else { start_dir.join(path).display().to_string() }
        };
        let base = option("--base-directory").map(|b| resolve(&b));
        let pick = |flag: &str, folder: &str| -> String {
            if let Some(v) = option(flag) {
                return resolve(&v);
            }
            match &base {
                Some(b) => Path::new(b).join(folder).display().to_string(),
                None => main_dir.join(folder).display().to_string(),
            }
        };
        Some(Self { output: pick("--output-directory", "output"), input: pick("--input-directory", "input"), temp: pick("--temp-directory", "temp") })
    }

    /// The full path of a video ComfyUI reported (`filename`, `subfolder`, `type`).
    pub fn resolve_output(&self, info: &Value) -> String {
        let filename = std::path::Path::new(info.get("filename").and_then(Value::as_str).unwrap_or(""))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let subfolder = info.get("subfolder").and_then(Value::as_str).unwrap_or("");
        let base = match info.get("type").and_then(Value::as_str).unwrap_or("output").to_lowercase().as_str() {
            "temp" => &self.temp,
            "input" => &self.input,
            _ => &self.output,
        };
        std::path::absolute(std::path::Path::new(base).join(subfolder).join(filename))
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    }
}

impl ComfyClient {
    /// `POST /upload/image`: put a picture in ComfyUI's input (or temp) folder. Returns the name to give a Load Image node. A picture in the temp
    /// folder is named `name [temp]` there, and ComfyUI clears the folder when it restarts.
    pub async fn upload_image(&self, filename: &str, bytes: Vec<u8>, temp: bool) -> Result<String, ComfyError> {
        let part = reqwest::multipart::Part::bytes(bytes).file_name(filename.to_string()).mime_str("image/png").map_err(|e| ComfyError::Execution(e.to_string()))?;
        let form = reqwest::multipart::Form::new().part("image", part).text("type", if temp { "temp" } else { "input" }).text("overwrite", "true");
        let response = self
            .http
            .post(format!("{}/upload/image", self.base_url()))
            .multipart(form)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|source| ComfyError::Unreachable { url: self.base_url().to_string(), source })?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(ComfyError::Status { status: status.as_u16(), path: "/upload/image".into(), body: body.chars().take(500).collect() });
        }
        let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let name = parsed.get("name").and_then(Value::as_str).unwrap_or(filename).to_string();
        Ok(if temp { format!("{name} [temp]") } else { name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_and_failed_histories() {
        let ok = json!({"p1": {"status": {"status_str": "success", "messages": []}, "outputs": {"142": {"gifs": [{"filename": "a.mp4"}]}}}});
        assert!(prompt_finished(&ok, "p1"));
        assert_eq!(prompt_error(&ok, "p1"), None);
        let failed = json!({"p1": {"status": {"status_str": "error", "messages": ["boom"], "exception_message": "out of memory"}}});
        assert!(prompt_finished(&failed, "p1"));
        assert_eq!(prompt_error(&failed, "p1").unwrap(), "status: error\nboom\nout of memory");
        assert!(!prompt_finished(&json!({}), "p1"));
        assert!(!prompt_finished(&json!({"p1": {"status": {"status_str": "running"}}}), "p1"));
    }

    #[test]
    fn comfyui_event_pairs_are_not_errors_unless_a_node_failed() {
        let ok = json!({"p": {"status": {"status_str": "success", "messages": [
            ["execution_start", {"prompt_id": "p"}], ["execution_cached", {"nodes": []}], ["execution_success", {"prompt_id": "p"}]]}}});
        assert_eq!(prompt_error(&ok, "p"), None);
        let failed = json!({"p": {"status": {"status_str": "error", "messages": [
            ["execution_start", {"prompt_id": "p"}],
            ["execution_error", {"node_id": "125", "node_type": "SamplerCustomAdvanced", "exception_message": "addmm: shapes cannot be multiplied"}]]}}});
        assert_eq!(prompt_error(&failed, "p").unwrap(), "status: error\nnode 125 (SamplerCustomAdvanced): addmm: shapes cannot be multiplied");
        let long = json!({"p": {"status": {"status_str": "error", "exception_message": "x".repeat(5000)}}});
        assert!(prompt_error(&long, "p").unwrap().contains("(cut, "));
    }

    #[test]
    fn the_final_video_is_taken_from_node_142() {
        let history = json!({"p": {"outputs": {
            "9308": {"gifs": [{"filename": "backup_stage1.mp4", "subfolder": "x", "type": "output"}]},
            "142": {"gifs": [{"filename": "final.mp4", "subfolder": "x", "type": "output"}]},
        }}});
        let videos = extract_videos(&history, "p", Some("142"));
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0]["filename"], "final.mp4");
        assert_eq!(extract_videos(&history, "p", None).len(), 2);
        assert_eq!(extract_videos(&history, "p", Some("nope")).len(), 2);
    }

    // Its fixtures hold Windows paths, so it only runs on Windows.
    #[cfg(windows)]
    #[test]
    fn folders_come_from_the_command_line() {
        let argv: Vec<String> = ["C:\\Comfy\\ComfyUI\\main.py", "--output-directory", "D:\\out", "--disable-auto-launch"].iter().map(|s| s.to_string()).collect();
        let dirs = ComfyDirs::detect(&argv, None).unwrap();
        assert_eq!(dirs.output, "D:\\out");
        assert!(dirs.input.ends_with("input"));
        let video = json!({"filename": "../evil.mp4", "subfolder": "VRGDG_MiniMaxH3\\p_1\\scene_0001", "type": "output"});
        let path = dirs.resolve_output(&video);
        assert!(path.starts_with("D:\\out") && path.ends_with("evil.mp4") && !path.contains(".."));
    }

    // Its fixtures hold Windows paths, so it only runs on Windows.
    #[cfg(windows)]
    #[test]
    fn a_relative_main_py_is_anchored_by_the_custom_nodes_folder() {
        let argv: Vec<String> = ["ComfyUI\\main.py", "--output-directory", "render_out"].iter().map(|s| s.to_string()).collect();
        let folders = json!({"custom_nodes": ["C:\\Portable\\ComfyUI\\custom_nodes"]});
        let dirs = ComfyDirs::detect(&argv, Some(&folders)).unwrap();
        assert_eq!(dirs.output, "C:\\Portable\\render_out");
        assert_eq!(dirs.input, "C:\\Portable\\ComfyUI\\input");
        let plain = ComfyDirs::detect(&["ComfyUI\\main.py".to_string()], Some(&folders)).unwrap();
        assert_eq!(plain.output, "C:\\Portable\\ComfyUI\\output");
        assert!(ComfyDirs::detect(&["ComfyUI\\main.py".to_string()], None).is_none());
    }

    #[test]
    fn only_a_memory_manager_access_violation_needs_a_restart() {
        let failed = |message: &str, frame: &str| json!({"p": {"status": {"status_str": "error", "messages": [
            ["execution_error", {"node_id": "1", "node_type": "X", "exception_message": message, "traceback": [frame]}]]}}});
        assert!(needs_restart(&failed("exception: access violation reading 0x0", "File \"comfy_aimdo/model_vbar.py\", in vbar_fault"), "p"));
        assert!(!needs_restart(&failed("exception: access violation reading 0x0", "File \"nodes.py\""), "p"));
        assert!(!needs_restart(&failed("CUDA out of memory", "File \"comfy_aimdo/model_vbar.py\""), "p"));
        assert!(!needs_restart(&json!({}), "p"));
    }

    #[test]
    fn node_errors_become_readable_lines() {
        let errors = json!({"9": {"class_type": "VAELoader", "errors": [{"message": "Value not in list", "details": "vae_name: 'x'"}]}});
        let text = describe_node_errors("Prompt outputs failed validation", &errors);
        assert!(text.contains("node 9 (VAELoader): Value not in list vae_name: 'x'"));
    }
}
