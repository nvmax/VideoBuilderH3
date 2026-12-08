//! `POST /comfyui/recover`: bring a crashed or stuck ComfyUI back for an agent. The agent only asks. The app decides whether a restart is justified:
//!
//! - busy: ComfyUI works, or it is starting. Nothing is done.
//! - dead: it does not answer and its process is gone on several checks. It is started.
//! - hung: the app's render has made no progress for 15 minutes with the GPUs idle, and ignored a cancel for 5 minutes. It is closed and started.
//! - broken: a render failed with a comfy_aimdo access violation in the process that is running. It is closed and started.
//!
//! It is never closed while its queue holds a job the app did not send, and one scene is not restarted for twice.
//! The setting "Restart ComfyUI after a crash" is off unless the user turns it on. Renders the user starts never call this.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::Json;
use h3_comfy::process::{self, ComfyProcess};
use h3_comfy::{ComfyClient, APP_CLIENT_ID};
use h3_jobs::Job;
use serde_json::{json, Value};

use crate::app::{blocking, body_object, AppState, Shared};
use crate::error::{success, ApiResult, COMFY_BROKEN, COMFY_CRASHED};
use crate::job_handlers::{VIDEOS_RENDER_BATCH, VIDEO_RENDER};

/// Crashes older than this say nothing about the scene any more.
const FAULT_MEMORY: f64 = 12.0 * 3600.0;
/// A GPU below this share of its power limit is not rendering.
const IDLE_POWER: f64 = 0.35;

/// What the app does on this computer. Tests stand in for it, so that no real process is touched.
pub trait Host: Send + Sync {
    fn processes(&self, port: u16) -> Vec<ComfyProcess>;
    fn close(&self, pid: u32) -> bool;
    fn start(&self, file: &Path) -> std::io::Result<()>;
    /// Whether every GPU draws little power. `false` when that cannot be read.
    fn gpus_idle(&self) -> bool;
}

struct ThisComputer;

impl Host for ThisComputer {
    fn processes(&self, port: u16) -> Vec<ComfyProcess> {
        process::find_processes(port)
    }

    fn close(&self, pid: u32) -> bool {
        process::close(pid)
    }

    fn start(&self, file: &Path) -> std::io::Result<()> {
        process::start(file)
    }

    fn gpus_idle(&self) -> bool {
        let readings = h3_builder::system::read_resources();
        let shares: Vec<f64> = readings["gpus"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|gpu| Some(gpu["power"].as_f64()? / gpu["power_limit"].as_f64().filter(|limit| *limit > 0.0)?))
            .collect();
        !shares.is_empty() && shares.iter().all(|share| *share < IDLE_POWER)
    }
}

/// How long the app watches before it acts.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// A silent ComfyUI is looked at this many times, this far apart, before it counts as dead.
    pub dead_checks: u32,
    pub dead_check_every: Duration,
    /// A render with no log line for this long is cancelled as hung.
    pub silent: Duration,
    /// How long a cancel may be ignored before ComfyUI is closed.
    pub ignored_cancel: Duration,
    /// How often a starting or closing ComfyUI is looked at, and how long closing may take.
    pub poll: Duration,
    pub closing: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            dead_checks: 3,
            dead_check_every: Duration::from_secs(45),
            silent: Duration::from_secs(15 * 60),
            ignored_cancel: Duration::from_secs(5 * 60),
            poll: Duration::from_secs(2),
            closing: Duration::from_secs(30),
        }
    }
}

/// The recovery's state while the app runs.
pub struct Recovery {
    setup: RwLock<(Arc<dyn Host>, Timing)>,
    /// One recovery at a time, so ComfyUI is never started twice.
    running: tokio::sync::Mutex<()>,
    /// Jobs whose render hung ComfyUI.
    hung: Mutex<HashSet<String>>,
    /// When the app last started ComfyUI, in seconds since the Unix epoch.
    last_start: Mutex<f64>,
}

impl Default for Recovery {
    fn default() -> Self {
        Self { setup: RwLock::new((Arc::new(ThisComputer), Timing::default())), running: Default::default(), hung: Default::default(), last_start: Default::default() }
    }
}

impl Recovery {
    /// Stand in for the computer and shorten the waits, for tests.
    pub fn replace(&self, host: Arc<dyn Host>, timing: Timing) {
        *self.setup.write().unwrap_or_else(|e| e.into_inner()) = (host, timing);
    }
}

fn reply(state: &str, action: &str, message: impl Into<String>) -> Value {
    json!({"state": state, "action": action, "message": message.into()})
}

