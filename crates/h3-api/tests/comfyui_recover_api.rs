//! `POST /comfyui/recover` through the real router, against a stand-in ComfyUI and a stand-in computer: no process is looked at, closed or started.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use h3_api::comfy_recover::{Host, Timing};
use h3_api::AppState;
use h3_comfy::process::ComfyProcess;
use h3_jobs::{Handler, JobCtx, JobError, ProgressUpdate};
use h3_project::AppConfig;
use serde_json::{json, Value};

const OLD_LOG: &str = "2000-01-01T00:00:00.000000";

/// What the stand-in ComfyUI says.
#[derive(Clone)]
struct Stand {
    queue: Arc<Mutex<Value>>,
}

impl Default for Stand {
    fn default() -> Self {
        Self { queue: Arc::new(Mutex::new(json!({"queue_running": [], "queue_pending": []}))) }
    }
}

impl Stand {
    fn running(&self, prompt_id: &str, client_id: &str) {
        *self.queue.lock().unwrap() = json!({"queue_running": [[0, prompt_id, {}, {"client_id": client_id}, []]], "queue_pending": []});
    }

    async fn serve(&self, port: u16) -> u16 {
        let app = Router::new()
            .route("/system_stats", get(|| async { Json(json!({"system": {}})) }))
            .route("/queue", get(|State(stand): State<Stand>| async move { Json(stand.queue.lock().unwrap().clone()) }).post(|| async { "" }))
            .route("/interrupt", post(|| async { "" }))
            .route("/internal/logs/raw", get(|| async { Json(json!({"entries": [{"t": OLD_LOG, "m": "x"}]})) }))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }
}

struct Computer {
    processes: Mutex<Vec<ComfyProcess>>,
    closed: Mutex<Vec<u32>>,
    starts: Mutex<u32>,
    idle: AtomicBool,
    /// The port to open a stand-in ComfyUI on when it is started, for a test that begins with a dead one.
    open_on_start: Mutex<Option<u16>>,
    runtime: tokio::runtime::Handle,
    stand: Stand,
}

impl Host for Computer {
    fn processes(&self, _port: u16) -> Vec<ComfyProcess> {
        self.processes.lock().unwrap().clone()
    }

    fn close(&self, pid: u32) -> bool {
        self.closed.lock().unwrap().push(pid);
        self.processes.lock().unwrap().retain(|p| p.pid != pid);
        true
    }

    fn start(&self, _file: &Path) -> std::io::Result<()> {
        *self.starts.lock().unwrap() += 1;
        if let Some(port) = self.open_on_start.lock().unwrap().take() {
            let stand = self.stand.clone();
            self.runtime.spawn(async move { stand.serve(port).await });
        }
        Ok(())
    }

    fn gpus_idle(&self) -> bool {
        self.idle.load(Ordering::SeqCst)
    }
}

struct Setup {
    base: String,
    state: Arc<AppState>,
    computer: Arc<Computer>,
    stand: Stand,
    _dir: tempfile::TempDir,
}

/// An address with nothing behind it.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The app with the setting `on`. With `up` the stand-in ComfyUI runs, with one process, else nothing is there until it is started.
async fn setup(on: bool, up: bool) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let start_file = dir.path().join("run.bat");
    std::fs::write(&start_file, "").unwrap();
    let stand = Stand::default();
    let port = if up { stand.serve(0).await } else { free_port() };
    let computer = Arc::new(Computer {
        processes: Mutex::new(if up { vec![ComfyProcess { pid: 4242, started: 0 }] } else { Vec::new() }),
        closed: Default::default(),
        starts: Default::default(),
        idle: AtomicBool::new(true),
        open_on_start: Mutex::new((!up).then_some(port)),
        runtime: tokio::runtime::Handle::current(),
        stand: stand.clone(),
    });
    let cfg = AppConfig {
        comfy_url: format!("http://127.0.0.1:{port}"),
        project_root: projects,
        comfy_output_dir: dir.path().display().to_string(),
        comfy_restart_after_crash: on,
        comfy_start_file: start_file.display().to_string(),
        ..AppConfig::default()
    };
    let state = h3_api::build_state(cfg, &dir.path().join("jobs.db")).unwrap();
    let timing = Timing {
        dead_checks: 3,
        dead_check_every: Duration::from_millis(20),
        silent: Duration::from_secs(60),
        ignored_cancel: Duration::from_millis(300),
        poll: Duration::from_millis(50),
        closing: Duration::from_secs(2),
    };
    state.recovery.replace(computer.clone(), timing);
    // A stand-in render: it names its scene and prompt, then fails with `code`, or runs until it is cancelled.
    let handler: Handler = Arc::new(|ctx: JobCtx| {
        Box::pin(async move {
            if let Some(prompt) = ctx.params["prompt"].as_str() {
                ctx.set_prompt_id(prompt);
            }
            ctx.progress(ProgressUpdate { scene_id: ctx.params["scene_id"].as_str().map(str::to_string), stage: "rendering".into(), ..Default::default() });
            match ctx.params["code"].as_str() {
                Some(code) => Err(JobError::new(code, "stand-in failure")),
                None => {
                    while !ctx.is_cancelled() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(JobError::cancelled())
                }
            }
        })
    });
    state.jobs.register("test.render", handler);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = h3_api::router(Arc::clone(&state));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Setup { base, state, computer, stand, _dir: dir }
}

