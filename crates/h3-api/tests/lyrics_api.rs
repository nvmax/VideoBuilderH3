//! Lyric timing and scenes from timed lines through the API, against a small stand-in for ComfyUI.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use h3_project::AppConfig;
use reqwest::{Client, Method};
use serde_json::{json, Value};

const LYRICS: &str = "[Verse 1]\nWalking down the empty street\nLights are fading under my feet\n\n[Chorus]\nSing it loud tonight\nHold the morning light";

struct Server {
    base: String,
    client: Client,
    dir: tempfile::TempDir,
    queued: Arc<Mutex<Vec<Value>>>,
}

fn line(text: &str, start: f64, end: f64) -> Value {
    json!({"text": text, "start": start, "end": end, "type": "vocal", "words": []})
}

async fn start() -> Server {
    let queued: Arc<Mutex<Vec<Value>>> = Arc::default();
    let timed = json!({"duration": 30.0, "segments": [
        line("Walking down the empty street", 1.0, 5.0),
        line("Lights are fading under my feet", 5.0, 9.5),
        line("Sing it loud tonight", 14.0, 19.0),
        line("Hold the morning light", 19.0, 24.0),
    ]})
    .to_string();
    let comfy_dir = tempfile::tempdir().unwrap();
    let main_py = comfy_dir.path().join("ComfyUI").join("main.py").display().to_string();
    let comfy = Router::new()
        .route("/system_stats", get(move || async move { Json(json!({"system": {"argv": [main_py]}, "devices": []})) }))
        .route("/object_info", get(|| async {
            Json(json!({"VRGDG_TimestampedLyricsExtractor": {"input": {"optional": {"timed_words_json": ["STRING"]}}}, "VRGDG_GetStems": {}, "VRGDG_ShowText": {}, "EmptyAudio": {}}))
        }))
        .route(
            "/prompt",
            post(|State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push(body["prompt"].clone());
                Json(json!({"prompt_id": "p1", "number": 1, "node_errors": {}}))
            }),
        )
        .route("/history/{id}", get(move |axum::extract::Path(id): axum::extract::Path<String>| {
            let timed = timed.clone();
            async move { Json(json!({ id: {"status": {"status_str": "success", "messages": []}, "outputs": {"963": {"text": [timed]}}} })) }
        }))
        .with_state(Arc::clone(&queued));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let comfy_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, comfy).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    let project = root.join("Demo");
    std::fs::create_dir_all(&project).unwrap();
    let song = project.join("song.wav");
    std::fs::write(&song, b"RIFF").unwrap();
    let session = json!({
        "project_name": "Demo", "revision": 1, "video_engine": "minimax_h3", "audio_path": song.display().to_string(),
        "lyric_mapper": {"source_text": LYRICS, "lines": []}, "segments": []
    });
    std::fs::write(project.join("vrgdg_builder_session.json"), serde_json::to_string_pretty(&session).unwrap()).unwrap();
    let cfg = AppConfig { comfy_url, project_root: root, ..AppConfig::default() };
    let state = h3_api::build_state(cfg, &dir.path().join("jobs.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, h3_api::router(state)).await.unwrap() });
    // Keep the temp folder of the stand-in alive for the whole test.
    std::mem::forget(comfy_dir);
    Server { base: format!("http://{addr}/api/v1"), client: Client::builder().timeout(Duration::from_secs(30)).build().unwrap(), dir, queued }
}

impl Server {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self.client.request(method, format!("{}{}", self.base, path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn job(&self, path: &str, body: Value) -> Value {
        let (code, response) = self.call(Method::POST, path, Some(body)).await;
        assert_eq!(code, 202, "{response}");
        let id = response["data"]["job_id"].as_str().unwrap().to_string();
        for _ in 0..200 {
            let (_, body) = self.call(Method::GET, &format!("/jobs/{id}"), None).await;
            if ["succeeded", "failed", "cancelled"].contains(&body["data"]["status"].as_str().unwrap_or("")) {
                return body["data"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job {id} did not finish");
    }

    fn segments(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.path().join("projects/Demo/vrgdg_builder_session.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["segments"].as_array().cloned().unwrap_or_default()
    }
}

#[tokio::test]
async fn lyrics_are_timed_and_become_scenes() {
    let s = start().await;

    let job = s.job("/projects/Demo/lyrics/align", json!({"segment_mode": "reference_lines"})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    assert_eq!(job["result"]["lines"], 4);
    let saved = s.dir.path().join("projects/Demo/project_context/timestamped_lyrics.json");
    assert!(saved.is_file());
    let graph = s.queued.lock().unwrap()[0].clone();
    assert_eq!(graph["962"]["inputs"]["segment_mode"], "reference_lines");
    assert!(graph["962"]["inputs"]["reference_lyrics"].as_str().unwrap().contains("Walking down the empty street"));
    assert!(graph["28:114"]["inputs"]["audio_file_path"].as_str().unwrap().ends_with("song.wav"));

    let job = s.job("/projects/Demo/timeline/from-lines", json!({"min_scene_seconds": 2.0, "max_scene_seconds": 8.0, "use_saved_alignment": true})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    let scenes = s.segments();
    assert_eq!(job["result"]["scenes"].as_u64().unwrap() as usize, scenes.len());
    assert!(scenes.len() >= 4);
    assert!(scenes.iter().any(|x| x["lyric_text"] == "Sing it loud tonight" && x["lyric_section"] == "Chorus"));
    assert!(scenes.iter().any(|x| x["lyric_no_lip_sync"] == true), "the gap becomes an instrumental scene");
    assert!(scenes.windows(2).all(|w| w[0]["end"].as_f64().unwrap() <= w[1]["start"].as_f64().unwrap() + 1e-6));
    assert_eq!(s.queued.lock().unwrap().len(), 1, "a saved alignment is not timed again");

    // A project that has scenes needs replace_existing.
    let job = s.job("/projects/Demo/timeline/from-lines", json!({"use_saved_alignment": true})).await;
    assert_eq!((job["status"].as_str(), job["error"]["code"].as_str()), (Some("failed"), Some("VALIDATION_ERROR")));
    let job = s.job("/projects/Demo/timeline/from-lines", json!({"use_saved_alignment": true, "replace_existing": true, "segment_mode": "nonsense"})).await;
    assert_eq!(job["error"]["code"], "VALIDATION_ERROR");
    let job = s.job("/projects/Demo/timeline/from-lines", json!({"replace_existing": true})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    assert_eq!(s.queued.lock().unwrap().len(), 2, "without use_saved_alignment the song is timed again");
}

impl Server {
    fn session(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.path().join("projects/Demo/vrgdg_builder_session.json")).unwrap()).unwrap()
    }

    fn set(&self, key: &str, value: Value) {
        let mut session = self.session();
        session[key] = value;
        std::fs::write(self.dir.path().join("projects/Demo/vrgdg_builder_session.json"), serde_json::to_string(&session).unwrap()).unwrap();
    }
}

fn two_scenes() -> Value {
    json!([{"id": "seg_a", "start": 0, "end": 12, "approved_image_path": "x.png"}, {"id": "seg_b", "start": 12, "end": 14, "lyric_text": "mine"}, {"id": "seg_c", "start": 14, "end": 30}])
}

#[tokio::test]
async fn lyrics_go_onto_existing_scenes_without_moving_them() {
    let s = start().await;
    s.set("segments", two_scenes());
    let job = s.job("/projects/Demo/lyrics/align", json!({})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    assert_eq!((job["result"]["scenes_updated"].as_u64(), job["result"]["source"].as_str()), (Some(3), Some("whisper")));
    let scenes = s.segments();
    assert_eq!(scenes[0]["lyric_text"], "Walking down the empty street Lights are fading under my feet");
    assert_eq!((scenes[1]["lyric_text"].as_str(), scenes[1]["lyric_no_lip_sync"].as_bool()), (Some("[instrumental]"), Some(true)));
    assert_eq!(scenes[2]["lyric_text"], "Sing it loud tonight Hold the morning light");
    assert_eq!((scenes[0]["end"].as_f64(), scenes[0]["approved_image_path"].as_str()), (Some(12.0), Some("x.png")));
    assert_eq!(s.session()["show_timeline_lyric_notes"], true);
    assert_eq!(s.queued.lock().unwrap()[0]["962"]["inputs"]["segment_mode"], "reference_scene_words");

    s.set("segments", two_scenes());
    s.job("/projects/Demo/lyrics/align", json!({"replace_all": false})).await;
    assert_eq!(s.segments()[1]["lyric_text"], "mine");
    s.set("segments", two_scenes());
    s.job("/projects/Demo/lyrics/align", json!({"apply_to_timeline": false})).await;
    assert!(s.segments()[0]["lyric_text"].is_null());
}

#[tokio::test]
async fn timed_words_reach_the_node_and_a_failing_elevenlabs_falls_back_to_whisper() {
    let s = start().await;
    let job = s.job("/projects/Demo/lyrics/align", json!({"words": [{"text": "Walking", "start": 1.0, "end": 1.5}]})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    assert_eq!(job["result"]["source"], "provided");
    let graph = s.queued.lock().unwrap()[0].clone();
    assert_eq!(graph["28:114"]["class_type"], "EmptyAudio");
    assert!(graph["962"]["inputs"]["timed_words_json"].as_str().unwrap().contains("Walking"));
    let job = s.job("/projects/Demo/lyrics/align", json!({"words": []})).await;
    assert_eq!(job["error"]["code"], "VALIDATION_ERROR");

    // A saved key, with a stand-in that cannot split the song: no call reaches ElevenLabs and Whisper times it.
    s.set("elevenlabs_api_key_project", json!("sk-test-secret"));
    let job = s.job("/projects/Demo/lyrics/align", json!({})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    assert_eq!(job["result"]["source"], "whisper");
    assert!(job["result"]["warnings"][0].as_str().unwrap().contains("ElevenLabs was not used"), "{job}");
    assert!(!job.to_string().contains("sk-test-secret"));
    assert_eq!(s.queued.lock().unwrap().last().unwrap()["28:114"]["class_type"], "VRGDG_GetStems");
}

#[tokio::test]
async fn a_chosen_no_lip_sync_stays_but_an_automatic_one_is_redone() {
    let s = start().await;
    s.set(
        "segments",
        json!([
            {"id": "seg_a", "start": 0, "end": 12, "lyric_no_lip_sync": true},
            {"id": "seg_b", "start": 12, "end": 14, "lyric_text": "mine"},
            {"id": "seg_c", "start": 14, "end": 30, "lyric_text": "[instrumental]", "lyric_no_lip_sync": true},
        ]),
    );
    let job = s.job("/projects/Demo/lyrics/align", json!({})).await;
    assert_eq!(job["status"], "succeeded", "{job}");
    let flags: Vec<bool> = s.segments().iter().map(|x| x["lyric_no_lip_sync"] == true).collect();
    assert_eq!(flags, [true, true, false]);
}