fn later(mut value: Value, seconds: u64) -> Value {
    value["retry_after_seconds"] = json!(seconds);
    value
}

/// A render that crashed, broke or hung ComfyUI.
struct Fault {
    code: &'static str,
    /// Project and scene, when the job named one.
    scene: Option<(String, String)>,
    at: f64,
}

fn scene_of(job: &Job) -> Option<(String, String)> {
    let scene = job.progress.scene_id.clone().or_else(|| match job.params.get("scene_id")? {
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    })?;
    Some((job.project_id.clone()?, scene))
}

/// Newest first.
fn faults(state: &AppState, jobs: &[Job]) -> Vec<Fault> {
    let hung = state.recovery.hung.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut found: Vec<Fault> = jobs
        .iter()
        .filter_map(|job| {
            let code = match job.error.as_ref().and_then(|e| e["code"].as_str()) {
                _ if hung.contains(&job.id) => "COMFY_HUNG",
                Some(COMFY_CRASHED) => COMFY_CRASHED,
                Some(COMFY_BROKEN) => COMFY_BROKEN,
                _ => return None,
            };
            Some(Fault { code, scene: scene_of(job), at: job.finished_at.unwrap_or_else(h3_jobs::model::now) })
        })
        .collect();
    found.sort_by(|a, b| b.at.total_cmp(&a.at));
    found
}

/// When the scene last rendered well, 0 when it never did.
fn last_success(jobs: &[Job], scene: &(String, String)) -> f64 {
    jobs.iter()
        .filter(|job| job.status == h3_jobs::model::SUCCEEDED && job.project_id.as_deref() == Some(scene.0.as_str()))
        .filter(|job| match job.kind.as_str() {
            VIDEO_RENDER => scene_of(job).is_some_and(|(_, id)| id == scene.1),
            VIDEOS_RENDER_BATCH => job.result.as_ref().and_then(|r| r["results"].as_array()).is_some_and(|all| all.iter().any(|r| r["scene_id"] == scene.1.as_str() && r["status"] == "success")),
            _ => false,
        })
        .filter_map(|job| job.finished_at)
        .fold(0.0, f64::max)
}

/// Whether the scene has taken ComfyUI down twice since it last rendered well.
fn crashed_twice(jobs: &[Job], faults: &[Fault], scene: &(String, String)) -> bool {
    let since = last_success(jobs, scene).max(h3_jobs::model::now() - FAULT_MEMORY);
    faults.iter().filter(|f| f.scene.as_ref() == Some(scene) && f.at > since).count() >= 2
}

/// The prompt ids the app's jobs sent.
fn prompts_of(job: &Job) -> impl Iterator<Item = &str> {
    job.comfy["prompt_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// How many prompts in ComfyUI's queue the app did not send.
fn foreign_prompts(queue: &Value, jobs: &[Job]) -> usize {
    let ours: HashSet<&str> = jobs.iter().flat_map(prompts_of).collect();
    ["queue_running", "queue_pending"]
        .iter()
        .flat_map(|key| queue[*key].as_array().into_iter().flatten())
        .filter(|item| {
            let id = item.get(1).and_then(Value::as_str).unwrap_or("");
            let client = item.get(3).and_then(|extra| extra["client_id"].as_str()).unwrap_or("");
            !client.starts_with(APP_CLIENT_ID) && !ours.contains(id)
        })
        .count()
}

async fn answers(client: &ComfyClient) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(20), client.system_stats()).await, Ok(Ok(_)))
}

/// One request's view of ComfyUI.
struct Look<'a> {
    state: &'a AppState,
    client: ComfyClient,
    host: Arc<dyn Host>,
    timing: Timing,
    port: u16,
    file: PathBuf,
    /// How long to wait for a started ComfyUI to answer.
    wait: Duration,
}

