//! RefPacks in H3 Studio: the Builder's `/vrgdg/refpack/*` routes, the agent API's `/refpacks`, card bindings and a scene's pack
//! parts, against a stand-in ComfyUI that serves the pack nodes. The scene view and bindings are compared with the pack's own
//! (`fixtures/refpack/agent_view.json`, `tools/make_refpack_fixtures.py`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post};
use axum::Json;
use h3_project::AppConfig;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method};
use serde_json::{json, Value};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";
const BUILD: &str = "VRGDG_RefPackBuild";
const EXPORT: &str = "VRGDG_RefPackExportBExplains";

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/refpack/agent_view.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn write_header(root: &Path, name: &str, header: &str) {
    let path = root.join(format!("{name}.safetensors"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header.as_bytes());
    std::fs::write(path, bytes).unwrap();
}

/// A one part character pack, as the stand-in build node saves it.
fn built_header(name: &str) -> String {
    json!({
        "__metadata__": {
            "refmod_meta": json!({"_format_version": 5, "kind": "bundle", "name": name, "members": [{"kind": "image", "name": "face"}]}).to_string(),
            "vrgdg_refpack": json!({"format": "vrgdg.refpack", "version": 1, "name": name, "type": "character",
                "parts": [{"id": "face", "role": "identity", "label": "Face", "members": [0]}]}).to_string(),
        },
        "ref_0": {"shape": [1, 24, 1, 4, 4]},
    })
    .to_string()
}

#[derive(Default)]
struct Comfy {
    /// The node classes this ComfyUI has.
    nodes: Vec<&'static str>,
    prompts: Vec<Value>,
    history: HashMap<String, Value>,
    /// The error the next queued prompt ends with.
    fail_with: Option<String>,
}

type Shared = Arc<(Mutex<Comfy>, PathBuf)>;

async fn queue(State(shared): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    let (comfy, refmods) = (&shared.0, &shared.1);
    let mut comfy = comfy.lock().unwrap();
    let node = body["prompt"]["1"].clone();
    comfy.prompts.push(node.clone());
    let id = format!("p{}", comfy.prompts.len());
    let class = node["class_type"].as_str().unwrap_or("").to_string();
    let entry = if let Some(message) = comfy.fail_with.take() {
        json!({"status": {"status_str": "error", "messages": [["execution_error", {"node_id": "1", "node_type": class, "exception_message": message}]]}, "outputs": {}})
    } else {
        let text = if class == BUILD {
            let spec: Value = serde_json::from_str(node["inputs"]["spec"].as_str().unwrap()).unwrap();
            let name = format!("packs/{}/{}", spec["type"].as_str().unwrap(), spec["name"].as_str().unwrap());
            write_header(refmods, &name, &built_header(spec["name"].as_str().unwrap()));
            json!({"name": name, "parts": [{"id": "face"}], "from": "the node"}).to_string()
        } else {
            format!("references/{}.references.safetensors", node["inputs"]["pack"].as_str().unwrap().rsplit('/').next().unwrap())
        };
        json!({"status": {"status_str": "success", "messages": []}, "outputs": {"1": {"text": [text]}}})
    };
    comfy.history.insert(id.clone(), entry);
    Json(json!({"prompt_id": id, "number": 1}))
}

async fn fake_comfy(root: &Path) -> (String, Shared) {
    let refmods = root.join("models").join("refmods");
    std::fs::create_dir_all(&refmods).unwrap();
    let shared: Shared = Arc::new((Mutex::new(Comfy { nodes: vec![BUILD, EXPORT], ..Comfy::default() }), refmods.clone()));
    let folders = json!({"refmods": [refmods.display().to_string()], "checkpoints": [root.join("models").join("checkpoints").display().to_string()]});
    let main = root.join("ComfyUI").join("main.py").display().to_string();
    let app = axum::Router::new()
        .route("/internal/folder_paths", get(move || async move { Json(folders) }))
        .route("/system_stats", get(move || async move { Json(json!({"system": {"argv": [main]}, "devices": []})) }))
        .route(
            "/object_info/{class}",
            get(|State(s): State<Shared>, UrlPath(class): UrlPath<String>| async move {
                let has = s.0.lock().unwrap().nodes.iter().any(|n| *n == class);
                let mut info = serde_json::Map::new();
                if has {
                    info.insert(class, json!({"input": {}}));
                }
                Json(Value::Object(info))
            }),
        )
        .route("/prompt", post(queue))
        .route(
            "/history/{id}",
            get(|State(s): State<Shared>, UrlPath(id): UrlPath<String>| async move {
                let found = s.0.lock().unwrap().history.get(&id).cloned();
                Json(found.map_or_else(|| json!({}), |entry| json!({ id: entry })))
            }),
        )
        .with_state(Arc::clone(&shared));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), shared)
}

