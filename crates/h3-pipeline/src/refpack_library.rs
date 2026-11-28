//! The RefPacks on disk: list them, find one, delete one. Reads only safetensors headers. Port of `minimax/refpack_library.py` and
//! the file listing of `minimax/refpack_bexplains.py`.
//!
//! Packs live in the RefMod folders under `packs/<type>/<name>.safetensors`. They are RefMod bundles, so the RefMod library
//! (which lists single image and video RefMods) leaves them out, and this library lists only bundles. A bundle saved anywhere in a
//! RefMod folder by the RefMod pack's own Bundle Save is listed too, with one part per member.

use std::fs;
use std::path::{Path, PathBuf};

use h3_core::pyval::{py_str, truthy};
use h3_core::refpack::{metadata_from_header, pack_entry, valid_member_shape, PackEntry, PACK_FOLDER};
use serde_json::{json, Value};

use crate::refmod_library::{name_of, read_safetensors_header, walk, PREVIEW_SUFFIX};

/// One pack file: what its header says, and where it is.
#[derive(Debug, Clone)]
pub struct LibraryPack {
    pub entry: PackEntry,
    pub path: PathBuf,
    pub directory: PathBuf,
    pub size: u64,
    pub has_preview: bool,
}

impl LibraryPack {
    /// The entry without local paths, for the browser and the API (`public_entry`).
    pub fn public(&self) -> Value {
        let mut value = self.entry.to_value();
        value["size"] = json!(self.size);
        value["has_preview"] = json!(self.has_preview);
        value
    }
}

/// Where the preview picture of a pack file is, or would be.
pub fn preview_beside(path: &Path) -> PathBuf {
    path.with_file_name(format!("{}{PREVIEW_SUFFIX}", path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()))
}

/// The pack in one file under the library name `name`: `None` when the file is not a usable pack. Also used to check a download
/// before it is kept.
pub fn read_pack(name: &str, path: &Path, directory: &Path) -> Option<LibraryPack> {
    let header = read_safetensors_header(path)?;
    let entry = pack_entry(name, &header)?;
    let size = fs::metadata(path).ok()?.len();
    Some(LibraryPack { entry, path: path.to_path_buf(), directory: directory.to_path_buf(), size, has_preview: preview_beside(path).is_file() })
}

/// Every readable RefPack, optionally only those of one type. Sorted by name.
pub fn list_packs(dirs: &[PathBuf], pack_type: &str) -> Vec<LibraryPack> {
    let mut seen: Vec<String> = Vec::new();
    let mut entries: Vec<LibraryPack> = Vec::new();
    for directory in dirs {
        let mut files = Vec::new();
        walk(directory, &mut files);
        for path in files {
            let name = name_of(directory, &path);
            if seen.contains(&name) {
                continue;
            }
            if let Some(found) = read_pack(&name, &path, directory) {
                if pack_type.is_empty() || found.entry.pack_type == pack_type {
                    seen.push(name);
                    entries.push(found);
                }
            }
        }
    }
    entries.sort_by_key(|p| p.entry.name.to_lowercase());
    entries
}

/// A name that cannot leave the RefMod folders, with forward slashes. Empty for any other.
fn safe_name(name: &str) -> String {
    let text = name.replace('\\', "/").trim().to_string();
    if text.is_empty() || text.starts_with('/') || text.contains(':') || text.split('/').any(|p| p == "..") {
        return String::new();
    }
    text
}

/// One RefPack by name. A name that could leave the RefMod folders finds nothing.
pub fn find_pack(dirs: &[PathBuf], name: &str) -> Option<LibraryPack> {
    let text = safe_name(name);
    if text.is_empty() {
        return None;
    }
    for directory in dirs {
        let path = directory.join(format!("{text}.safetensors"));
        if path.is_file() {
            return read_pack(&text, &path, directory);
        }
    }
    None
}

/// Where the preview PNG is (or would be) for a pack, or `None` for an unknown name.
pub fn preview_path(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    find_pack(dirs, name).map(|pack| preview_beside(&pack.path))
}

fn belongs_to_the_refmod_pack(directory: &Path) -> bool {
    directory.parent().and_then(Path::file_name).is_some_and(|n| n == "ComfyUI-MiniMaxH3Mod")
}

/// The RefMod folder new packs are saved in: the first one that is not the RefMod pack's own `mods` folder, else
/// `models/refmods`. `None` when ComfyUI reported neither.
pub fn writable_root(dirs: &[PathBuf], models: Option<&Path>) -> Option<PathBuf> {
    dirs.iter().find(|dir| !belongs_to_the_refmod_pack(dir)).cloned().or_else(|| models.map(|models| models.join("refmods")))
}

/// Where a pack of this type and file name is saved below the writable RefMod folder.
pub fn pack_path(root: &Path, pack_type: &str, stem: &str) -> PathBuf {
    root.join(PACK_FOLDER).join(pack_type).join(format!("{stem}.safetensors"))
}

/// Delete one RefPack file and its preview. Only files under a `packs` folder are deleted.
pub fn delete_pack(dirs: &[PathBuf], name: &str) -> Result<Value, DeleteError> {
    let Some(pack) = find_pack(dirs, name) else { return Err(DeleteError::Refused(format!("No RefPack named '{name}'."))) };
    let saved = &pack.entry.name;
    if saved.split('/').next() != Some(PACK_FOLDER) {
        return Err(DeleteError::Refused(format!("'{saved}' is not in the {PACK_FOLDER} folder, so it is not deleted here.")));
    }
    if belongs_to_the_refmod_pack(&pack.directory) {
        return Err(DeleteError::Refused(format!("'{saved}' belongs to the MiniMaxH3Mod pack and cannot be deleted here.")));
    }
    let preview = preview_beside(&pack.path);
    fs::remove_file(&pack.path).map_err(|e| DeleteError::Failed(e.to_string()))?;
    if preview.is_file() {
        fs::remove_file(&preview).map_err(|e| DeleteError::Failed(e.to_string()))?;
    }
    eprintln!("[VRGDG-RS RefPack] Deleted {saved}");
    Ok(json!({"name": saved}))
}

