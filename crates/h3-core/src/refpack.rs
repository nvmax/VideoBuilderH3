//! The RefPack file format: one RefMod bundle that carries a character, place or style with all its parts. Port of
//! `minimax/refpack_format.py`.
//!
//! A RefPack is an ordinary ComfyUI-MiniMaxH3Mod bundle (`refmod_meta` with `_format_version` 5 and tensors `ref_0` ... `ref_N`),
//! so the RefMod pack's own loader can open it. One extra header entry, `vrgdg_refpack`, says what the bundle is: its type, and
//! named parts (the face, an outfit, a voice ...) that each point at some of the bundle's members. A part is the unit a scene turns
//! on or off, and counts as one scene reference.
//!
//! Everything here works from a safetensors header, so nothing reads tensors. Packs are made inside ComfyUI
//! (`VRGDG_RefPackBuild`); this app only checks the request ([`normalize_spec`]).

use serde_json::{json, Value};

use crate::prompt::reference_prompting::role_guide;
use crate::pyval::{py_str, to_float, truthy, Obj};

pub const BUNDLE_META_KEY: &str = "refmod_meta";
pub const PACK_META_KEY: &str = "vrgdg_refpack";
pub const PACK_FORMAT: &str = "vrgdg.refpack";
pub const PACK_VERSION: i64 = 1;
pub const BUNDLE_FORMAT_VERSION: i64 = 5;
pub const PACK_FOLDER: &str = "packs";
pub const MAX_MEMBERS: usize = 256;
pub const MAX_PARTS: usize = 32;

/// What a part is for, in the order the pickers list the features.
pub const ROLES: [&str; 7] = ["identity", "outfit", "location", "style", "object", "motion", "voice"];

pub const PACK_TYPES: [&str; 10] = ["character", "creature", "location", "outfit", "style", "object", "prop", "vehicle", "motion", "voice"];

/// The role that makes a pack what its type says it is, in the order a pack without a type takes one from its first part.
const TYPE_MAIN_ROLE: [(&str, &str); 10] = [
    ("character", "identity"),
    ("creature", "identity"),
    ("location", "location"),
    ("outfit", "outfit"),
    ("style", "style"),
    ("object", "object"),
    ("prop", "object"),
    ("vehicle", "object"),
    ("motion", "motion"),
    ("voice", "voice"),
];

/// The member kinds a part of `role` may hold. `None` for a role that does not exist.
pub fn role_kinds(role: &str) -> Option<&'static [&'static str]> {
    match role {
        "identity" | "outfit" | "location" | "style" | "object" => Some(&["image", "video"]),
        "motion" => Some(&["video"]),
        "voice" => Some(&["audio"]),
        _ => None,
    }
}

/// Short words the pickers and shared listings show for a pack's parts.
pub fn role_features(role: &str) -> &'static str {
    match role {
        "identity" => "face and body",
        "outfit" => "outfits",
        "location" => "location",
        "style" => "style",
        "object" => "object",
        "motion" => "motion",
        "voice" => "voice",
        _ => "",
    }
}

/// The role that makes a pack what its type says it is. `None` for a type that does not exist.
pub fn type_main_role(pack_type: &str) -> Option<&'static str> {
    TYPE_MAIN_ROLE.iter().find(|(t, _)| *t == pack_type).map(|(_, role)| *role)
}

/// The card's reference type a pack of each type is made for, as the Reference Builder sets it on a new card
/// (`_PACK_REFERENCE_TYPES` in `agent_api/mutations.py`).
pub fn pack_reference_type(pack_type: &str) -> Option<&'static str> {
    match pack_type {
        "character" => Some("character"),
        "creature" => Some("creature"),
        "location" => Some("environment"),
        "outfit" => Some("outfit"),
        "style" => Some("style"),
        "object" => Some("object"),
        "prop" => Some("prop"),
        "vehicle" => Some("vehicle"),
        "motion" | "voice" => Some("other"),
        _ => None,
    }
}

/// What a RefMod's concept type becomes when a plain bundle (no pack header) is read as a pack.
fn concept_role(concept: &str) -> &'static str {
    match concept {
        "identity" => "identity",
        "clothing" | "clothing_men" | "clothing_women" => "outfit",
        "background" => "location",
        "style" => "style",
        "pose_motion" => "motion",
        "voice" | "singing" | "music_style" | "sound_fx" | "ambience" => "voice",
        _ => "object",
    }
}