struct Studio {
    base: String,
    http: Client,
    refmods: PathBuf,
    projects: PathBuf,
    comfy: Shared,
    dir: tempfile::TempDir,
}

async fn start() -> Studio {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
    // Without the Windows `\\?\` prefix canonicalize adds, which the folder lists of ComfyUI do not use.
    let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
    let (comfy_url, comfy) = fake_comfy(&root).await;
    let projects = root.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    let cfg = AppConfig { comfy_url, project_root: projects.clone(), ..AppConfig::default() };
    let state = h3_api::build_state(cfg, &root.join("jobs.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, h3_api::router(state)).await.unwrap() });
    Studio { base: format!("http://{addr}"), http: Client::builder().timeout(Duration::from_secs(60)).build().unwrap(), refmods: root.join("models").join("refmods"), projects, comfy, dir }
}

impl Studio {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        self.call(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.call(Method::POST, path, Some(body)).await
    }

    fn agent_files(&self) {
        for (name, header) in fixture()["files"].as_object().unwrap() {
            write_header(&self.refmods, name, header.as_str().unwrap());
        }
    }

    fn prompts(&self) -> Vec<Value> {
        self.comfy.0.lock().unwrap().prompts.clone()
    }

    fn project(&self, name: &str, session: &Value) {
        let folder = self.projects.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("vrgdg_builder_session.json"), session.to_string()).unwrap();
    }

    fn session(&self, name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.projects.join(name).join("vrgdg_builder_session.json")).unwrap()).unwrap()
    }

    async fn finished(&self, started: &Value) -> Value {
        let id = started["data"]["job_id"].as_str().unwrap().to_string();
        for _ in 0..400 {
            let (_, body) = self.get(&format!("/api/v1/jobs/{id}")).await;
            if ["succeeded", "failed", "cancelled"].contains(&body["data"]["status"].as_str().unwrap_or("")) {
                return body["data"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job {id} did not finish");
    }
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn the_builder_lists_previews_and_deletes_packs() {
    let s = start().await;
    s.agent_files();
    std::fs::write(s.refmods.join("packs/character/Gabriel.preview.png"), PNG).unwrap();

    let (status, library) = s.get("/vrgdg/refmod/library").await;
    assert_eq!(status, 200, "{library}");
    assert_eq!(names(&library["refmods"]), ["background/Street"], "packs stay out of the RefMod list");
    assert_eq!(names(&library["refpacks"]), ["packs/character/Gabriel", "packs/location/Stage"]);
    assert!(library["refpacks"][0].get("path").is_none() && library["refpacks"][0].get("directory").is_none());
    let (_, folder) = s.get("/vrgdg/refmod/library?folder=background").await;
    assert_eq!((names(&folder["refmods"]), folder["refpacks"].clone()), (vec!["background/Street"], json!([])), "a folder asks for RefMods only");

    let (status, body) = s.get("/vrgdg/refpack/library?type=location").await;
    assert_eq!((status, names(&body["refpacks"])), (200, vec!["packs/location/Stage"]), "{body}");

    for path in ["/vrgdg/refpack/preview?name=packs/character/Gabriel", "/vrgdg/refmod/preview?name=packs/character/Gabriel"] {
        let response = s.http.get(format!("{}{path}", s.base)).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-cache");
        assert_eq!(response.bytes().await.unwrap().as_ref(), PNG);
    }
    let (status, body) = s.get("/vrgdg/refpack/preview?name=packs/location/Stage").await;
    assert_eq!((status, body["error"].as_str()), (404, Some("No preview for this RefPack.")));
    let (status, body) = s.get("/vrgdg/refmod/preview?name=nothing").await;
    assert_eq!((status, body["error"].as_str()), (404, Some("No preview for this RefMod.")));

    let (status, body) = s.post("/vrgdg/refpack/delete", json!({"name": "background/Street"})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("No RefPack named 'background/Street'.")), "{body}");
    let (status, body) = s.post("/vrgdg/refpack/delete", json!({"name": "packs/character/Gabriel"})).await;
    assert_eq!((status, body["name"].as_str()), (200, Some("packs/character/Gabriel")), "{body}");
    assert!(!s.refmods.join("packs/character/Gabriel.preview.png").exists() && !s.refmods.join("packs/character/Gabriel.safetensors").exists());

    // BExplains files are listed from models/refpacks.
    let bex = s.refmods.parent().unwrap().join("refpacks");
    write_header(&bex, "solo", &json!({"__metadata__": {"bexplains_refpack": json!({"name": "Solo", "entries": [{"kind": "image", "latent_key": "latent"}]}).to_string()}, "latent": {"shape": [1, 24, 1, 4, 4]}}).to_string());
    let (status, body) = s.get("/vrgdg/refpack/bexplains").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["files"], json!([{"file": "solo.safetensors", "bundle": false, "groups": [{"index": 0, "name": "Solo", "role": "identity", "kind": "image", "count": 1}]}]));
}

#[tokio::test]
async fn a_source_file_is_uploaded_to_comfyuis_temp_folder() {
    let s = start().await;
    let data = vec![7u8; 3 * 1024 * 1024];
    let form = Form::new().text("note", "first").part("file", Part::bytes(data.clone()).file_name("Voice Take.WAV"));
    let response = s.http.post(format!("{}/vrgdg/refpack/upload", s.base)).multipart(form).send().await.unwrap();
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, 200, "{body}");
    let path = PathBuf::from(body["path"].as_str().unwrap());
    let temp = s.dir.path().join("ComfyUI").join("temp").join("vrgdg_refpack_uploads");
    assert_eq!(path.parent().unwrap().canonicalize().unwrap(), temp.canonicalize().unwrap(), "{body}");
    assert_eq!(path.extension().unwrap(), "wav");
    assert_eq!(std::fs::read(&path).unwrap(), data);

    for (form, message) in [
        (Form::new().part("file", Part::bytes(vec![1u8; 10]).file_name("run.exe")), "'.exe' is not a supported picture, video or audio file."),
        (Form::new().part("file", Part::bytes(vec![1u8; 10]).file_name("noextension")), "'noextension' is not a supported picture, video or audio file."),
        (Form::new().text("other", "x"), "Send the file as the 'file' field."),
    ] {
        let response = s.http.post(format!("{}/vrgdg/refpack/upload", s.base)).multipart(form).send().await.unwrap();
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap();
        assert_eq!((status, body["error"].as_str()), (400, Some(message)), "{body}");
    }
    assert_eq!(std::fs::read_dir(&temp).unwrap().count(), 1, "a refused upload leaves nothing behind");
}

