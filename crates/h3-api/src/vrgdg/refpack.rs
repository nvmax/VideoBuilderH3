//! The RefPack routes of the Builder (RefPack Studio and the pickers): list, preview, delete, upload a source file, list BExplains
//! files, and create or export a pack. Ports of the routes in `minimax/refpack_library.py` and `minimax/refpack_nodes.py`.
//!
//! Listing and deleting only read safetensors headers here. Making a pack encodes pictures, video and voice, so it is done inside
//! ComfyUI: the pack's `VRGDG_RefPackBuild` node is queued (and `VRGDG_RefPackExportBExplains` for an export). A ComfyUI whose node
//! pack is older than RefPacks is told to update it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use h3_comfy::queue::extract_texts;
use h3_comfy::{ComfyClient, ComfyError};
use h3_core::pyjson::dumps_inline;
use h3_core::pyval::{text_or_empty, truthy, Obj};
use h3_core::refpack::{normalize_spec, pack_name};
use h3_pipeline::context::{refmod_dirs_of, refpack_folders_of};
use h3_pipeline::refpack_library::{self as library, DeleteError};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::{body_object, failure, into_response, Fail, Out};
use crate::app::AppState;

pub(crate) const BUILD_NODE: &str = "VRGDG_RefPackBuild";
pub(crate) const EXPORT_NODE: &str = "VRGDG_RefPackExportBExplains";
const UPLOAD_EXTENSIONS: [&str; 18] = [".png", ".jpg", ".jpeg", ".webp", ".bmp", ".mp4", ".mov", ".webm", ".mkv", ".avi", ".gif", ".wav", ".mp3", ".flac", ".ogg", ".m4a", ".aac", ".opus"];
const MAX_UPLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// Only one pack is built at a time, like the pack's lock.
static BUILDING: AtomicBool = AtomicBool::new(false);
static UPLOADS: AtomicU64 = AtomicU64::new(0);

struct Building;

impl Building {
    fn start() -> Option<Self> {
        BUILDING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| Self)
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        BUILDING.store(false, Ordering::SeqCst);
    }
}

/// The message for a ComfyUI whose node pack has no RefPack nodes.
pub(crate) fn missing_node(node: &str) -> String {
    format!("RefPacks need the VRGDG node {node}. Update the node pack (comfyui-vrgamedevgirl) in ComfyUI and restart ComfyUI.")
}

/// Refuses with [`missing_node`] when ComfyUI does not have `node`.
async fn require_node(client: &ComfyClient, node: &str) -> Result<(), String> {
    let info = client.object_info_for(node).await.map_err(|e| e.to_string())?;
    if info.get(node).is_none() {
        return Err(missing_node(node));
    }
    Ok(())
}

/// A node's own error message, without ComfyUI's lines around it.
fn node_message(error: ComfyError, node: &str) -> String {
    if let ComfyError::Execution(text) = &error {
        if let Some((_, message)) = text.split_once(&format!("({node}): ")) {
            return message.trim().to_string();
        }
    }
    error.to_string()
}

