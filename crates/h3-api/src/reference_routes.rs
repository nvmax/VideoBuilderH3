//! `GET/PUT /projects/{pid}/scenes/{sid}/minimax-references`: which references a scene's render sends. Port of
//! `get_scene_minimax_references` and `set_scene_minimax_references` in `agent_api/mutations.py`.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use h3_core::pyval::{text_or_empty, truthy, Obj};
use h3_core::refmod::{assign_labels, motion_length_warnings, pack_parts_for_card, refmod_items_for_scene, scene_pack_cards, token_report};
use h3_core::refpack::prompt_guide;
use h3_core::scene::MAX_SCENE_REFERENCES;
use h3_core::settings::settings_for_scene;
use h3_pipeline::refmod_library::find_refmod;
use h3_pipeline::refpack_library::{find_pack, LibraryPack};
use h3_project::scene_ops::OpError;
use h3_project::{session_ops, Stamp};
use serde_json::{json, Value};

use crate::app::{blocking, body_object, if_match, load, Shared};
use crate::error::{respond, success, ApiError, ApiResult};
use crate::reference_cards::part_ids;
use crate::views;

const HOW_TO_CHOOSE_PARTS: &str = "PUT this path with {\"pack_parts\": {card_id: [part ids]}}; null removes a scene choice.";

/// `refmod` when the project renders with RefMods, else `standard`.
fn scene_pipeline(session: &Value, segment: &Value) -> &'static str {
    let engine = h3_core::pyval::text_or_empty(session.get("video_engine").filter(|v| h3_core::pyval::truthy(v))).trim().to_lowercase();
    if !engine.is_empty() && !matches!(engine.as_str(), "minimax_h3" | "minimax") {
        return "standard";
    }
    if settings_for_scene(session, Some(segment)).get("pipeline").and_then(Value::as_str) == Some("refmod") {
        "refmod"
    } else {
        "standard"
    }
}

fn text(item: &Obj, key: &str) -> String {
    h3_core::pyval::text_or_empty(item.get(key))
}