#[tokio::test]
async fn creating_and_exporting_a_pack_runs_the_pack_nodes() {
    let s = start().await;
    let request = json!({"name": "Hero", "type": "character", "extra": "kept", "parts": [{"role": "identity", "sources": [{"refmod": "identity/hero"}]}]});

    // A request that cannot work never reaches ComfyUI.
    let (status, body) = s.post("/vrgdg/refpack/create", json!({"name": "Hero", "type": "thing", "parts": []})).await;
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().starts_with("Pack type must be one of: character, creature"), "{body}");
    assert!(s.prompts().is_empty());

    // An older node pack is told to update.
    s.comfy.0.lock().unwrap().nodes = vec![];
    let (status, body) = s.post("/vrgdg/refpack/create", request.clone()).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("RefPacks need the VRGDG node VRGDG_RefPackBuild. Update the node pack (comfyui-vrgamedevgirl) in ComfyUI and restart ComfyUI.")), "{body}");
    assert!(s.prompts().is_empty());
    s.comfy.0.lock().unwrap().nodes = vec![BUILD, EXPORT];

    let (status, body) = s.post("/vrgdg/refpack/create", request.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!((body["refpack"]["name"].as_str(), body["refpack"]["from"].as_str()), (Some("packs/character/Hero"), Some("the node")), "{body}");
    let node = s.prompts()[0].clone();
    assert_eq!(node["class_type"], BUILD);
    let sent: Value = serde_json::from_str(node["inputs"]["spec"].as_str().unwrap()).unwrap();
    assert_eq!(sent, request, "the node gets the request as it came");

    // The same name again needs overwrite, found on disk before anything is queued.
    let (status, body) = s.post("/vrgdg/refpack/create", request.clone()).await;
    let path = s.refmods.join("packs").join("character").join("Hero.safetensors");
    assert_eq!((status, body["exists"].as_bool()), (409, Some(true)), "{body}");
    assert_eq!(PathBuf::from(body["path"].as_str().unwrap()), path);
    assert_eq!(body["error"].as_str().unwrap(), format!("A RefPack already exists at {}.", body["path"].as_str().unwrap()));
    assert_eq!(s.prompts().len(), 1);
    let mut replace = request.clone();
    replace["overwrite"] = json!(true);
    assert_eq!(s.post("/vrgdg/refpack/create", replace.clone()).await.0, 200);

    // The node's own message is the answer, and a pack saved meanwhile is still a conflict.
    s.comfy.0.lock().unwrap().fail_with = Some("Part 'Face' mixes image, video. Put each kind in its own part.\n".into());
    let (status, body) = s.post("/vrgdg/refpack/create", replace.clone()).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("Part 'Face' mixes image, video. Put each kind in its own part.")), "{body}");
    s.comfy.0.lock().unwrap().fail_with = Some("A RefPack already exists at D:\\refmods\\packs\\character\\Hero.safetensors.".into());
    let (status, body) = s.post("/vrgdg/refpack/create", replace).await;
    assert_eq!((status, body["path"].as_str()), (409, Some("D:\\refmods\\packs\\character\\Hero.safetensors")), "{body}");

    let (status, body) = s.post("/vrgdg/refpack/export_bexplains", json!({"name": "packs/character/Nobody"})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("No RefPack named 'packs/character/Nobody'.")), "{body}");
    let queued = s.prompts().len();
    for _ in 0..2 {
        let (status, body) = s.post("/vrgdg/refpack/export_bexplains", json!({"name": "packs/character/Hero", "filename": " Hero ", "overwrite": true})).await;
        assert_eq!((status, body["file"].as_str(), body["parts"].as_i64()), (200, Some("references/Hero.references.safetensors"), Some(1)), "{body}");
    }
    let exports = s.prompts()[queued..].to_vec();
    assert_eq!((exports[0]["class_type"].as_str(), exports[0]["inputs"]["pack"].as_str(), exports[0]["inputs"]["filename"].as_str(), exports[0]["inputs"]["overwrite"].as_bool()), (Some(EXPORT), Some("packs/character/Hero"), Some("Hero"), Some(true)));
    assert_ne!(exports[0]["inputs"]["run"], exports[1]["inputs"]["run"], "each export runs again, ComfyUI does not answer from its cache");
    s.comfy.0.lock().unwrap().nodes = vec![BUILD];
    let (status, body) = s.post("/vrgdg/refpack/export_bexplains", json!({"name": "packs/character/Hero"})).await;
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("VRGDG_RefPackExportBExplains. Update the node pack"), "{body}");
}