/// Queue one pack node, wait for it and return the texts it shows.
async fn run_node(client: &ComfyClient, node: &str, inputs: Value) -> Result<Vec<String>, String> {
    let graph = json!({"1": {"class_type": node, "inputs": inputs}});
    let queued = client.queue_prompt(&graph).await.map_err(|e| e.to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let history = client.wait_for_prompt(&queued.prompt_id, Duration::from_secs(3600), Duration::from_secs(1), &cancel, |_| {}).await.map_err(|e| node_message(e, node))?;
    Ok(extract_texts(&history, &queued.prompt_id))
}

/// Why creating a pack failed: the file is already there, or something else.
pub(crate) enum CreateError {
    Exists { path: String, message: String },
    Failed(String),
}

impl From<String> for CreateError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

fn exists(path: String) -> CreateError {
    CreateError::Exists { message: format!("A RefPack already exists at {path}."), path }
}

/// `build_pack`: have ComfyUI make the pack. Returns its public library entry.
pub(crate) async fn create_pack(state: &AppState, payload: Obj) -> Result<Value, CreateError> {
    let request = Value::Object(payload);
    let spec = normalize_spec(&request)?;
    let (pack_type, stem) = (text_or_empty(spec.get("type")), text_or_empty(spec.get("name")));
    let (dirs, models) = refpack_folders_of(&state.cfg).await;
    let Some(root) = library::writable_root(&dirs, models.as_deref()) else { return Err("ComfyUI did not say where it keeps RefMods. Is ComfyUI running?".to_string().into()) };
    let target = library::pack_path(&root, &pack_type, &stem);
    if target.is_file() && !spec.get("overwrite").is_some_and(truthy) {
        return Err(exists(target.display().to_string()));
    }
    let client = ComfyClient::new(state.cfg.comfy_base());
    require_node(&client, BUILD_NODE).await?;
    let Some(_guard) = Building::start() else { return Err("A RefPack is already being created. Wait for it to finish.".to_string().into()) };
    eprintln!("[VRGDG-RS RefPack] Creating {pack_type} RefPack '{stem}'.");
    let texts = run_node(&client, BUILD_NODE, json!({"spec": dumps_inline(&request)})).await.map_err(|message| {
        // Another build may have saved it after the check above.
        match message.strip_prefix("A RefPack already exists at ") {
            Some(path) => exists(path.trim_end_matches('.').to_string()),
            None => CreateError::Failed(message),
        }
    })?;
    if let Some(entry) = texts.iter().filter_map(|t| serde_json::from_str::<Value>(t).ok()).find(Value::is_object) {
        return Ok(entry);
    }
    let name = pack_name(&pack_type, &stem);
    let dirs = refmod_dirs_of(&state.cfg).await;
    library::find_pack(&dirs, &name).map(|pack| pack.public()).ok_or_else(|| format!("The RefPack was written to {} but could not be read back.", target.display()).into())
}

/// `export_bundle`: have ComfyUI save a pack as a BExplains bundle. Returns `{file, parts}`.
async fn export_pack(state: &AppState, name: String, filename: String, overwrite: bool) -> Result<Value, String> {
    let dirs = refmod_dirs_of(&state.cfg).await;
    let lookup = name.clone();
    let pack = tokio::task::spawn_blocking(move || library::find_pack(&dirs, lookup.trim())).await.map_err(|e| e.to_string())?;
    let Some(pack) = pack else { return Err(format!("No RefPack named '{}'.", name.trim())) };
    let client = ComfyClient::new(state.cfg.comfy_base());
    require_node(&client, EXPORT_NODE).await?;
    // `run` is not an input of the node. It only makes ComfyUI run it again instead of answering from its cache.
    let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let texts = run_node(&client, EXPORT_NODE, json!({"pack": pack.entry.name, "filename": filename.trim(), "overwrite": overwrite, "run": run})).await?;
    let file = texts.into_iter().next().ok_or("ComfyUI did not say where it saved the BExplains bundle.")?;
    Ok(json!({"file": file, "parts": pack.entry.parts.len()}))
}

async fn list(State(state): State<Arc<AppState>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let dirs = refmod_dirs_of(&state.cfg).await;
    let pack_type = query.get("type").cloned().unwrap_or_default();
    let packs = tokio::task::spawn_blocking(move || library::list_packs(&dirs, &pack_type)).await;
    into_response(packs.map(|packs| Out::Fields(json!({"refpacks": packs.iter().map(library::LibraryPack::public).collect::<Vec<_>>()}))).map_err(|e| Fail::from(e.to_string())))
}

async fn delete(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let payload = match body_object(&body) {
        Ok(payload) => payload,
        Err(fail) => return into_response(Err(fail)),
    };
    let dirs = refmod_dirs_of(&state.cfg).await;
    let name = text_or_empty(payload.get("name"));
    let result = tokio::task::spawn_blocking(move || library::delete_pack(&dirs, &name)).await.unwrap_or_else(|e| Err(DeleteError::Failed(e.to_string())));
    into_response(result.map(Out::Fields).map_err(|e| match e {
        DeleteError::Refused(message) => Fail::new(StatusCode::BAD_REQUEST, message),
        DeleteError::Failed(message) => Fail::new(StatusCode::INTERNAL_SERVER_ERROR, message),
    }))
}

/// The preview picture of a pack file, with `no-cache` and `Last-Modified`, or `None` when there is no such file.
pub(super) async fn serve_preview(path: &std::path::Path, headers: &HeaderMap) -> Option<Response> {
    if !path.is_file() {
        return None;
    }
    let mut request = axum::http::Request::builder().method("GET").uri("/").body(Body::empty()).unwrap_or_default();
    if let Some(value) = headers.get(header::IF_MODIFIED_SINCE) {
        request.headers_mut().insert(header::IF_MODIFIED_SINCE, value.clone());
    }
    match ServeFile::new(path).oneshot(request).await {
        Ok(response) => {
            let mut response = response.into_response();
            if response.status() == StatusCode::NOT_FOUND {
                return None;
            }
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            Some(response)
        }
        Err(e) => Some(failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

async fn preview(State(state): State<Arc<AppState>>, Query(query): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    let dirs = refmod_dirs_of(&state.cfg).await;
    let name = query.get("name").cloned().unwrap_or_default();
    let path = tokio::task::spawn_blocking(move || library::preview_path(&dirs, &name)).await.ok().flatten();
    let reply = match path {
        Some(path) => serve_preview(&path, &headers).await,
        None => None,
    };
    reply.unwrap_or_else(|| failure(StatusCode::NOT_FOUND, "No preview for this RefPack."))
}

/// A new file in ComfyUI's temp folder for an uploaded picture, clip or recording. This computer's temp folder when ComfyUI does
/// not say where its own is.
async fn upload_path(state: &AppState, filename: &str) -> Result<PathBuf, String> {
    let extension = std::path::Path::new(filename).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    if !UPLOAD_EXTENSIONS.contains(&extension.as_str()) {
        let shown = if extension.is_empty() { filename } else { extension.as_str() };
        return Err(format!("'{shown}' is not a supported picture, video or audio file."));
    }
    let temp = h3_pipeline::context::comfy_dirs(&state.cfg).await.ok().map(|dirs| dirs.temp).filter(|temp| !temp.is_empty());
    let directory = temp.map_or_else(std::env::temp_dir, PathBuf::from).join("vrgdg_refpack_uploads");
    tokio::fs::create_dir_all(&directory).await.map_err(|e| e.to_string())?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let number = UPLOADS.fetch_add(1, Ordering::SeqCst);
    Ok(directory.join(format!("{:016x}{:08x}{:08x}{extension}", nanos as u64, std::process::id(), number as u32)))
}

/// Writes the `file` field of the form to disk as it arrives. `saved` is set as soon as there is a file to remove on failure.
async fn receive(state: &AppState, form: &mut Multipart, saved: &mut Option<PathBuf>) -> Result<PathBuf, String> {
    while let Some(mut field) = form.next_field().await.map_err(|e| e.to_string())? {
        if field.name() != Some("file") {
            continue;
        }
        let path = upload_path(state, field.file_name().unwrap_or("")).await?;
        let mut file = tokio::fs::File::create(&path).await.map_err(|e| e.to_string())?;
        *saved = Some(path.clone());
        let mut size: u64 = 0;
        while let Some(chunk) = field.chunk().await.map_err(|e| e.to_string())? {
            size += chunk.len() as u64;
            if size > MAX_UPLOAD_BYTES {
                return Err("The file is larger than 256 MB.".into());
            }
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.flush().await.map_err(|e| e.to_string())?;
        return Ok(path);
    }
    Err("Send the file as the 'file' field.".into())
}

/// `POST /vrgdg/refpack/upload`: one file for RefPack Studio.
async fn upload(State(state): State<Arc<AppState>>, mut form: Multipart) -> Response {
    let mut saved = None;
    let result = receive(&state, &mut form, &mut saved).await;
    if result.is_err() {
        if let Some(path) = saved {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
    into_response(result.map(|path| Out::Fields(json!({"path": path.display().to_string()}))).map_err(Fail::from))
}

async fn bexplains(State(state): State<Arc<AppState>>) -> Response {
    let (_, models) = refpack_folders_of(&state.cfg).await;
    let Some(models) = models else { return into_response(Err(Fail::from("ComfyUI did not say where it keeps its models. Is ComfyUI running?"))) };
    let files = tokio::task::spawn_blocking(move || library::list_bexplains(&models.join("refpacks"))).await;
    into_response(files.map(|files| Out::Fields(json!({"files": files}))).map_err(|e| Fail::from(e.to_string())))
}

async fn export_bexplains(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let payload = match body_object(&body) {
        Ok(payload) => payload,
        Err(fail) => return into_response(Err(fail)),
    };
    let result = export_pack(&state, text_or_empty(payload.get("name")), text_or_empty(payload.get("filename")), payload.get("overwrite").is_some_and(truthy)).await;
    if let Err(message) = &result {
        eprintln!("[VRGDG-RS RefPack] Could not export the pack: {message}");
    }
    into_response(result.map(Out::Fields).map_err(Fail::from))
}

async fn create(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let payload = match body_object(&body) {
        Ok(payload) => payload,
        Err(fail) => return into_response(Err(fail)),
    };
    match create_pack(&state, payload).await {
        Ok(entry) => into_response(Ok(Out::Fields(json!({"refpack": entry})))),
        Err(CreateError::Exists { path, message }) => (StatusCode::CONFLICT, axum::Json(json!({"ok": false, "exists": true, "path": path, "error": message}))).into_response(),
        Err(CreateError::Failed(message)) => {
            eprintln!("[VRGDG-RS RefPack] Could not create the pack: {message}");
            failure(StatusCode::BAD_REQUEST, message)
        }
    }
}

pub fn routes(router: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    router
        .route("/vrgdg/refpack/library", get(list))
        .route("/vrgdg/refpack/delete", post(delete))
        .route("/vrgdg/refpack/preview", get(preview))
        // The route counts the bytes itself while it writes them, so axum's own limit is off.
        .route("/vrgdg/refpack/upload", post(upload).layer(DefaultBodyLimit::disable()))
        .route("/vrgdg/refpack/bexplains", get(bexplains))
        .route("/vrgdg/refpack/export_bexplains", post(export_bexplains))
        .route("/vrgdg/refpack/create", post(create))
}
