//! RefPacks against the pack (`tools/make_refpack_fixtures.py`): the library listing of the same files, the BExplains file list, what
//! a render prepares for a scene with pack cards and the prompts the writer makes for a RefMod project.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use h3_core::timing::TimingPlan;
use h3_graph::env::{GraphEnv, LatentFacts};
use h3_llm::LlmConfig;
use h3_pipeline::minimax_prompts::{generate_scene_prompt, PromptError, PromptParams};
use h3_pipeline::refpack_library::{delete_pack, find_pack, list_bexplains, list_packs, preview_path, writable_root, DeleteError, LibraryPack};
use h3_pipeline::{prepare_scene_render, RenderParams};
use h3_project::session::LoadedSession;
use serde_json::{json, Value};

fn read(relative: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/refpack").join(relative);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A file with a safetensors header of the given text, and nothing after it, as the generator writes them.
fn write_header(root: &Path, name: &str, header: &str) {
    let path = root.join(format!("{name}.safetensors"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header.as_bytes());
    std::fs::write(path, bytes).unwrap();
}

fn library_folders(data: &Value, root: &Path) -> Vec<PathBuf> {
    for (folder, files) in data["files"].as_object().unwrap() {
        for (name, header) in files.as_object().unwrap() {
            write_header(&root.join(folder), name, header.as_str().unwrap());
        }
    }
    for name in data["previews"].as_array().unwrap() {
        std::fs::write(root.join("one").join(format!("{}.preview.png", name.as_str().unwrap())), b"png").unwrap();
    }
    vec![root.join("one"), root.join("two"), root.join("missing")]
}

fn public(packs: Vec<LibraryPack>) -> Value {
    Value::Array(packs.iter().map(LibraryPack::public).collect())
}

#[test]
fn the_pack_library_matches_the_pack() {
    let data = read("library.json");
    let dir = tempfile::tempdir().unwrap();
    let dirs = library_folders(&data, dir.path());
    let answers = &data["answers"];
    assert_eq!(public(list_packs(&dirs, "")), answers["list"]);
    for (pack_type, expected) in answers["types"].as_object().unwrap() {
        assert_eq!(&public(list_packs(&dirs, pack_type)), expected, "type {pack_type}");
    }
    for name in data["finds"].as_array().unwrap() {
        let name = name.as_str().unwrap();
        let got = find_pack(&dirs, name).map_or(Value::Null, |p| p.public());
        assert_eq!(got, answers["find"][name], "find {name:?}");
    }
    let bex = dir.path().join("refpacks");
    for (name, header) in data["bexplains_files"].as_object().unwrap() {
        write_header(&bex, name, header.as_str().unwrap());
    }
    std::fs::write(bex.join("notes.txt"), b"x").unwrap();
    assert_eq!(Value::Array(list_bexplains(&bex)), answers["bexplains"]);
    assert!(list_bexplains(&dir.path().join("nothing")).is_empty());
}

#[test]
fn only_packs_in_a_packs_folder_are_deleted_and_new_ones_go_to_your_library() {
    let data = read("library.json");
    let dir = tempfile::tempdir().unwrap();
    let dirs = library_folders(&data, dir.path());
    assert_eq!(delete_pack(&dirs, "mine/plain"), Err(DeleteError::Refused("'mine/plain' is not in the packs folder, so it is not deleted here.".into())));
    assert_eq!(delete_pack(&dirs, "packs/nobody"), Err(DeleteError::Refused("No RefPack named 'packs/nobody'.".into())));
    let preview = preview_path(&dirs, "packs/character/Gabriel").unwrap();
    assert!(preview.is_file());
    assert_eq!(delete_pack(&dirs, "packs/character/Gabriel"), Ok(json!({"name": "packs/character/Gabriel"})));
    assert!(!preview.exists() && find_pack(&dirs, "packs/character/Gabriel").is_none());

    // The MiniMaxH3Mod pack's own folder is not the user's library.
    let theirs = dir.path().join("ComfyUI-MiniMaxH3Mod").join("mods");
    let header = data["files"]["two"]["packs/voice/Deep"].as_str().unwrap();
    write_header(&theirs, "packs/voice/Theirs", header);
    let only = vec![theirs.clone()];
    assert_eq!(delete_pack(&only, "packs/voice/Theirs"), Err(DeleteError::Refused("'packs/voice/Theirs' belongs to the MiniMaxH3Mod pack and cannot be deleted here.".into())));
    let models = dir.path().join("models");
    assert_eq!(writable_root(&only, Some(&models)), Some(models.join("refmods")));
    assert_eq!(writable_root(&[theirs, dirs[0].clone()], Some(&models)), Some(dirs[0].clone()));
    assert_eq!(writable_root(&only, None), None);
}

/// prepare_scene_render only asks the environment about latents, and only for a continued scene.
struct Env;
impl GraphEnv for Env {
    fn is_file(&self, _: &str) -> bool { false }
    fn is_dir(&self, _: &str) -> bool { true }
    fn ensure_dir(&self, _: &str) {}
    fn node_info(&self, _: &str) -> Option<Value> { None }
    fn model_choices(&self, _: &str) -> Vec<String> { vec![] }
    fn output_dir(&self) -> String { String::new() }
    fn probe_duration(&self, _: &str) -> Result<f64, String> { Ok(10.0) }
    fn trim_audio(&self, _: &str, _: &str, _: u32, _: &TimingPlan) -> Result<Value, String> { Err("not used".into()) }
    fn latent_exists(&self, _: &str, _: u32) -> bool { false }
    fn latent_path(&self, _: &str, _: u32) -> String { String::new() }
    fn latent_facts(&self, _: &str, _: u32) -> LatentFacts { unimplemented!("not used") }
    fn pass1_latent_matches(&self, _: &str, _: u32) -> bool { false }
    fn random_seed(&self) -> u64 { 1 }
}

/// A render sends the pack's references in order, with their parts and labels, and the labels in the prompt; the pack's voice is
/// numbered after the scene audio, except with built-in audio.
#[test]
fn a_render_sends_the_pack_references_and_labels_the_prompt() {
    let data = read("scene.json");
    let mut checked = 0;
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut session = case["session"].clone();
        if case["payload"].as_array().unwrap().is_empty() {
            continue;
        }
        let attached = &case["attached"][1];
        session["segments"][0]["minimax_h3_prompt"] = attached["prompt"].clone();
        let loaded = LoadedSession {
            project_folder: std::env::temp_dir(),
            session_path: std::env::temp_dir().join("vrgdg_builder_session.json"),
            revision: 1,
            session: session.as_object().unwrap().clone(),
        };
        let prepared = prepare_scene_render(&Env, &loaded, "1", &RenderParams::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(prepared.payload["pipeline"], "refmod", "{name}");
        assert_eq!(prepared.payload["refmod_references"], case["payload"], "{name}");
        // The sent prompt is stripped first, as the render does.
        let want = attached["written"].as_str().unwrap();
        assert_eq!(prepared.payload["prompt"].as_str().unwrap(), want.trim(), "{name}");
        checked += 1;
    }
    assert!(checked >= 10, "{checked}");

    // With built-in audio there is no scene audio, so the voice is <Audio 1>.
    let case = data["cases"].as_array().unwrap().iter().find(|c| c["name"] == "scene choice with voice and motion").unwrap();
    let mut session = case["session"].clone();
    session["minimax_h3_settings"]["audio_mode"] = json!("built_in_audio");
    session["segments"][0]["minimax_h3_prompt"] = json!("[Shot 1] He speaks.");
    let loaded = LoadedSession { project_folder: std::env::temp_dir(), session_path: std::env::temp_dir().join("vrgdg_builder_session.json"), revision: 1, session: session.as_object().unwrap().clone() };
    let prepared = prepare_scene_render(&Env, &loaded, "1", &RenderParams::default()).unwrap();
    let references = prepared.payload["refmod_references"].as_array().unwrap();
    let voice = references.iter().find(|r| r["category"] == "voice").unwrap();
    assert_eq!(voice["labels"], json!(["<Audio 1>"]));
    assert!(prepared.payload["prompt"].as_str().unwrap().contains("has the voice heard in <Audio 1>."), "{}", prepared.payload["prompt"]);
}

type Shared = Arc<Mutex<String>>;

async fn stand_in_llm() -> (LlmConfig, Shared, Arc<Mutex<Vec<Value>>>) {
    let reply: Shared = Arc::new(Mutex::new(String::new()));
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State((reply, seen)): State<(Shared, Arc<Mutex<Vec<Value>>>)>, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push(body);
                Json(json!({"choices": [{"message": {"content": reply.lock().unwrap().clone()}}]}))
            }),
        )
        .with_state((Arc::clone(&reply), Arc::clone(&seen)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cfg = LlmConfig { runner: "own_server".into(), own_server_url: format!("http://{addr}/v1"), own_server_model: "test-model".into(), ..LlmConfig::default() };
    (cfg, reply, seen)
}

#[tokio::test]
async fn prompts_for_a_refmod_project_match_the_pack() {
    let data = read("writer.json");
    let (cfg, reply, seen) = stand_in_llm().await;
    let (mut written_cases, mut refused) = (0, 0);
    for case in data["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        *reply.lock().unwrap() = case["reply"].as_str().unwrap().to_string();
        let session = case["session"].as_object().unwrap();
        let result = generate_scene_prompt(&cfg, session, case["index"].as_u64().unwrap() as usize, &PromptParams::default()).await;
        match (result, case.get("error")) {
            (Err(PromptError::Invalid(message)), Some(want)) => {
                assert_eq!(&json!(message), want, "{name}");
                refused += 1;
            }
            (Ok(written), None) => {
                assert_eq!(written.prompt, case["prompt"].as_str().unwrap(), "{name}: prompt");
                assert_eq!(json!(written.characters), case["characters"], "{name}");
                assert_eq!(json!(written.shots), case["shots"], "{name}");
                assert_eq!(written.attempts, 1, "{name}");
                let sent = seen.lock().unwrap().last().cloned().unwrap();
                let request = sent["messages"][0]["content"].as_str().unwrap().to_string();
                let task = case["task"].as_str().unwrap();
                assert!(request.contains(&format!("Scene concept:\n{task}\n\nUser motion/camera notes:")), "{name}: task\n want {task}\n in {request}");
                written_cases += 1;
            }
            (other, want) => panic!("{name}: {other:?} vs {want:?}"),
        }
    }
    assert!(written_cases >= 16 && refused >= 4, "{written_cases} written, {refused} refused");
    // The writer was told how clothing, things, pack parts and styles are used, with the pack authors' notes, and was given
    // subject labels only. The cases above compare the whole task with the pack's.
    let tasks: Vec<&str> = data["cases"].as_array().unwrap().iter().filter(|c| c["name"] == "things_styles_and_notes_scene1").filter_map(|c| c["task"].as_str()).collect();
    for wanted in ["WARDROBE, OBJECTS AND PROPS", "REFPACK REFERENCES", "is a look only", "Notes from the author of the Gabriel pack (follow them): Keep the beanie on.", "Available reference labels: <Subject 1>"] {
        assert!(tasks.iter().any(|task| task.contains(wanted)), "{wanted}");
    }
    assert!(tasks.iter().all(|task| !task.contains("Renderer picture assignments")), "{tasks:?}");
}