/// `_text`: `str(value if value is not None else "").strip()`.
fn text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(other) => py_str(Some(other)).trim().to_string(),
    }
}

fn take(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Python `str.capitalize()`.
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect(),
        None => String::new(),
    }
}

/// A pack's file name: no path separators or characters Windows refuses.
pub fn clean_name(name: Option<&Value>) -> Result<String, String> {
    let cleaned: String = text(name).chars().map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') { '_' } else { c }).collect();
    let trimmed = take(cleaned.trim_matches([' ', '.']), 80);
    let trimmed = trimmed.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        return Err("Enter a name for the RefPack.".into());
    }
    Ok(trimmed.to_string())
}

/// An id made from a part's label, with `-2`, `-3` ... when it is taken.
pub fn part_id(label: &str, taken: &[String]) -> String {
    let mut base = String::new();
    let mut gap = false;
    for c in label.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !base.is_empty() {
                base.push('-');
            }
            gap = false;
            base.push(c);
        } else {
            gap = true;
        }
    }
    let mut base = take(&base, 40);
    if base.is_empty() {
        base = "part".into();
    }
    let (mut candidate, mut number) = (base.clone(), 2);
    while taken.contains(&candidate) {
        candidate = format!("{base}-{number}");
        number += 1;
    }
    candidate
}

/// The library name of a pack: its path below the RefMod folder, without the extension.
pub fn pack_name(pack_type: &str, stem: &str) -> String {
    format!("{PACK_FOLDER}/{pack_type}/{stem}")
}

/// H3 tokens of one member from its tensor shape: `[1,24,T,H,W]` visual or `[1,32,2,T]` audio.
pub fn member_tokens(kind: &str, shape: &[i64]) -> i64 {
    if kind == "audio" {
        return shape.last().copied().unwrap_or(0).saturating_mul(2);
    }
    let side = |i: usize| shape.get(i).copied().unwrap_or(0).div_euclid(2);
    shape.get(2).copied().unwrap_or(0).saturating_mul(side(3)).saturating_mul(side(4))
}

/// Whether a tensor of `shape` can be a member of `kind`.
pub fn valid_member_shape(kind: &str, shape: &[i64]) -> bool {
    if kind == "audio" {
        return shape.len() == 4 && shape[..3] == [1, 32, 2] && shape[3] > 0;
    }
    if shape.len() != 5 || shape[..2] != [1, 24] || shape[2..].iter().any(|n| *n < 1) || shape[3] % 2 != 0 || shape[4] % 2 != 0 {
        return false;
    }
    kind == "video" || shape[2] == 1
}

/// The shape of a tensor entry of a safetensors header, when it is a list of whole numbers.
pub fn tensor_shape(tensor: &Value) -> Option<Vec<i64>> {
    tensor.get("shape")?.as_array()?.iter().map(Value::as_i64).collect()
}

// -- create requests ------------------------------------------------------------------------------------------------------------