fn refmod_view(session: &Value, segment: &Value, index: usize, dirs: &[PathBuf]) -> Value {
    let settings = settings_for_scene(session, Some(segment));
    let with_audio = settings.get("audio_mode").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("input_audio") != "built_in_audio";
    let segment_obj = segment.as_object().cloned().unwrap_or_default();
    let (mut items, mut sources, mut warnings): (Vec<Obj>, Vec<Value>, Vec<String>) = (Vec::new(), Vec::new(), Vec::new());
    let mut packs: HashMap<String, Option<LibraryPack>> = HashMap::new();
    for mut item in refmod_items_for_scene(session, &segment_obj, index) {
        if item.get("strength").and_then(h3_core::pyval::to_float).unwrap_or(0.0) <= 0.0 {
            continue;
        }
        let mod_name = text(&item, "mod_name");
        let is_pack = item.get("pack").is_some_and(truthy);
        let entry = if is_pack { None } else { find_refmod(dirs, &mod_name) };
        let mut source = json!({"type": "refmod", "refmod": mod_name, "found": entry.is_some(), "kind": item.get("kind").cloned().unwrap_or(Value::Null), "frames": null, "canvas": null});
        if is_pack {
            let found = packs.entry(mod_name.clone()).or_insert_with(|| find_pack(dirs, &mod_name)).is_some();
            source["type"] = json!("refpack");
            source["found"] = json!(found);
            source["parts"] = item.get("parts").cloned().unwrap_or(Value::Null);
            source["frames"] = item.get("count").cloned().unwrap_or(Value::Null);
            if !found {
                warnings.push(format!("RefPack '{mod_name}' ({}) is not saved; the render will stop on it.", text(&item, "name")));
            }
        } else if let Some(entry) = entry {
            item.insert("kind".into(), json!(entry.kind));
            item.insert("tokens".into(), json!(entry.tokens));
            source["kind"] = json!(entry.kind);
            source["frames"] = json!(entry.frames);
            source["canvas"] = json!(entry.canvas);
        } else {
            warnings.push(format!("RefMod '{mod_name}' ({}) is not in models/refmods; the render will stop on it.", text(&item, "name")));
        }
        items.push(item);
        sources.push(source);
    }
    let labelled = assign_labels(&items, with_audio);
    let audio_source = json!({"type": "scene_audio", "refmod": "", "found": true, "kind": "audio", "frames": null, "canvas": null});
    let out: Vec<Value> = labelled
        .iter()
        .enumerate()
        .map(|(position, entry)| {
            let mut shown = json!({
                "label": entry["label"], "key": entry["key"], "card_id": entry["card_id"], "name": entry["name"],
                "category": entry["category"], "reference_type": entry["reference_type"], "kind": entry["kind"],
                "strength": entry["strength"], "tokens": entry.get("tokens").and_then(h3_core::pyval::to_int).unwrap_or(0),
                "wears": entry.get("wears").cloned().unwrap_or_else(|| json!("")),
                "source": sources.get(position).cloned().unwrap_or_else(|| audio_source.clone()),
            });
            if entry.get("pack").is_some_and(truthy) {
                shown["labels"] = entry.get("labels").cloned().unwrap_or_else(|| json!([]));
                shown["parts"] = entry.get("parts").cloned().unwrap_or_else(|| json!([]));
            }
            shown
        })
        .collect();
    let pack_views = scene_pack_views(session, &segment_obj, index, &labelled, &mut packs, dirs);
    if items.is_empty() {
        warnings.push("No RefMod is mapped to this scene; the render needs at least one.".into());
    }
    if items.len() > MAX_SCENE_REFERENCES {
        warnings.push(format!(
            "This scene maps {} RefMods and a scene can use at most {MAX_SCENE_REFERENCES}; the render will stop. Remove some from the scene mapping.",
            items.len()
        ));
    }
    let seconds = |key: &str| segment.get(key).and_then(h3_core::pyval::to_float).unwrap_or(0.0);
    warnings.extend(motion_length_warnings(&labelled, seconds("end") - seconds("start")));
    let report = token_report(&labelled);
    if report["over_limit"].as_bool() == Some(true) {
        warnings.push(format!(
            "These RefMods use {} tokens, above {}; the scene may not render or may crash. The render is not stopped.",
            report["total"], report["limit"]
        ));
    }
    let mut view = json!({
        "pipeline": "refmod",
        "scene_id": h3_core::pyval::text_or_empty(segment.get("id")),
        "scene_number": index + 1,
        "video_mode": settings.get("video_mode").and_then(Value::as_str).unwrap_or(""),
        "audio_mode": if with_audio { "input_audio" } else { "built_in_audio" },
        "labels": out.iter().map(|o| o["label"].clone()).collect::<Vec<_>>(),
        "items": out,
        "tokens": report,
        "warnings": warnings,
        "editable": false,
    });
    if !pack_views.is_empty() {
        view["refpacks"] = Value::Array(pack_views);
        view["scene_pack_parts"] = segment.get("scene_pack_parts").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!({}));
        view["how_to_choose_parts"] = json!(HOW_TO_CHOOSE_PARTS);
    }
    view
}