impl Look<'_> {
    async fn processes(&self) -> Vec<ComfyProcess> {
        let (host, port) = (Arc::clone(&self.host), self.port);
        blocking(move || host.processes(port)).await.unwrap_or_default()
    }

    async fn gpus_idle(&self) -> bool {
        let host = Arc::clone(&self.host);
        blocking(move || host.gpus_idle()).await.unwrap_or(false)
    }

    fn jobs(&self) -> Vec<Job> {
        self.state.jobs.list(None, None, None).unwrap_or_default()
    }

    /// ComfyUI does not answer.
    async fn silent(&self) -> Value {
        let starting = || later(reply("busy", "none", "ComfyUI is running but does not answer yet: it is starting or loading a model. Wait and call again."), 60);
        for check in 0..self.timing.dead_checks {
            if check > 0 {
                tokio::time::sleep(self.timing.dead_check_every).await;
                if answers(&self.client).await {
                    return reply("ready", "none", "ComfyUI answers again.");
                }
            }
            if !self.processes().await.is_empty() {
                return starting();
            }
        }
        // The crash this follows, unless the app already started ComfyUI after it.
        let jobs = self.jobs();
        let last_start = *self.state.recovery.last_start.lock().unwrap_or_else(|e| e.into_inner());
        let culprit = faults(self.state, &jobs).into_iter().next().filter(|f| f.at > last_start && f.at > h3_jobs::model::now() - FAULT_MEMORY);
        self.restart(culprit, Vec::new()).await
    }

    /// ComfyUI answers: it may still be unfit to render.
    async fn answering(&self) -> Value {
        let jobs = self.jobs();
        let processes = self.processes().await;
        let started = processes.iter().map(|p| p.started as f64).fold(f64::INFINITY, f64::min);
        let broken = faults(self.state, &jobs)
            .into_iter()
            .find(|f| f.code == COMFY_BROKEN && f.at > h3_jobs::model::now() - FAULT_MEMORY && (processes.is_empty() || f.at > started));
        if let Some(fault) = broken {
            if processes.is_empty() {
                return reply("blocked", "none", "A render broke ComfyUI, but the app cannot find its process to close it. Stop and ask the user to restart ComfyUI.");
            }
            return self.restart(Some(fault), processes).await;
        }
        let Ok(queue) = self.client.queue_listing().await else {
            return later(reply("busy", "none", "ComfyUI answers but did not give its queue. Wait and call again."), 60);
        };
        let Some(running) = queue["queue_running"].as_array().and_then(|r| r.first()).and_then(|item| item.get(1)).and_then(Value::as_str) else {
            return reply("ready", "none", "ComfyUI answers and is not rendering anything.");
        };
        let Some(job) = jobs.iter().find(|job| prompts_of(job).any(|id| id == running)) else {
            return later(reply("busy", "none", "ComfyUI is running a job that is not one of the app's renders."), 300);
        };
        self.running_job(job, &jobs, processes).await
    }

    /// ComfyUI runs the prompt of one of the app's jobs. It is hung when nothing moves and a cancel does not stop it.
    async fn running_job(&self, job: &Job, jobs: &[Job], processes: Vec<ComfyProcess>) -> Value {
        let working = || later(reply("busy", "none", "ComfyUI is rendering. Wait for the job."), 300);
        let silence = self.client.log_silence().await.unwrap_or_default();
        let cancelled = job.cancel_requested || job.status == h3_jobs::model::CANCELLED;
        if !cancelled {
            if job.status != h3_jobs::model::RUNNING || silence < self.timing.silent || !self.gpus_idle().await {
                return working();
            }
            if let Err(e) = self.state.jobs.cancel(&job.id) {
                return reply("blocked", "none", format!("The render looks hung but could not be cancelled: {e}"));
            }
            let minutes = silence.as_secs() / 60;
            let message = format!("No progress for {minutes} minutes and the GPUs are idle, so job {} was cancelled. Call again: if ComfyUI ignores the cancel it is restarted.", job.id);
            return later(reply("hung_suspected", "cancelled", message), self.timing.ignored_cancel.as_secs());
        }
        let since = Duration::from_secs_f64((h3_jobs::model::now() - job.finished_at.unwrap_or_else(h3_jobs::model::now)).max(0.0));
        if since < self.timing.ignored_cancel {
            let left = (self.timing.ignored_cancel - since).as_secs().max(1);
            return later(reply("hung_suspected", "none", "The render was cancelled and ComfyUI still runs it. Wait and call again."), left);
        }
        if silence < self.timing.ignored_cancel || !self.gpus_idle().await {
            return working();
        }
        self.state.recovery.hung.lock().unwrap_or_else(|e| e.into_inner()).insert(job.id.clone());
        let fault = faults(self.state, jobs).into_iter().find(|f| f.code == "COMFY_HUNG" && f.scene == scene_of(job));
        self.restart(fault, processes).await
    }

    /// Close ComfyUI when `running` names its processes, then start it and wait for it.
    async fn restart(&self, culprit: Option<Fault>, running: Vec<ComfyProcess>) -> Value {
        let jobs = self.jobs();
        if let Some(scene) = culprit.and_then(|fault| fault.scene) {
            if crashed_twice(&jobs, &faults(self.state, &jobs), &scene) {
                let message = format!("Scene {} of project '{}' has taken ComfyUI down twice, so the app does not restart it again. Stop and tell the user.", scene.1, scene.0);
                return reply("gave_up", "none", message);
            }
        }
        let closing = !running.is_empty();
        if closing {
            let Ok(queue) = self.client.queue_listing().await else {
                return later(reply("busy", "none", "ComfyUI did not give its queue, so it is not closed. Call again."), 60);
            };
            let others = foreign_prompts(&queue, &jobs);
            if others > 0 {
                return reply("blocked", "none", format!("ComfyUI needs a restart, but its queue holds {others} job(s) the app did not send, so it is not closed. Stop and tell the user."));
            }
            let (host, pids): (Arc<dyn Host>, Vec<u32>) = (Arc::clone(&self.host), running.iter().map(|p| p.pid).collect());
            eprintln!("[VRGDG-RS ComfyUI] Closing ComfyUI (process {pids:?}) to restart it.");
            // Whether they are gone is checked below.
            let _ = blocking(move || {
                for pid in pids {
                    host.close(pid);
                }
            })
            .await;
            let begun = Instant::now();
            while !self.processes().await.is_empty() {
                if begun.elapsed() >= self.timing.closing {
                    return reply("blocked", "none", "The app could not close ComfyUI. Stop and ask the user to restart it.");
                }
                tokio::time::sleep(self.timing.poll).await;
            }
        }
        let (host, file) = (Arc::clone(&self.host), self.file.clone());
        eprintln!("[VRGDG-RS ComfyUI] Starting ComfyUI with {}.", file.display());
        let started = blocking(move || host.start(&file)).await.map_err(|e| e.message).and_then(|r| r.map_err(|e| e.to_string()));
        if let Err(e) = started {
            return reply("start_failed", "none", format!("ComfyUI could not be started: {e}. Stop and tell the user."));
        }
        *self.state.recovery.last_start.lock().unwrap_or_else(|e| e.into_inner()) = h3_jobs::model::now();
        let action = if closing { "restarted" } else { "started" };
        let begun = Instant::now();
        loop {
            if answers(&self.client).await {
                let mut done = reply("ready", action, "ComfyUI is back. Render the failed scene again.");
                done["seconds"] = json!(begun.elapsed().as_secs());
                return done;
            }
            if begun.elapsed() >= self.wait {
                break;
            }
            tokio::time::sleep(self.timing.poll).await;
        }
        if self.processes().await.is_empty() {
            return reply("start_failed", action, "The start file ran, but no ComfyUI process is there. Stop and ask the user to look at the ComfyUI window.");
        }
        later(reply("busy", action, "ComfyUI was started and is still loading. Call again."), 30)
    }
}