/// Check a create request and return it in one shape. The error is a message the UI can show.
///
/// `{"name", "type", "description", "prompt_notes", "overwrite", "quality", "parts": [{"id"?, "role", "label", "description",
/// "default", "sources": [source, ...]}]}`. A source is one of `{"refmod": name}`, `{"pack": name, "part": id}`,
/// `{"bexplains": file, "group"?: n}`, `{"image": path, "crop"?: [x0,y0,x1,y1]}`, `{"video": path}` or
/// `{"audio": path, "start"?: seconds, "seconds"?: seconds}`.
pub fn normalize_spec(payload: &Value) -> Result<Obj, String> {
    let Some(payload) = payload.as_object() else { return Err("The RefPack request must be an object.".into()) };
    let pack_type = text(payload.get("type")).to_lowercase();
    if !PACK_TYPES.contains(&pack_type.as_str()) {
        return Err(format!("Pack type must be one of: {}.", PACK_TYPES.join(", ")));
    }
    let name = clean_name(payload.get("name"))?;
    let raw_parts = payload.get("parts").and_then(Value::as_array).filter(|p| !p.is_empty()).ok_or("Add at least one part to the RefPack.")?;
    if raw_parts.len() > MAX_PARTS {
        return Err(format!("A RefPack can hold at most {MAX_PARTS} parts."));
    }
    let mut parts: Vec<Obj> = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for (index, raw) in raw_parts.iter().enumerate() {
        let position = index + 1;
        let Some(raw) = raw.as_object() else { return Err(format!("Part {position} is not an object.")) };
        let role = text(raw.get("role")).to_lowercase();
        if role_kinds(&role).is_none() {
            return Err(format!("Part {position}: role must be one of: {}.", ROLES.join(", ")));
        }
        let label = Some(take(&text(raw.get("label")), 80)).filter(|l| !l.is_empty()).unwrap_or_else(|| capitalize(role_features(&role)));
        let wanted = text(raw.get("id"));
        let identifier = part_id(if wanted.is_empty() { &label } else { &wanted }, &taken);
        taken.push(identifier.clone());
        let sources = raw.get("sources").and_then(Value::as_array).filter(|s| !s.is_empty()).ok_or_else(|| format!("Part '{label}' needs at least one source."))?;
        let sources = sources.iter().map(|source| normalize_source(source, &role, &label)).collect::<Result<Vec<_>, _>>()?;
        let mut part = Obj::new();
        for (key, value) in [
            ("id", json!(identifier)),
            ("role", json!(role)),
            ("label", json!(label)),
            ("description", json!(take(&text(raw.get("description")), 1000))),
            ("default", json!(raw.get("default") != Some(&Value::Bool(false)))),
            ("sources", Value::Array(sources)),
        ] {
            part.insert(key.into(), value);
        }
        parts.push(part);
    }
    let main_role = type_main_role(&pack_type).unwrap_or("object");
    if !parts.iter().any(|p| p["role"] == main_role) {
        return Err(format!("A {pack_type} pack needs at least one '{main_role}' part."));
    }
    default_parts(&mut parts, raw_parts, type_main_role(&pack_type).unwrap_or_default());
    let mut spec = Obj::new();
    for (key, value) in [
        ("name", json!(name)),
        ("type", json!(pack_type)),
        ("description", json!(take(&text(payload.get("description")), 2000))),
        ("prompt_notes", json!(take(&text(payload.get("prompt_notes")), 4000))),
        ("overwrite", json!(payload.get("overwrite").is_some_and(truthy))),
        ("quality", json!(text(payload.get("quality")))),
        ("parts", Value::Array(parts.into_iter().map(Value::Object).collect())),
    ] {
        spec.insert(key.into(), value);
    }
    Ok(spec)
}

/// Which parts are on when the request does not say (`_default_parts`). Outfits are alternatives, so only the first one is on. A
/// voice and a movement are chosen per scene, so they are off unless they are what the pack is (then the first one is on).
fn default_parts(parts: &mut [Obj], raw_parts: &[Value], main_role: &str) {
    let mut on: Vec<String> = Vec::new();
    for (part, raw) in parts.iter_mut().zip(raw_parts) {
        let role = part.get("role").and_then(Value::as_str).unwrap_or("").to_string();
        if !matches!(role.as_str(), "outfit" | "voice" | "motion") {
            continue;
        }
        if raw.get("default").is_none() {
            let first = !on.contains(&role) && (role == "outfit" || role == main_role);
            part.insert("default".into(), json!(first));
        }
        if part["default"] == true {
            on.push(role);
        }
    }
}

fn normalize_source(source: &Value, role: &str, label: &str) -> Result<Value, String> {
    let Some(source) = source.as_object() else { return Err(format!("Part '{label}': every source must be an object.")) };
    let refmod = text(source.get("refmod"));
    if !refmod.is_empty() {
        return Ok(json!({"refmod": refmod}));
    }
    let pack = text(source.get("pack"));
    if !pack.is_empty() {
        let part = text(source.get("part"));
        if part.is_empty() {
            return Err(format!("Part '{label}': name the part to copy from pack '{}'.", py_str(source.get("pack"))));
        }
        return Ok(json!({"pack": pack, "part": part}));
    }
    let bexplains = text(source.get("bexplains"));
    if !bexplains.is_empty() {
        let group = match source.get("group") {
            None => 0,
            Some(Value::Number(n)) => n.as_u64().ok_or_else(|| format!("Part '{label}': the BExplains group must be a whole number."))?,
            Some(_) => return Err(format!("Part '{label}': the BExplains group must be a whole number.")),
        };
        return Ok(json!({"bexplains": bexplains, "group": group}));
    }
    for (media, kinds) in [("image", &["image", "video"][..]), ("video", &["video"][..]), ("audio", &["audio"][..])] {
        let path = text(source.get(media));
        if path.is_empty() {
            continue;
        }
        let allowed = role_kinds(role).unwrap_or(&[]);
        if !kinds.iter().any(|kind| allowed.contains(kind)) {
            return Err(format!("Part '{label}': a {role} part cannot use {media} files."));
        }
        let mut result = Obj::new();
        result.insert(media.into(), json!(path));
        if media == "video" && source.get("pose") == Some(&Value::Bool(true)) {
            if role != "motion" {
                return Err(format!("Part '{label}': only a motion part can turn a video into a pose."));
            }
            result.insert("pose".into(), json!(true));
        }
        if media == "image" {
            if let Some(crop) = source.get("crop").filter(|c| !c.is_null()) {
                result.insert("crop".into(), crop.clone());
            }
        }
        if media == "audio" {
            for (key, low) in [("start", 0.0), ("seconds", 0.1)] {
                let Some(value) = source.get(key).filter(|v| !v.is_null()) else { continue };
                let value = to_float(value).ok_or_else(|| format!("Part '{label}': audio {key} must be a number."))?;
                if !(low..=36000.0).contains(&value) {
                    return Err(format!("Part '{label}': audio {key} is out of range."));
                }
                result.insert(key.into(), json!(value));
            }
        }
        return Ok(Value::Object(result));
    }
    Err(format!("Part '{label}': a source needs a refmod, pack, bexplains file, image, video or audio."))
}