/// For each pack card of the scene: its parts, which are on here, and how to prompt it with this scene's labels.
fn scene_pack_views(session: &Value, segment: &Obj, index: usize, labelled: &[Obj], packs: &mut HashMap<String, Option<LibraryPack>>, dirs: &[PathBuf]) -> Vec<Value> {
    let mut views = Vec::new();
    for card in scene_pack_cards(session, segment, index) {
        let name = text_or_empty(card["refmod"].get("name"));
        let pack = packs.entry(name.clone()).or_insert_with(|| find_pack(dirs, &name)).clone();
        let card_id = text_or_empty(card.get("id"));
        let on: Vec<Value> = pack_parts_for_card(&card, segment.get("scene_pack_parts")).iter().filter_map(|part| part.get("id").cloned()).collect();
        let mut view = json!({"card_id": card_id, "card_name": text_or_empty(card.get("name")), "refpack": name, "found": pack.is_some(), "parts_on": on});
        if let Some(pack) = pack {
            let part_prefix = format!("{card_id}#");
            let mut labels: Vec<(String, Vec<String>)> = Vec::new();
            for item in labelled {
                let of_card = text(item, "card_id");
                if item.get("mod_name").and_then(Value::as_str) != Some(name.as_str()) || !(of_card == card_id || of_card.starts_with(&part_prefix)) {
                    continue;
                }
                // Parts that share an item (several face parts) share its labels.
                let shared: Vec<String> = item.get("labels").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
                for part in item.get("parts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    labels.push((part.to_string(), shared.clone()));
                }
            }
            view["parts"] = pack
                .entry
                .parts
                .iter()
                .map(|p| {
                    let mut part = p.to_value();
                    if let Some(map) = part.as_object_mut() {
                        map.remove("members");
                        map.remove("description");
                    }
                    part
                })
                .collect();
            view["prompt_guide"] = json!(prompt_guide(&pack.entry, Some(&labels)));
        }
        views.push(view);
    }
    views
}

pub async fn get(State(state): Shared, Path((pid, sid)): Path<(String, String)>) -> ApiResult {
    let loaded = load(&state, &pid).await?;
    let index = views::find_scene(&loaded, &sid)?;
    let session = Value::Object(loaded.session.clone());
    let segments: Vec<Value> = views::segments(&loaded.session).into_iter().map(Value::Object).collect();
    let segment = segments[index].clone();
    if scene_pipeline(&session, &segment) == "refmod" {
        let dirs = h3_pipeline::context::refmod_dirs_of(&state.cfg).await;
        let view = blocking(move || refmod_view(&session, &segment, index, &dirs)).await?;
        return Ok(success(view, None));
    }
    let mut choices = session_ops::scene_reference_choices(&session, &segments, index);
    choices["pipeline"] = json!("standard");
    Ok(success(choices, None))
}

fn op_error(error: OpError, pid: &str) -> ApiError {
    match error {
        OpError::SceneNotFound(id) => ApiError::scene_not_found(&id, pid),
        OpError::Validation(m) => ApiError::validation(m),
        OpError::Conflict { current, incoming } => ApiError::revision_conflict(current, incoming),
        OpError::Io(e) => ApiError::internal(e.to_string()),
    }
}

/// `_set_scene_pack_parts`: choose what each RefPack card of a RefMod scene sends. A `null` hands the card's parts back to the card.
async fn set_pack_parts(state: &crate::app::AppState, pid: &str, sid: &str, pack_parts: Value, expected: Option<i64>) -> ApiResult {
    let Some(wanted) = pack_parts.as_object().filter(|o| !o.is_empty()).cloned() else {
        return Err(ApiError::validation("pack_parts must be {card_id: [part ids]}, with null to remove a scene choice."));
    };
    let folder = views::resolve_project(&state.roots(), pid)?;
    let dirs = h3_pipeline::context::refmod_dirs_of(&state.cfg).await;
    let _guard = state.edit_lock.lock().await;
    let loaded = load(state, pid).await?;
    if let Some(incoming) = expected.filter(|incoming| *incoming != loaded.revision) {
        return Err(ApiError::revision_conflict(loaded.revision, incoming));
    }
    let index = views::find_scene(&loaded, sid)?;
    let session = Value::Object(loaded.session.clone());
    let segment = views::segments(&loaded.session)[index].clone();
    if scene_pipeline(&session, &Value::Object(segment.clone())) != "refmod" {
        return Err(ApiError::validation("RefPack parts apply to projects that render from RefMods (pipeline refmod)."));
    }
    let scene_id = text_or_empty(segment.get("id"));
    let lookup = dirs.clone();
    let choices: Obj = blocking(move || -> Result<Obj, ApiError> {
        // The scene's pack cards by id, in the order the scene maps them.
        let mut cards: Vec<(String, Value)> = Vec::new();
        for card in scene_pack_cards(&session, &segment, index) {
            let id = h3_core::pyval::py_str(card.get("id"));
            match cards.iter_mut().find(|(saved, _)| *saved == id) {
                Some(slot) => slot.1 = card,
                None => cards.push((id, card)),
            }
        }
        let mut choices = segment.get("scene_pack_parts").and_then(Value::as_object).cloned().unwrap_or_default();
        for (card_id, parts) in &wanted {
            if parts.is_null() {
                choices.shift_remove(card_id);
                continue;
            }
            let Some((_, card)) = cards.iter().find(|(id, _)| id == card_id) else {
                let here = cards.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", ");
                let here = if here.is_empty() { "none".to_string() } else { here };
                return Err(ApiError::validation(format!("Card '{card_id}' is not a RefPack card of this scene. RefPack cards here: {here}.")));
            };
            let Some(pack) = find_pack(&lookup, &text_or_empty(card["refmod"].get("name"))) else {
                return Err(ApiError::validation(format!("The RefPack of card '{card_id}' is not saved.")));
            };
            choices.insert(card_id.clone(), json!(part_ids(&pack.entry, parts, &format!("pack_parts.{card_id}"))?));
        }
        Ok(choices)
    })
    .await??;
    let saved = {
        let (folder, scene_id) = (folder.clone(), scene_id.clone());
        blocking(move || session_ops::set_scene_pack_parts(&folder, &scene_id, &choices, expected, &Stamp::now())).await?.map_err(|e| op_error(e, pid))?
    };
    let loaded = load(state, pid).await?;
    let index = views::find_scene(&loaded, &scene_id)?;
    let session = Value::Object(loaded.session.clone());
    let segment = Value::Object(views::segments(&loaded.session)[index].clone());
    let view = blocking(move || refmod_view(&session, &segment, index, &dirs)).await?;
    Ok(respond(StatusCode::OK, view, saved.get("revision").and_then(Value::as_i64)))
}