#[tokio::test]
async fn agents_list_and_create_packs() {
    let s = start().await;
    s.agent_files();
    let expected = fixture()["listing"].clone();
    let (status, body) = s.get("/api/v1/refpacks").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"], expected);
    let (_, one) = s.get("/api/v1/refpacks?type=location").await;
    assert_eq!(names(&one["data"]["refpacks"]), ["packs/location/Stage"]);
    let (_, one) = s.get("/api/v1/refpacks?name=packs/character/Gabriel").await;
    assert_eq!(one["data"]["refpacks"], json!([expected["refpacks"][0]]));
    let (status, body) = s.get("/api/v1/refpacks?type=planet").await;
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("VALIDATION_ERROR")), "{body}");
    let (status, body) = s.get("/api/v1/refpacks?name=packs/character/Nobody").await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["message"], "RefPack 'packs/character/Nobody' is not saved. Available: packs/character/Gabriel, packs/location/Stage.");

    for bad in [json!({}), json!({"name": "A", "type": "character", "parts": []}), json!({"name": "A", "type": "thing", "parts": [{}]})] {
        let (status, body) = s.post("/api/v1/refpacks", bad.clone()).await;
        assert_eq!((status, body["error"]["code"].as_str()), (400, Some("VALIDATION_ERROR")), "{bad}: {body}");
    }
    let (_, jobs) = s.get("/api/v1/jobs").await;
    assert!(jobs["data"].as_array().is_none_or(Vec::is_empty), "no job was made: {jobs}");

    let request = json!({"name": "Hero", "type": "character", "overwrite": null, "other": 1, "parts": [{"role": "identity", "sources": [{"refmod": "identity/hero"}]}]});
    let (status, started) = s.post("/api/v1/refpacks", request.clone()).await;
    assert_eq!(status, 202, "{started}");
    let job = s.finished(&started).await;
    assert_eq!((job["type"].as_str(), job["status"].as_str()), (Some("refpack.create"), Some("succeeded")), "{job}");
    assert_eq!(job["result"]["name"], "packs/character/Hero");
    assert!(job["result"]["prompt_guide"].as_str().unwrap().starts_with("Hero is a character RefPack."), "{job}");
    let sent: Value = serde_json::from_str(s.prompts()[0]["inputs"]["spec"].as_str().unwrap()).unwrap();
    assert_eq!(sent, json!({"name": "Hero", "type": "character", "parts": request["parts"]}), "only the request's own keys are sent");

    let (_, started) = s.post("/api/v1/refpacks", request).await;
    let job = s.finished(&started).await;
    assert_eq!((job["status"].as_str(), job["error"]["code"].as_str(), job["error"]["details"]["exists"].as_bool()), (Some("failed"), Some("VALIDATION_ERROR"), Some(true)), "{job}");
    assert!(job["error"]["message"].as_str().unwrap().ends_with(". Send overwrite: true to replace it."), "{job}");
}