// -- reading a saved pack -------------------------------------------------------------------------------------------------------

/// What the prompt guide adds for a motion part saved as a pose.
const POSE_ADVICE: &str = "This is a pose video (a stick figure): copy its movement only, and never show a stick figure.";

/// One part of a saved pack.
#[derive(Debug, Clone, PartialEq)]
pub struct PackPart {
    pub id: String,
    pub role: String,
    pub label: String,
    pub description: String,
    /// Switched on when the pack is added to a card.
    pub default: bool,
    /// `image`, `video` or `audio`. Every member of a part has the same kind.
    pub kind: String,
    pub count: usize,
    pub tokens: i64,
    /// The tensors (`ref_N`) the part holds.
    pub members: Vec<usize>,
    /// A motion clip saved as a stick-figure pose video.
    pub pose: bool,
    /// How many frames at 24 fps a movement lasts. 0 for every other part.
    pub frames: i64,
}

impl PackPart {
    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "id": self.id, "role": self.role, "label": self.label, "description": self.description, "default": self.default,
            "kind": self.kind, "count": self.count, "tokens": self.tokens, "members": self.members,
        });
        if self.pose {
            value["pose"] = json!(true);
        }
        if self.frames > 0 {
            value["frames"] = json!(self.frames);
        }
        value
    }
}

/// A library entry for a pack, read from its safetensors header (`pack_entry`).
#[derive(Debug, Clone, PartialEq)]
pub struct PackEntry {
    /// The path below the RefMod folder without the extension.
    pub name: String,
    pub stem: String,
    pub pack_type: String,
    /// Whether the file says what it is (a `vrgdg_refpack` header). A plain bundle gets one part per member.
    pub labelled: bool,
    pub title: String,
    pub description: String,
    pub prompt_notes: String,
    pub parts: Vec<PackPart>,
    pub features: Vec<String>,
    /// How many references the file holds.
    pub members: usize,
    /// Tokens of the parts that are on by default.
    pub tokens: i64,
    pub all_tokens: i64,
}

impl PackEntry {
    pub fn to_value(&self) -> Value {
        json!({
            "name": self.name, "stem": self.stem, "pack_type": self.pack_type, "labelled": self.labelled, "title": self.title,
            "description": self.description, "prompt_notes": self.prompt_notes,
            "parts": self.parts.iter().map(PackPart::to_value).collect::<Vec<_>>(), "features": self.features,
            "members": self.members, "tokens": self.tokens, "all_tokens": self.all_tokens,
        })
    }
}

