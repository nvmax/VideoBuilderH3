//! RefPacks for agents: list them with how to prompt each one (`GET /refpacks`) and create them (`POST /refpacks`). Port of
//! `agent_api/refpacks.py`.
//!
//! Creation is the same code the Builder's RefPack Studio calls (`vrgdg::refpack::create_pack`, which queues the pack's
//! `VRGDG_RefPackBuild` node). It runs as a GPU job, because new pictures, video and voice recordings are encoded on the way in.

#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::Json;
use h3_core::pyval::{text_or_empty, Obj};
use h3_core::refpack::{normalize_spec, prompt_guide, role_kinds, PACK_TYPES, ROLES};
use h3_jobs::{Handler, JobCtx, JobError, ProgressUpdate};
use h3_pipeline::refpack_library::{find_pack, list_packs, LibraryPack};
use serde_json::{json, Value};

use crate::app::{blocking, body_object, job_response, AppState, Shared};
use crate::error::{success, ApiError, ApiResult};
use crate::vrgdg::refpack::{create_pack, CreateError};

pub const REFPACK_CREATE: &str = "refpack.create";
const REQUEST_KEYS: [&str; 7] = ["name", "type", "description", "prompt_notes", "quality", "parts", "overwrite"];

pub fn register(state: &Arc<AppState>) {
    let owned = Arc::clone(state);
    let handler: Handler = Arc::new(move |ctx| Box::pin(create_job(Arc::clone(&owned), ctx)));
    state.jobs.register(REFPACK_CREATE, handler);
}

/// A pack as agents see it: its public entry and `prompt_guide`.
fn described(pack: &LibraryPack) -> Value {
    let mut value = pack.public();
    value["prompt_guide"] = json!(prompt_guide(&pack.entry, None));
    value
}

/// `GET /refpacks`: every saved RefPack, optionally one `type`, or one by `name`.
pub async fn list(State(state): Shared, Query(query): Query<HashMap<String, String>>) -> ApiResult {
    let pack_type = query.get("type").cloned().unwrap_or_default();
    let name = query.get("name").cloned().unwrap_or_default();
    if !pack_type.is_empty() && !PACK_TYPES.contains(&pack_type.as_str()) {
        return Err(ApiError::validation(format!("type must be one of: {}.", PACK_TYPES.join(", "))));
    }
    let dirs = h3_pipeline::context::refmod_dirs_of(&state.cfg).await;
    let packs = blocking(move || {
        if name.is_empty() {
            return Ok(list_packs(&dirs, &pack_type).iter().map(described).collect::<Vec<_>>());
        }
        match find_pack(&dirs, &name) {
            Some(pack) => Ok(vec![described(&pack)]),
            None => {
                let available = list_packs(&dirs, "").iter().take(40).map(|p| p.entry.name.clone()).collect::<Vec<_>>().join(", ");
                let available = if available.is_empty() { "none".to_string() } else { available };
                Err(ApiError::validation(format!("RefPack '{name}' is not saved. Available: {available}.")))
            }
        }
    })
    .await??;
    let roles: Obj = ROLES.iter().map(|role| (role.to_string(), json!(role_kinds(role).unwrap_or(&[])))).collect();
    Ok(success(json!({"refpacks": packs, "types": PACK_TYPES, "roles": roles}), None))
}

/// `POST /refpacks`: make a RefPack from saved RefMods, pictures, video and voice, as a GPU job. A request that cannot work is a 400
/// with no job.
pub async fn create(State(state): Shared, body: Option<Json<Value>>) -> ApiResult {
    let body = body_object(body)?;
    let params: Obj = REQUEST_KEYS.iter().filter_map(|key| body.get(*key).filter(|v| !v.is_null()).map(|v| (key.to_string(), v.clone()))).collect();
    normalize_spec(&Value::Object(params.clone())).map_err(ApiError::validation)?;
    let job = state.jobs.submit(REFPACK_CREATE, None, Value::Object(params), true)?;
    Ok(job_response(&job))
}

fn progress(ctx: &JobCtx, percent: f64, message: &str) {
    ctx.progress(ProgressUpdate { percent, stage: "refpack".into(), message: message.into(), stage_count: 1, ..Default::default() });
}

async fn create_job(state: Arc<AppState>, ctx: JobCtx) -> Result<Value, JobError> {
    progress(&ctx, 10.0, "Building the RefPack...");
    let payload = ctx.params.as_object().cloned().unwrap_or_default();
    let mut made = match create_pack(&state, payload).await {
        Ok(made) => made,
        Err(CreateError::Exists { path, message }) => {
            return Err(ApiError::validation(format!("{message} Send overwrite: true to replace it.")).details(json!({"exists": true, "path": path})).into_job_error());
        }
        Err(CreateError::Failed(message)) => return Err(ApiError::validation(message).into_job_error()),
    };
    // The guide is made from the saved file, as the pack does with the entry it just built.
    let name = text_or_empty(made.get("name"));
    let dirs = h3_pipeline::context::refmod_dirs_of(&state.cfg).await;
    let saved = blocking(move || find_pack(&dirs, &name)).await.map_err(|e| e.into_job_error())?;
    if let Some(saved) = saved {
        made["prompt_guide"] = json!(prompt_guide(&saved.entry, None));
    }
    progress(&ctx, 100.0, "The RefPack is saved.");
    Ok(made)
}