#[tokio::test]
async fn cards_are_bound_to_packs_as_the_pack_binds_them() {
    let s = start().await;
    s.agent_files();
    let data = fixture();
    for (number, case) in data["bindings"].as_array().unwrap().iter().enumerate() {
        let name = format!("Bind{number}");
        let existing = case["existing"].as_object().unwrap();
        let mut cards = Vec::new();
        if !existing.is_empty() {
            let mut card = json!({"id": "card", "name": "Card", "reference_type": "vehicle", "source": "refmod"});
            card["refmod"] = case["existing"]["refmod"].clone();
            cards.push(card);
        }
        s.project(&name, &json!({"project_name": name, "revision": 1, "video_engine": "minimax_h3", "segments": [], "flux_reference_builder": {"subjects": cards}}));
        let mut payload = case["payload"].clone();
        payload["name"] = json!("Card");
        let (status, body) = s.call(Method::PUT, &format!("/api/v1/projects/{name}/references/subjects/card"), Some(payload)).await;
        match case.get("error") {
            Some(error) => assert_eq!((status, body["error"]["message"].clone()), (400, error.clone()), "{case}: {body}"),
            None => {
                assert_eq!(status, 200, "{case}: {body}");
                let card = &body["data"]["subject"];
                assert_eq!(card["source"], "refmod");
                assert_eq!(card["refmod"], case["binding"]["refmod"], "{case}");
                let wanted = if existing.is_empty() { case["binding"]["reference_type"].clone() } else { json!("vehicle") };
                assert_eq!(card["reference_type"], wanted, "{case}");
                assert_eq!(s.session(&name)["flux_reference_builder"]["subjects"][0]["refmod"], case["binding"]["refmod"]);
            }
        }
    }
    // A reference type that is sent wins over the pack's, and a location keeps no type.
    s.project("Types", &json!({"project_name": "Types", "revision": 1, "video_engine": "minimax_h3", "segments": [], "flux_reference_builder": {}}));
    let (_, body) = s.call(Method::PUT, "/api/v1/projects/Types/references/subjects/a", Some(json!({"reference_type": "creature", "refmod": "packs/location/Stage"}))).await;
    assert_eq!(body["data"]["subject"]["reference_type"], "creature", "{body}");
    let (_, body) = s.call(Method::PUT, "/api/v1/projects/Types/references/locations/b", Some(json!({"refmod": "packs/location/Stage"}))).await;
    assert!(body["data"]["location"].get("reference_type").is_none(), "{body}");
    assert_eq!(body["data"]["location"]["refmod"]["kind"], "pack");
}