/// The JSON object stored under `key` in a safetensors header's metadata, or `None`.
pub fn metadata_from_header(header: &Value, key: &str) -> Option<Obj> {
    let raw = header.get("__metadata__")?.get(key)?.as_str()?;
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Parts for a bundle saved without a pack header (the RefMod pack's own Bundle Save): one per member.
fn plain_bundle_parts(members: &[Value]) -> Vec<Value> {
    let mut parts = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    let mut outfits = 0;
    for (index, member) in members.iter().enumerate() {
        let kind = text(member.get("kind"));
        let mut role = if kind == "audio" { "voice" } else { concept_role(&text(member.get("concept_type"))) };
        if !role_kinds(role).unwrap_or(&[]).contains(&kind.as_str()) {
            role = if kind != "audio" { "object" } else { "voice" };
        }
        let label = Some(text(member.get("name"))).filter(|l| !l.is_empty()).unwrap_or_else(|| capitalize(role_features(role)));
        let identifier = part_id(&label, &taken);
        taken.push(identifier.clone());
        outfits += usize::from(role == "outfit");
        parts.push(json!({
            "id": identifier, "role": role, "label": label, "description": text(member.get("description")),
            "default": role != "outfit" || outfits == 1, "members": [index],
        }));
    }
    parts
}

/// The frames at 24 fps a video latent of this length was made from (H3 clips are 5 + 17 n frames).
pub fn video_frames(latent_t: i64) -> i64 {
    if latent_t <= 1 { 1 } else { (latent_t - 2).max(0) / 5 * 17 + 5 }
}

/// A library entry for a pack from its safetensors header, or `None` when the file is not a usable pack.
pub fn pack_entry(name: &str, header: &Value) -> Option<PackEntry> {
    let bundle = metadata_from_header(header, BUNDLE_META_KEY)?;
    if bundle.get("kind").and_then(Value::as_str) != Some("bundle") || bundle.get("_format_version").and_then(Value::as_f64) != Some(BUNDLE_FORMAT_VERSION as f64) {
        return None;
    }
    let members = bundle.get("members")?.as_array().filter(|m| !m.is_empty() && m.len() <= MAX_MEMBERS)?;
    let mut tensors: Vec<(&str, i64, i64)> = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let member = member.as_object()?;
        let tensor = header.get(format!("ref_{index}")).filter(|t| t.is_object())?;
        let kind = member.get("kind").and_then(Value::as_str).filter(|k| matches!(*k, "image" | "video" | "audio"))?;
        let shape = tensor_shape(tensor).filter(|shape| valid_member_shape(kind, shape))?;
        tensors.push((kind, member_tokens(kind, &shape), shape.get(2).copied().unwrap_or(0)));
    }

    let pack = metadata_from_header(header, PACK_META_KEY);
    if let Some(pack) = &pack {
        if pack.get("format").and_then(Value::as_str) != Some(PACK_FORMAT) || pack.get("version").and_then(Value::as_f64) != Some(PACK_VERSION as f64) {
            return None;
        }
    }
    let labelled = pack.is_some();
    let raw_parts: Vec<Value> = match &pack {
        Some(pack) => pack.get("parts")?.as_array()?.clone(),
        None => plain_bundle_parts(members),
    };
    if raw_parts.is_empty() {
        return None;
    }
    let mut parts: Vec<PackPart> = Vec::new();
    for raw in raw_parts.iter().take(MAX_PARTS) {
        let raw = raw.as_object()?;
        let role = text(raw.get("role"));
        let allowed = role_kinds(&role)?;
        let indices = raw.get("members")?.as_array().filter(|m| !m.is_empty())?;
        let indices: Vec<usize> = indices.iter().map(|i| i.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n < tensors.len())).collect::<Option<_>>()?;
        let kind = tensors[indices[0]].0;
        if indices.iter().any(|i| tensors[*i].0 != kind) || !allowed.contains(&kind) {
            return None;
        }
        let taken: Vec<String> = parts.iter().map(|p| p.id.clone()).collect();
        // How long a movement is, so a scene can be made as long as its clip.
        let frames = if role == "motion" && kind == "video" { indices.iter().map(|i| video_frames(tensors[*i].2)).max().unwrap_or(0) } else { 0 };
        parts.push(PackPart {
            id: Some(text(raw.get("id"))).filter(|i| !i.is_empty()).unwrap_or_else(|| part_id(&role, &taken)),
            label: Some(text(raw.get("label"))).filter(|l| !l.is_empty()).unwrap_or_else(|| capitalize(role_features(&role))),
            description: text(raw.get("description")),
            default: raw.get("default") != Some(&Value::Bool(false)),
            kind: kind.to_string(),
            count: indices.len(),
            tokens: indices.iter().map(|i| tensors[*i].1).sum(),
            members: indices,
            pose: raw.get("pose") == Some(&Value::Bool(true)),
            frames,
            role,
        });
    }
    if parts.iter().enumerate().any(|(i, part)| parts[..i].iter().any(|other| other.id == part.id)) {
        return None;
    }
    let stem = name.rsplit('/').next().unwrap_or(name).to_string();
    let header_pack = pack.unwrap_or_default();
    let mut pack_type = text(header_pack.get("type"));
    if !PACK_TYPES.contains(&pack_type.as_str()) {
        let first = parts[0].role.as_str();
        pack_type = TYPE_MAIN_ROLE.iter().find(|(_, role)| *role == first).map_or("object", |(t, _)| t).to_string();
    }
    let features = ROLES.iter().filter(|role| parts.iter().any(|p| p.role == **role)).map(|role| role_features(role).to_string()).collect();
    let title = [text(header_pack.get("name")), text(bundle.get("name"))].into_iter().find(|t| !t.is_empty()).unwrap_or_else(|| stem.clone());
    Some(PackEntry {
        name: name.to_string(),
        pack_type,
        labelled,
        title,
        description: text(header_pack.get("description")),
        prompt_notes: text(header_pack.get("prompt_notes")),
        features,
        members: tensors.len(),
        tokens: parts.iter().filter(|p| p.default).map(|p| p.tokens).sum(),
        all_tokens: parts.iter().map(|p| p.tokens).sum(),
        stem,
        parts,
    })
}