pub async fn put(State(state): Shared, Path((pid, sid)): Path<(String, String)>, headers: HeaderMap, body: Option<Json<Value>>) -> ApiResult {
    let body = body_object(body)?;
    let automatic = body.get("automatic").is_some_and(h3_core::pyval::truthy);
    let keys = body.get("keys").filter(|v| !v.is_null()).cloned();
    if let Some(pack_parts) = body.get("pack_parts").filter(|v| !v.is_null()).cloned() {
        if keys.is_some() || automatic {
            return Err(ApiError::validation("Send `pack_parts` on its own."));
        }
        return set_pack_parts(&state, &pid, &sid, pack_parts, if_match(&headers)?).await;
    }
    if automatic && keys.is_some() {
        return Err(ApiError::validation("Send either `keys` (a chosen order) or `automatic: true`, not both."));
    }
    if !automatic && keys.is_none() {
        return Err(ApiError::validation("Send `keys` (a list of reference keys) or `automatic: true`."));
    }
    let expected = if_match(&headers)?;
    let folder = views::resolve_project(&state.roots(), &pid)?;
    let _guard = state.edit_lock.lock().await;
    let loaded = load(&state, &pid).await?;
    let index = views::find_scene(&loaded, &sid)?;
    let segment = Value::Object(views::segments(&loaded.session)[index].clone());
    if scene_pipeline(&Value::Object(loaded.session.clone()), &segment) == "refmod" {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "NOT_SUPPORTED_FOR_MODE",
            "This project renders with RefMods, which take the scene's references from the Reference Builder scene mappings, not from a chosen MiniMax reference order. Change them with PUT /references/scene-mapping (or PATCH the scene's subject_ids / location_id), and choose a RefPack's parts with `pack_parts` here. Nothing was saved.",
        )
        .details(json!({"mode": "refmod", "feature": "minimax_h3_reference_keys"})));
    }
    let scene_id = h3_core::pyval::text_or_empty(segment.get("id"));
    let result = blocking(move || session_ops::set_scene_reference_keys(&folder, &scene_id, keys.as_ref(), expected, &Stamp::now()))
        .await?
        .map_err(|e| op_error(e, &pid))?;
    let revision = result.get("revision").and_then(Value::as_i64);
    Ok(respond(StatusCode::OK, result, revision))
}