#[tokio::test]
async fn the_scene_view_matches_the_pack_and_a_scene_chooses_its_parts() {
    let s = start().await;
    s.agent_files();
    let data = fixture();
    for case in data["views"].as_array().unwrap() {
        let mut session = data["session"].clone();
        session["minimax_h3_settings"]["audio_mode"] = case["audio_mode"].clone();
        s.project("View", &session);
        let scene = case["scene"].as_u64().unwrap() + 1;
        let (status, body) = s.get(&format!("/api/v1/projects/View/scenes/{scene}/minimax-references")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"], case["view"], "scene {scene}, {}", case["audio_mode"]);
    }

    let mut session = data["session"].clone();
    session["project_name"] = json!("Parts");
    session["revision"] = json!(3);
    s.project("Parts", &session);
    let put = |body: Value| s.call(Method::PUT, "/api/v1/projects/Parts/scenes/1/minimax-references", Some(body));
    let (status, body) = put(json!({"pack_parts": {"gabriel": ["voice", "face"]}})).await;
    assert_eq!(status, 200, "{body}");
    // Voices come after the location, and are numbered after the scene audio.
    assert_eq!(body["data"]["labels"], json!(["<Picture 1>", "<Picture 2>", "<Audio 2>", "<Audio 1>"]), "{body}");
    assert!(body["data"].get("revision").is_none() && body["revision"].as_i64().unwrap() > 3, "{body}");
    assert_eq!(s.session("Parts")["segments"][0]["scene_pack_parts"], json!({"gabriel": ["face", "voice"]}));
    let (_, body) = put(json!({"pack_parts": {"gabriel": []}})).await;
    assert_eq!(body["data"]["refpacks"][0]["parts_on"], json!([]), "{body}");
    let (_, body) = put(json!({"pack_parts": {"gabriel": null}})).await;
    assert!(s.session("Parts")["segments"][0].get("scene_pack_parts").is_none(), "{body}");
    assert_eq!(body["data"]["refpacks"][0]["parts_on"], json!(["face", "coat"]));

    for (bad, message) in [
        (json!({"pack_parts": {"nobody": ["face"]}}), "Card 'nobody' is not a RefPack card of this scene. RefPack cards here: gabriel, stage."),
        (json!({"pack_parts": {"gabriel": ["hat"]}}), "RefPack 'packs/character/Gabriel' has no part hat. Its parts: face, coat, voice."),
        (json!({"pack_parts": {"gabriel": "face"}}), "pack_parts.gabriel must be a list of part ids."),
        (json!({"pack_parts": {}}), "pack_parts must be {card_id: [part ids]}, with null to remove a scene choice."),
        (json!({"pack_parts": {"gabriel": ["face"]}, "automatic": true}), "Send `pack_parts` on its own."),
        (json!({"pack_parts": {"gabriel": ["face"]}, "keys": []}), "Send `pack_parts` on its own."),
    ] {
        let (status, body) = put(bad.clone()).await;
        assert_eq!((status, body["error"]["message"].as_str()), (400, Some(message)), "{bad}: {body}");
    }
    let (status, body) = put(json!({"keys": ["subject:gabriel"]})).await;
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("NOT_SUPPORTED_FOR_MODE")), "{body}");
    let stale = s.http.put(format!("{}/api/v1/projects/Parts/scenes/1/minimax-references", s.base)).header("If-Match", "1").json(&json!({"pack_parts": {"gabriel": ["face"]}})).send().await.unwrap();
    assert_eq!(stale.status().as_u16(), 409);

    // The pack's parts only apply to a project that renders from RefMods.
    let mut standard = data["session"].clone();
    standard["minimax_h3_settings"]["pipeline"] = json!("standard");
    s.project("Standard", &standard);
    let (status, body) = s.call(Method::PUT, "/api/v1/projects/Standard/scenes/1/minimax-references", Some(json!({"pack_parts": {"gabriel": ["face"]}}))).await;
    assert_eq!((status, body["error"]["message"].as_str()), (400, Some("RefPack parts apply to projects that render from RefMods (pipeline refmod).")), "{body}");
}