impl Setup {
    async fn recover(&self) -> Value {
        let reply = reqwest::Client::new().post(format!("{}/api/v1/comfyui/recover", self.base)).json(&json!({"wait_seconds": 15})).send().await.unwrap();
        assert_eq!(reply.status().as_u16(), 200);
        reply.json::<Value>().await.unwrap()["data"].clone()
    }

    /// Run a stand-in render until it has failed, or until it is running when it has no `code`.
    async fn render(&self, params: Value) -> String {
        let fails = params.get("code").is_some();
        let id = self.state.jobs.submit("test.render", Some("Song"), params, true).unwrap().id;
        for _ in 0..200 {
            let job = self.state.jobs.get(&id).unwrap();
            if (fails && job.is_terminal()) || (!fails && job.status == "running" && !job.comfy["prompt_ids"].as_array().unwrap().is_empty()) {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the stand-in render did not get there");
    }

    fn starts(&self) -> u32 {
        *self.computer.starts.lock().unwrap()
    }

    fn closed(&self) -> Vec<u32> {
        self.computer.closed.lock().unwrap().clone()
    }
}

fn said(reply: &Value) -> (&str, &str) {
    (reply["state"].as_str().unwrap(), reply["action"].as_str().unwrap())
}

#[tokio::test]
async fn nothing_is_done_while_the_setting_is_off() {
    let s = setup(false, false).await;
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("off", "none"), "{reply}");
    assert_eq!(s.starts(), 0);
}

#[tokio::test]
async fn a_dead_comfyui_is_started() {
    let s = setup(true, false).await;
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("ready", "started"), "{reply}");
    assert_eq!((s.starts(), s.closed().len()), (1, 0));
}

#[tokio::test]
async fn a_silent_comfyui_with_a_process_is_left_alone() {
    let s = setup(true, false).await;
    s.computer.processes.lock().unwrap().push(ComfyProcess { pid: 1, started: 0 });
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("busy", "none"), "{reply}");
    assert_eq!((s.starts(), s.closed().len()), (0, 0));
}

#[tokio::test]
async fn a_healthy_comfyui_is_ready() {
    let s = setup(true, true).await;
    assert_eq!(said(&s.recover().await), ("ready", "none"));
    assert_eq!((s.starts(), s.closed().len()), (0, 0));
}

#[tokio::test]
async fn a_broken_comfyui_is_closed_and_started() {
    let s = setup(true, true).await;
    s.render(json!({"scene_id": "seg_1", "code": "COMFY_BROKEN"})).await;
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("ready", "restarted"), "{reply}");
    assert_eq!((s.starts(), s.closed()), (1, vec![4242]));
}

#[tokio::test]
async fn it_is_not_closed_while_it_holds_a_job_the_app_did_not_send() {
    let s = setup(true, true).await;
    s.render(json!({"scene_id": "seg_1", "code": "COMFY_BROKEN"})).await;
    s.stand.running("someone-elses", "a-browser-tab");
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("blocked", "none"), "{reply}");
    assert_eq!((s.starts(), s.closed().len()), (0, 0));
}

#[tokio::test]
async fn a_render_that_makes_progress_or_uses_the_gpu_is_not_cancelled() {
    let s = setup(true, true).await;
    let job = s.render(json!({"scene_id": "seg_1", "prompt": "p1"})).await;
    s.stand.running("p1", "vrgdg_h3_studio_1_1");
    s.computer.idle.store(false, Ordering::SeqCst);
    assert_eq!(said(&s.recover().await), ("busy", "none"));
    assert_eq!(s.state.jobs.get(&job).unwrap().status, "running");
    assert_eq!((s.starts(), s.closed().len()), (0, 0));
}

#[tokio::test]
async fn a_hung_render_is_cancelled_first_and_comfyui_restarted_when_it_ignores_that() {
    let s = setup(true, true).await;
    let job = s.render(json!({"scene_id": "seg_1", "prompt": "p1"})).await;
    s.stand.running("p1", "vrgdg_h3_studio_1_1");
    let first = s.recover().await;
    assert_eq!(said(&first), ("hung_suspected", "cancelled"), "{first}");
    assert_eq!((s.starts(), s.closed().len()), (0, 0));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(s.state.jobs.get(&job).unwrap().status, "cancelled");
    // The stand-in ComfyUI still runs the prompt: the cancel was ignored.
    let second = s.recover().await;
    // Closing is refused while its queue lists a foreign job, and the app's own stuck one is not foreign.
    assert_eq!(said(&second), ("ready", "restarted"), "{second}");
    assert_eq!((s.starts(), s.closed()), (1, vec![4242]));
}

#[tokio::test]
async fn a_scene_that_took_comfyui_down_twice_is_not_restarted_for_again() {
    let s = setup(true, false).await;
    s.render(json!({"scene_id": "seg_4", "code": "COMFY_CRASHED"})).await;
    s.render(json!({"scene_id": "seg_4", "code": "COMFY_CRASHED"})).await;
    let reply = s.recover().await;
    assert_eq!(said(&reply), ("gave_up", "none"), "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("seg_4"), "{reply}");
    assert_eq!(s.starts(), 0);
}

#[tokio::test]
async fn two_crashes_on_different_scenes_do_not_stop_it() {
    let s = setup(true, false).await;
    s.render(json!({"scene_id": "seg_4", "code": "COMFY_CRASHED"})).await;
    s.render(json!({"scene_id": "seg_5", "code": "COMFY_CRASHED"})).await;
    assert_eq!(said(&s.recover().await), ("ready", "started"));
}
