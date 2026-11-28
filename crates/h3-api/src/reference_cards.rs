//! The RefMod a character or location save names, checked against the saved RefMods before the card is written. Port of `_refmod_binding` in
//! `agent_api/mutations.py`.
//!
//! `source: "refmod"` with `refmod: {name, strength}` (or `refmod` as the RefMod's name, or `refmod_name`) picks a saved RefMod from `GET /refmods`, the way
//! the Reference Builder's RefMod picker does. The folder, type, kind, tokens and frames come from the RefMod file. A RefPack name from `GET /refpacks`
//! binds the pack, and `refmod.parts` (part ids) says which of its parts the card uses. `source: "image"` takes the RefMod off.
//! `session_ops::upsert_reference` then writes what this leaves in the payload.

use h3_core::pyval::{text_or_empty, to_float, Obj};
use h3_core::refpack::PackEntry;
use h3_pipeline::refmod_library::{find_refmod, list_refmods};
use h3_pipeline::refpack_library::{find_pack, list_packs};
use serde_json::{json, Value};

use crate::app::{blocking, AppState};
use crate::error::ApiError;

fn given(payload: &Obj, key: &str) -> Option<Value> {
    payload.get(key).filter(|v| !v.is_null()).cloned()
}

/// The part ids a request names, in pack order. Anything that is not a list of this pack's part ids is refused (`_part_ids`).
pub(crate) fn part_ids(pack: &PackEntry, value: &Value, label: &str) -> Result<Vec<String>, ApiError> {
    let Some(wanted) = value.as_array().and_then(|items| items.iter().map(Value::as_str).collect::<Option<Vec<_>>>()) else {
        return Err(ApiError::validation(format!("{label} must be a list of part ids.")));
    };
    let known: Vec<&str> = pack.parts.iter().map(|part| part.id.as_str()).collect();
    let unknown: Vec<&str> = wanted.iter().copied().filter(|item| !known.contains(item)).collect();
    if !unknown.is_empty() {
        return Err(ApiError::validation(format!("RefPack '{}' has no part {}. Its parts: {}.", pack.name, unknown.join(", "), known.join(", "))));
    }
    Ok(known.into_iter().filter(|id| wanted.contains(id)).map(str::to_string).collect())
}

/// The `refmod` a card gets for a RefPack, as the Reference Builder saves it (`packCardRefmod`). `parts` are the parts the card
/// uses, when the request names them. `session_ops` keeps the card's own choice otherwise and counts the tokens.
fn pack_refmod(pack: &PackEntry, on: Option<Vec<String>>) -> Obj {
    let parts: Vec<Value> = pack
        .parts
        .iter()
        .map(|p| {
            // Everything but the tensor numbers, including a movement's pose mark and length.
            let mut part = p.to_value();
            if let Some(map) = part.as_object_mut() {
                map.remove("members");
            }
            part
        })
        .collect();
    let mut card_pack = json!({"type": pack.pack_type, "parts": parts});
    // The author's notes travel on the card, so the prompt writer gets them.
    if !pack.prompt_notes.trim().is_empty() {
        card_pack["notes"] = json!(pack.prompt_notes.trim());
    }
    let tokens: i64 = match &on {
        Some(on) => pack.parts.iter().filter(|p| on.contains(&p.id)).map(|p| p.tokens).sum(),
        None => pack.tokens,
    };
    if let Some(on) = on {
        card_pack["on"] = json!(on);
    }
    let mut refmod = Obj::new();
    for (key, value) in [("name", json!(pack.name)), ("folder", json!("packs")), ("type", json!(pack.pack_type)), ("kind", json!("pack")), ("tokens", json!(tokens)), ("frames", json!(pack.members)), ("pack", card_pack)] {
        refmod.insert(key.into(), value);
    }
    refmod
}

/// Rewrite `source` and `refmod` in `payload` into what the card should get, or refuse the save.
pub(crate) async fn resolve_refmod(state: &AppState, payload: &mut Obj) -> Result<(), ApiError> {
    let (source, raw, name_only) = (given(payload, "source"), given(payload, "refmod"), given(payload, "refmod_name"));
    payload.remove("refmod_name");
    if source.is_none() && raw.is_none() && name_only.is_none() {
        payload.remove("source");
        payload.remove("refmod");
        return Ok(());
    }
    match source.as_ref().map(Value::as_str) {
        None | Some(Some("refmod")) => {}
        Some(Some("image")) => {
            payload.insert("source".into(), json!("image"));
            payload.remove("refmod");
            return Ok(());
        }
        Some(_) => return Err(ApiError::validation("source must be \"image\" or \"refmod\".")),
    }
    let picked: Obj = match (raw, name_only) {
        (Some(Value::Object(map)), _) => map,
        (Some(Value::String(name)), _) | (None, Some(Value::String(name))) => [("name".to_string(), json!(name))].into_iter().collect(),
        _ => Obj::new(),
    };
    let name = text_or_empty(picked.get("name")).trim().to_string();
    if name.is_empty() {
        return Err(ApiError::validation("source \"refmod\" needs refmod: {\"name\": ...}, a saved RefMod from GET /refmods."));
    }
    let strength = match picked.get("strength").filter(|v| !v.is_null()) {
        None => None,
        Some(value) => match to_float(value).filter(|s| (0.0..=1.0).contains(s)) {
            Some(strength) => Some(strength),
            None => return Err(ApiError::validation("refmod.strength must be a number from 0 to 1.")),
        },
    };
    let dirs = h3_pipeline::context::refmod_dirs_of(&state.cfg).await;
    let lookup = name.clone();
    let (entry, pack, available) = blocking(move || {
        let entry = find_refmod(&dirs, &lookup);
        let pack = if entry.is_none() { find_pack(&dirs, &lookup) } else { None };
        let mut available: Vec<String> = Vec::new();
        if entry.is_none() && pack.is_none() {
            available.extend(list_refmods(&dirs, "").into_iter().take(40).map(|e| e.name));
            available.extend(list_packs(&dirs, "").into_iter().take(40).map(|p| p.entry.name));
        }
        (entry, pack, available)
    })
    .await?;
    let mut refmod = match (entry, pack) {
        (Some(entry), _) => {
            let mut refmod = Obj::new();
            for (key, value) in [("name", json!(entry.name)), ("folder", json!(entry.folder)), ("type", json!(entry.kind_of_concept)), ("kind", json!(entry.kind)), ("tokens", json!(entry.tokens)), ("frames", json!(entry.frames))] {
                refmod.insert(key.into(), value);
            }
            refmod
        }
        (None, Some(pack)) => {
            let on = match picked.get("parts").filter(|v| !v.is_null()) {
                Some(value) => Some(part_ids(&pack.entry, value, "refmod.parts")?),
                None => None,
            };
            pack_refmod(&pack.entry, on)
        }
        (None, None) => {
            let list = if available.is_empty() { "none saved".to_string() } else { available.join(", ") };
            return Err(ApiError::validation(format!("RefMod '{name}' is not in models/refmods. Pick one from GET /refmods or GET /refpacks: {list}.")));
        }
    };
    if let Some(strength) = strength {
        refmod.insert("strength".into(), json!(strength));
    }
    payload.insert("source".into(), json!("refmod"));
    payload.insert("refmod".into(), Value::Object(refmod));
    Ok(())
}