/// The ids of the parts that are on by default.
pub fn default_part_ids(entry: &PackEntry) -> Vec<String> {
    entry.parts.iter().filter(|p| p.default).map(|p| p.id.clone()).collect()
}

/// The parts a scene uses, in pack order. `None` means the pack's defaults. Unknown ids are an error.
pub fn selected_parts<'a>(entry: &'a PackEntry, wanted: Option<&[Value]>) -> Result<Vec<&'a PackPart>, String> {
    let chosen: Vec<String> = match wanted {
        Some(items) => items.iter().map(|item| text(Some(item))).collect(),
        None => default_part_ids(entry),
    };
    let missing: Vec<&str> = chosen.iter().filter(|id| !entry.parts.iter().any(|p| &p.id == *id)).map(String::as_str).collect();
    if !missing.is_empty() {
        return Err(format!("RefPack '{}' has no part named {}.", entry.name, missing.join(", ")));
    }
    Ok(entry.parts.iter().filter(|p| chosen.contains(&p.id)).collect())
}

fn label_list(labels: &[String]) -> String {
    match labels {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// How to write a prompt that uses this pack, for people and agents.
///
/// `labels_by_part` gives the real `<Picture n>` / `<Video n>` / `<Audio n>` labels of a scene. Without it the guide describes
/// each part's kind instead.
pub fn prompt_guide(entry: &PackEntry, labels_by_part: Option<&[(String, Vec<String>)]>) -> String {
    let title = [entry.title.as_str(), entry.stem.as_str()].into_iter().find(|t| !t.is_empty()).unwrap_or("Pack");
    let mut lines = vec![format!("{title} is a {} RefPack.", entry.pack_type)];
    if !entry.description.is_empty() {
        lines.push(entry.description.clone());
    }
    for part in &entry.parts {
        let labels = labels_by_part.and_then(|all| all.iter().rev().find(|(id, _)| *id == part.id)).map(|(_, labels)| labels.as_slice()).filter(|l| !l.is_empty());
        if labels_by_part.is_some() && labels.is_none() {
            continue;
        }
        let place = match labels {
            Some(labels) => label_list(labels),
            None => {
                let kind = match part.kind.as_str() {
                    "image" => "picture",
                    "video" => "video",
                    _ => "audio clip",
                };
                let plural = if part.count != 1 { "s" } else { "" };
                format!("{} {kind}{plural}{}", part.count, if part.default { "" } else { ", off by default" })
            }
        };
        let (advice, example) = role_guide(&part.role).unwrap_or(("", ""));
        let mut line = format!("- {} (part id \"{}\", {}): {place}. {advice} Example: \"{example}\"", part.label, part.id, part.role);
        if let Some(first) = labels.filter(|_| part.role == "identity").and_then(<[String]>::first) {
            line.push_str(&format!(" This character's label is {first}."));
        }
        if part.pose {
            line.push(' ');
            line.push_str(POSE_ADVICE);
        }
        if !part.description.is_empty() {
            line.push_str(&format!(" Details: {}", part.description));
        }
        lines.push(line);
    }
    if !entry.prompt_notes.is_empty() {
        lines.push(format!("Author's notes: {}", entry.prompt_notes));
    }
    lines.join("\n")
}