/// Why a pack was not deleted: the request is refused, or the file system failed.
#[derive(Debug, Clone, PartialEq)]
pub enum DeleteError {
    Refused(String),
    Failed(String),
}

// -- BExplains RefPacks (`models/refpacks`) -------------------------------------------------------------------------------------

const BEXPLAINS_PACK_KEY: &str = "bexplains_refpack";
const BEXPLAINS_BUNDLE_KEY: &str = "bexplains_references";
pub const BEXPLAINS_BUNDLE_SUFFIX: &str = ".references.safetensors";

/// The RefPack part role a BExplains group role becomes.
fn bexplains_role(role: &str) -> Option<&'static str> {
    match role {
        "subject" | "character" => Some("identity"),
        "outfit" => Some("outfit"),
        "location" => Some("location"),
        "style" => Some("style"),
        "item" | "reference" => Some("object"),
        "motion" | "video" => Some("motion"),
        "audio" => Some("voice"),
        _ => None,
    }
}

fn kind_role(kind: &str) -> Option<&'static str> {
    match kind {
        "image" => Some("identity"),
        "video" => Some("motion"),
        "audio" => Some("voice"),
        _ => None,
    }
}

/// The items of `value or []`: `None` for a value Python could not read this way.
fn items_of(value: Option<&Value>) -> Option<Vec<Value>> {
    match value {
        Some(v) if truthy(v) => v.as_array().cloned(),
        _ => Some(Vec::new()),
    }
}

struct Group {
    name: String,
    role: &'static str,
    kinds: Vec<String>,
}

/// The groups of a bundle, or the one group a single pack is. `None` when the file is not a BExplains RefPack that can be read.
fn bexplains_groups(header: &Value) -> Option<Vec<Group>> {
    let groups: Vec<Value> = match metadata_from_header(header, BEXPLAINS_BUNDLE_KEY) {
        Some(bundle) => {
            let references = bundle.get("references").filter(|v| truthy(v));
            if references.is_some_and(|r| !r.is_object()) {
                return None;
            }
            // Anything iterable that is not a list holds no groups.
            match references.and_then(|r| r.get("groups")).filter(|v| truthy(v)) {
                Some(Value::Array(stored)) => stored.iter().filter(|g| g.is_object()).cloned().collect(),
                Some(Value::Object(_) | Value::String(_)) | None => Vec::new(),
                Some(_) => return None,
            }
        }
        None => {
            let pack = metadata_from_header(header, BEXPLAINS_PACK_KEY)?;
            vec![json!({"role": "", "name": pack.get("name"), "entries": pack.get("entries")})]
        }
    };
    let mut result = Vec::new();
    'groups: for group in groups {
        let mut kinds: Vec<String> = Vec::new();
        for entry in items_of(group.get("entries"))? {
            let entry = entry.as_object()?;
            let kind = entry.get("kind").filter(|v| truthy(v)).map(|v| py_str(Some(v))).unwrap_or_default();
            let key = entry.get(if kind == "audio" { "audio_latent_key" } else { "latent_key" }).and_then(Value::as_str);
            let shape = key.and_then(|key| header.get(key)).and_then(|tensor| tensor.get("shape")).and_then(Value::as_array);
            let Some(shape) = shape else { continue 'groups };
            let Some(mut shape) = shape.iter().map(Value::as_i64).collect::<Option<Vec<_>>>() else { continue 'groups };
            if shape.len() == 4 && kind != "audio" {
                shape.insert(2, 1);
            }
            if kind_role(&kind).is_none() || !valid_member_shape(&kind, &shape) {
                continue 'groups;
            }
            kinds.push(kind);
        }
        let Some(first) = kinds.first() else { continue };
        let named = group.get("role").filter(|v| truthy(v)).map(|v| py_str(Some(v))).unwrap_or_default();
        let role = bexplains_role(&named).or_else(|| kind_role(first))?;
        let name = group.get("name").filter(|v| truthy(v)).map(|v| py_str(Some(v))).unwrap_or_else(|| "Part".into());
        result.push(Group { name, role, kinds });
    }
    Some(result)
}

fn every_safetensors(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else { return };
    for item in read.flatten() {
        let path = item.path();
        if path.is_dir() {
            every_safetensors(&path, found);
        } else if path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".safetensors")) {
            found.push(path);
        }
    }
}

/// Every BExplains pack and bundle below `root` (`models/refpacks`) that holds MiniMax H3 references, with what each group would
/// become.
pub fn list_bexplains(root: &Path) -> Vec<Value> {
    let mut files = Vec::new();
    every_safetensors(root, &mut files);
    let mut found: Vec<(String, Value)> = Vec::new();
    for path in files {
        let Some(groups) = read_safetensors_header(&path).and_then(|header| bexplains_groups(&header)).filter(|g| !g.is_empty()) else { continue };
        let file = path.strip_prefix(root).unwrap_or(&path).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
        let bundle = file.ends_with(BEXPLAINS_BUNDLE_SUFFIX);
        let groups: Vec<Value> = groups
            .iter()
            .enumerate()
            .map(|(index, group)| json!({"index": index, "name": group.name, "role": group.role, "kind": group.kinds[0], "count": group.kinds.len()}))
            .collect();
        found.push((file.to_lowercase(), json!({"file": file, "bundle": bundle, "groups": groups})));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, value)| value).collect()
}