async fn run(state: &AppState, wait: Duration) -> Value {
    let cfg = &state.cfg;
    let client = ComfyClient::new(cfg.comfy_base());
    let off = |why: &str| reply("off", "none", format!("{why} Ask the user to start or restart ComfyUI."));
    if !cfg.comfy_restart_after_crash {
        return off("\"Restart ComfyUI after a crash\" is off in App Settings, so the app does not start or close ComfyUI.");
    }
    let file = PathBuf::from(cfg.comfy_start_file.trim());
    if !file.is_file() {
        return off("App Settings has no ComfyUI start file that exists.");
    }
    let Some(port) = process::local_port(cfg.comfy_base()) else {
        return off("ComfyUI is on another computer.");
    };
    let _one_at_a_time = state.recovery.running.lock().await;
    let (host, timing) = state.recovery.setup.read().unwrap_or_else(|e| e.into_inner()).clone();
    let look = Look { state, client, host, timing, port, file, wait };
    if answers(&look.client).await {
        look.answering().await
    } else {
        look.silent().await
    }
}

/// `POST /comfyui/recover` with an optional `wait_seconds` (default 180): how long to wait for a started ComfyUI before answering that it is still loading.
pub async fn recover(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let params = body_object(body)?;
    let wait = params.get("wait_seconds").and_then(Value::as_f64).filter(|s| s.is_finite()).unwrap_or(180.0).clamp(0.0, 600.0);
    let answer = run(&state, Duration::from_secs_f64(wait)).await;
    eprintln!("[VRGDG-RS ComfyUI] Recovery asked: {} ({}).", answer["state"].as_str().unwrap_or(""), answer["action"].as_str().unwrap_or(""));
    Ok(success(answer, None))
}
