//! Which RefMods a scene uses, in what order, and the labels the text encoder gives them. Port of
//! `minimax/refmod_scene.py`.
//!
//! A RefMod reference is a Reference Builder card with `source == "refmod"` whose saved RefMod is named in
//! `card["refmod"]["name"]`. Text Encode with RefMods numbers visual mods per kind in loader order: `<Picture n>` for
//! single frame mods, `<Video n>` for mods with several frames and `<Audio n>` for audio. Mods at strength 0 take no number.
//!
//! A card whose `refmod` carries a `pack` names a RefPack. It gives one item per part the scene uses: the parts that make up the
//! card itself (a character's face) join into the card's own item, and every other part (an outfit, a voice) is an item of its
//! own with the id `card id#part id`. A picture part takes one `<Picture n>` per picture. The scene audio is always `<Audio 1>`,
//! so voice parts are numbered after it.

use fancy_regex::{Captures, Regex};
use serde_json::{json, Value};

use crate::pyval::{text_or_empty, to_float, to_int, truthy, Obj};
use crate::refpack::type_main_role;
use crate::scene::{builder, forced_extra_keys, ordered_reference_items, scene_map_value, split_ids, subject_items_for_segment};

pub const TOKEN_WARN_LIMIT: i64 = 8192;
const IMBALANCE_RATIO: f64 = 2.0;

fn text(value: Option<&Value>) -> String {
    text_or_empty(value).trim().to_string()
}

/// Order in a scene: characters, extras, clothing, objects, background, style, then a pack's movement and voice.
fn rank(category: &str) -> i64 {
    match category {
        "character" => 0,
        "extra" => 1,
        "clothing" => 2,
        "object" => 3,
        "background" => 4,
        "style" => 5,
        "motion" => 6,
        "voice" => 7,
        _ => 3,
    }
}

/// What each part of a pack is in a scene when it is not part of the card itself: (category, reference type).
fn part_category(role: &str) -> Option<(&'static str, &'static str)> {
    match role {
        "identity" => Some(("character", "character")),
        "outfit" => Some(("clothing", "outfit")),
        "location" => Some(("background", "environment")),
        "style" => Some(("style", "style")),
        "object" => Some(("object", "object")),
        "motion" => Some(("motion", "other")),
        "voice" => Some(("voice", "other")),
        _ => None,
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "image" => "Picture",
        "audio" => "Audio",
        _ => "Video",
    }
}

pub fn is_refmod_card(card: &Value) -> bool {
    card.is_object() && text(card.get("source")) == "refmod" && card.get("refmod").is_some_and(Value::is_object) && !text(card["refmod"].get("name")).is_empty()
}

/// Whether a RefMod card names a RefPack (`card["refmod"]["pack"]` is an object).
pub fn is_pack_card(card: &Value) -> bool {
    is_refmod_card(card) && card["refmod"].get("pack").is_some_and(Value::is_object)
}

/// The ordering category of a card: character, extra, clothing, object, background or style.
pub fn card_category(card: &Value, kind: &str) -> &'static str {
    match kind {
        "extra" => return "extra",
        "location" => return "background",
        _ => {}
    }
    let reference_type = Some(text(card.get("reference_type"))).filter(|t| !t.is_empty()).unwrap_or_else(|| "character".into());
    match reference_type.as_str() {
        "character" | "creature" => "character",
        "outfit" => "clothing",
        "environment" => "background",
        "style" => "style",
        _ => "object",
    }
}

fn strength(card: &Value) -> f64 {
    match card["refmod"].get("strength") {
        None => 1.0,
        Some(v) => to_float(v).map_or(1.0, |s| s.clamp(0.0, 1.0)),
    }
}

fn item(card: &Value, kind: &str) -> Obj {
    let refmod = &card["refmod"];
    let mut out = Obj::new();
    out.insert("key".into(), json!(format!("{kind}:{}", text(card.get("id")))));
    out.insert("card_id".into(), json!(text(card.get("id"))));
    out.insert("name".into(), json!(Some(text(card.get("name"))).filter(|n| !n.is_empty()).unwrap_or_else(|| text(refmod.get("name")))));
    out.insert("category".into(), json!(card_category(card, kind)));
    out.insert("reference_type".into(), json!(Some(text(card.get("reference_type"))).filter(|t| !t.is_empty()).unwrap_or_else(|| if kind == "location" { "environment".into() } else { "character".into() })));
    out.insert("mod_name".into(), json!(text(refmod.get("name"))));
    out.insert("kind".into(), json!(Some(text(refmod.get("kind"))).filter(|k| !k.is_empty()).unwrap_or_else(|| "video".into())));
    out.insert("strength".into(), json!(strength(card)));
    out.insert("tokens".into(), json!(refmod.get("tokens").filter(|v| truthy(v)).and_then(to_int).unwrap_or(0)));
    out.insert("description".into(), json!(text(card.get("description"))));
    out.insert("wears".into(), json!(text(card.get("wears"))));
    out
}

fn str_of<'a>(item: &'a Obj, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("")
}

fn strength_of(item: &Obj) -> f64 {
    item.get("strength").and_then(Value::as_f64).unwrap_or(0.0)
}

fn tokens_of(item: &Obj) -> i64 {
    item.get("tokens").and_then(Value::as_i64).unwrap_or(0)
}

fn is_pack_item(item: &Obj) -> bool {
    item.get("pack").is_some_and(truthy)
}

/// The labels of an item with several references (`labels`), empty for a plain item.
fn labels_of(item: &Obj) -> Vec<String> {
    item.get("labels").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// The parts of a pack card a scene uses, in pack order (`pack_parts_for_card`).
///
/// The scene's own choice (`choices[card id]`) wins, then the card's (`pack["on"]`), then the pack's defaults.
pub fn pack_parts_for_card(card: &Value, choices: Option<&Value>) -> Vec<Obj> {
    let pack = card.get("refmod").and_then(|r| r.get("pack")).and_then(Value::as_object);
    let parts: Vec<Obj> = pack
        .and_then(|p| p.get("parts"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_object).filter(|p| !text(p.get("id")).is_empty()).cloned().collect())
        .unwrap_or_default();
    let chosen = choices
        .and_then(Value::as_object)
        .and_then(|c| c.get(&text(card.get("id"))))
        .and_then(Value::as_array)
        .or_else(|| pack.and_then(|p| p.get("on")).and_then(Value::as_array));
    match chosen {
        None => parts.into_iter().filter(|p| p.get("default") != Some(&Value::Bool(false))).collect(),
        Some(chosen) => {
            let wanted: Vec<String> = chosen.iter().map(|v| text(Some(v))).collect();
            parts.into_iter().filter(|p| wanted.contains(&text(p.get("id")))).collect()
        }
    }
}

/// An item that stands for `parts` of a pack, from the card's own item.
fn pack_entry_item(mut base: Obj, parts: &[Obj]) -> Obj {
    let whole = |part: &Obj, key: &str| part.get(key).filter(|v| truthy(v)).and_then(to_int);
    base.insert("pack".into(), json!(true));
    base.insert("parts".into(), json!(parts.iter().map(|p| text(p.get("id"))).collect::<Vec<_>>()));
    let kind = parts.first().map(|p| text(p.get("kind"))).filter(|k| !k.is_empty()).unwrap_or_else(|| "image".into());
    base.insert("kind".into(), json!(kind));
    base.insert("count".into(), json!(parts.iter().map(|p| whole(p, "count").unwrap_or(1).max(1)).sum::<i64>()));
    base.insert("tokens".into(), json!(parts.iter().map(|p| whole(p, "tokens").unwrap_or(0)).sum::<i64>()));
    if parts.iter().any(|p| p.get("pose") == Some(&Value::Bool(true))) {
        base.insert("pose".into(), json!(true));
    }
    if let Some(frames) = parts.iter().filter_map(|p| whole(p, "frames")).max() {
        base.insert("frames".into(), json!(frames));
    }
    base
}

fn pack_items(card: &Value, kind: &str, choices: Option<&Value>) -> Vec<Obj> {
    let mut own = item(card, kind);
    let pack = card.get("refmod").and_then(|r| r.get("pack"));
    // Every item of a pack card says whose pack it is and what its author asks of a prompt.
    let owner = own.get("name").cloned().unwrap_or_default();
    own.insert("pack_owner".into(), owner);
    own.insert("pack_notes".into(), json!(text(pack.and_then(|p| p.get("notes")))));
    let pack_type = text(pack.and_then(|p| p.get("type")));
    let main_role = type_main_role(&pack_type).unwrap_or("identity");
    let parts = pack_parts_for_card(card, choices);
    let main: Vec<Obj> = parts.iter().filter(|p| text(p.get("role")) == main_role).cloned().collect();
    // Movement and voice packs are not a person or a thing, whatever type their card was given.
    if matches!(main_role, "motion" | "voice") && str_of(&own, "category") != "extra" {
        own.insert("category".into(), json!(main_role));
    }
    let mut items: Vec<Obj> = Vec::new();
    if let Some(first) = main.first() {
        let first_kind = text(first.get("kind"));
        let same: Vec<Obj> = main.iter().filter(|p| text(p.get("kind")) == first_kind).cloned().collect();
        items.push(pack_entry_item(own.clone(), &same));
    }
    let person = matches!(str_of(&own, "category"), "character" | "extra");
    for part in &parts {
        let role = text(part.get("role"));
        let Some((category, reference_type)) = part_category(&role).filter(|_| role != main_role) else { continue };
        let card_id = format!("{}#{}", str_of(&own, "card_id"), text(part.get("id")));
        let label = Some(text(part.get("label"))).filter(|l| !l.is_empty()).unwrap_or_else(|| role.clone());
        let wears = if person { str_of(&own, "card_id").to_string() } else { str_of(&own, "wears").to_string() };
        let mut entry = own.clone();
        for (key, value) in [
            ("key", json!(format!("{kind}:{card_id}"))),
            ("card_id", json!(card_id)),
            ("name", json!(format!("{}'s {label}", str_of(&own, "name")))),
            ("category", json!(category)),
            ("reference_type", json!(reference_type)),
            ("description", json!(text(part.get("description")))),
            ("wears", json!(wears)),
        ] {
            entry.insert(key.into(), value);
        }
        items.push(pack_entry_item(entry, std::slice::from_ref(part)));
    }
    items
}

/// The subject cards a scene sends: none for a "no character present" scene.
pub fn scene_subject_cards(segment: &Obj, subject_cards: Vec<Value>) -> Vec<Value> {
    if segment.get("no_character_present").is_some_and(truthy) { vec![] } else { subject_cards }
}

/// Turn the cards a scene uses into ordered RefMod items. `override_` is `{character id: clothing card id(s)}` and `part_choices`
/// (`segment["scene_pack_parts"]`) names the parts a pack card uses in this scene.
pub fn compose_items(subject_cards: &[Value], extra_cards: &[Value], location_card: Option<&Value>, all_subjects: &[Value], override_: Option<&Obj>, part_choices: Option<&Value>) -> Vec<Obj> {
    let empty = Obj::new();
    let override_ = override_.unwrap_or(&empty);
    let mut items: Vec<Obj> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut add = |items: &mut Vec<Obj>, card: &Value, kind: &str| {
        if !is_refmod_card(card) {
            return;
        }
        let key = format!("{kind}:{}", text(card.get("id")));
        if seen.contains(&key) {
            return;
        }
        seen.push(key);
        if is_pack_card(card) {
            items.extend(pack_items(card, kind, part_choices));
        } else {
            items.push(item(card, kind));
        }
    };
    for card in subject_cards {
        add(&mut items, card, "subject");
    }
    for card in extra_cards {
        add(&mut items, card, "extra");
    }
    let characters: Vec<String> = items.iter().filter(|i| str_of(i, "category") == "character").map(|i| str_of(i, "card_id").to_string()).collect();
    for character_id in characters {
        if let Some(chosen) = override_.get(&character_id) {
            let chosen: Vec<String> = split_ids(Some(chosen));
            items.retain(|i| !(str_of(i, "category") == "clothing" && str_of(i, "wears") == character_id && !chosen.iter().any(|c| c == str_of(i, "card_id"))));
            for card in all_subjects.iter().filter(|c| c.is_object()) {
                if chosen.contains(&text(card.get("id"))) {
                    add(&mut items, card, "subject");
                }
            }
        }
    }
    if let Some(location) = location_card {
        add(&mut items, location, "location");
    }
    order_items(items)
}

/// Stable order: category rank, then for clothing the position of the character who wears it.
pub fn order_items(items: Vec<Obj>) -> Vec<Obj> {
    let characters: Vec<String> = items.iter().filter(|i| str_of(i, "category") == "character").map(|i| str_of(i, "card_id").to_string()).collect();
    let key = |position: usize, i: &Obj| -> (i64, usize, usize) {
        let clothing = str_of(i, "category") == "clothing";
        let wearer = if clothing { characters.iter().position(|c| c == str_of(i, "wears")).unwrap_or(characters.len()) } else { 0 };
        (rank(str_of(i, "category")), wearer, position)
    };
    let mut indexed: Vec<(usize, Obj)> = items.into_iter().enumerate().collect();
    indexed.sort_by_key(|(position, i)| key(*position, i));
    indexed.into_iter().map(|(_, i)| i).collect()
}

/// Who wears or uses each piece of clothing or prop in one scene. `users` is `segment["scene_item_users"]`.
pub fn apply_scene_item_users(items: Vec<Obj>, users: Option<&Value>) -> Vec<Obj> {
    let empty = Obj::new();
    let chosen = users.and_then(Value::as_object).unwrap_or(&empty);
    let characters: Vec<String> = items.iter().filter(|i| str_of(i, "category") == "character").map(|i| str_of(i, "card_id").to_string()).collect();
    let changed = items
        .into_iter()
        .map(|mut i| {
            let user = text(chosen.get(str_of(&i, "card_id")));
            if matches!(str_of(&i, "category"), "clothing" | "object") && characters.contains(&user) {
                i.insert("wears".into(), json!(user));
            }
            i
        })
        .collect();
    order_items(changed)
}

fn objects_in(refs: &Obj, key: &str) -> Vec<Value> {
    refs.get(key).and_then(Value::as_array).map(|a| a.iter().filter(|v| v.is_object()).cloned().collect()).unwrap_or_default()
}

/// The location card a scene maps to.
fn scene_location_card(refs: &Obj, segment: &Obj, index: usize) -> Option<Value> {
    let location_id = scene_map_value(refs.get("scene_map"), segment, index).map(|v| text(Some(&v))).unwrap_or_default();
    if location_id.is_empty() {
        return None;
    }
    objects_in(refs, "locations").into_iter().find(|l| text(l.get("id")) == location_id)
}

/// The scene's RefMod references in render order, with no labels yet.
pub fn refmod_items_for_scene(session: &Value, segment: &Obj, index: usize) -> Vec<Obj> {
    let refs = builder(session);
    let subjects = objects_in(&refs, "subjects");
    let extras = objects_in(&refs, "extra_subjects");
    let extra_cards: Vec<Value> = forced_extra_keys(&refs, segment, index)
        .iter()
        .filter_map(|key| key.split_once(':').map(|(_, id)| id.to_string()))
        .filter_map(|id| extras.iter().find(|e| text(e.get("id")) == id).cloned())
        .collect();
    let location = scene_location_card(&refs, segment, index);
    let subject_cards: Vec<Value> = subject_items_for_segment(&refs, segment, index).into_iter().map(Value::Object).collect();
    let items = compose_items(&scene_subject_cards(segment, subject_cards), &extra_cards, location.as_ref(), &subjects, None, segment.get("scene_pack_parts"));
    apply_scene_item_users(items, segment.get("scene_item_users"))
}

/// The cards the scene maps that use a RefPack, even when every part is switched off for the scene (`_scene_pack_cards`).
pub fn scene_pack_cards(session: &Value, segment: &Obj, index: usize) -> Vec<Value> {
    let refs = builder(session);
    let subject_cards: Vec<Value> = subject_items_for_segment(&refs, segment, index).into_iter().map(Value::Object).collect();
    let mut cards = scene_subject_cards(segment, subject_cards);
    let location_id = scene_map_value(refs.get("scene_map"), segment, index).map(|v| text(Some(&v))).unwrap_or_default();
    if !location_id.is_empty() {
        cards.extend(objects_in(&refs, "locations").into_iter().filter(|card| crate::pyval::py_str(card.get("id")) == location_id));
    }
    cards.into_iter().filter(is_pack_card).collect()
}

/// Add `label` (for example `<Video 2>`) to each item the way Text Encode with RefMods numbers them. With
/// `include_audio` an `<Audio 1>` entry follows.
pub fn assign_labels(items: &[Obj], include_audio: bool) -> Vec<Obj> {
    assign_labels_after(items, include_audio, include_audio)
}

/// [`assign_labels`] that is told whether the render has the scene audio (`scene_audio`), which is `<Audio 1>`, so voice items are
/// numbered after it. An item with several references (a pack's picture part) also gets `labels`, one per reference.
pub fn assign_labels_after(items: &[Obj], include_audio: bool, scene_audio: bool) -> Vec<Obj> {
    let (mut image, mut video, mut audio) = (0, 0, i64::from(scene_audio));
    let mut labelled: Vec<Obj> = Vec::new();
    for source in items {
        let mut entry = source.clone();
        let kind = if matches!(str_of(source, "kind"), "image" | "video" | "audio") { str_of(source, "kind").to_string() } else { "video".into() };
        let mut labels: Vec<String> = Vec::new();
        if strength_of(source) > 0.0 {
            let count = source.get("count").filter(|v| truthy(v)).and_then(to_int).unwrap_or(1).max(1);
            for _ in 0..count {
                let n = match kind.as_str() {
                    "image" => &mut image,
                    "audio" => &mut audio,
                    _ => &mut video,
                };
                *n += 1;
                labels.push(format!("<{} {}>", kind_label(&kind), n));
            }
        }
        entry.insert("label".into(), json!(labels.first().cloned().unwrap_or_default()));
        if is_pack_item(&entry) {
            entry.insert("labels".into(), json!(labels));
        }
        labelled.push(entry);
    }
    if include_audio && scene_audio {
        let mut entry = Obj::new();
        for (k, v) in [("key", json!("audio:scene")), ("card_id", json!("")), ("name", json!("Scene audio")), ("category", json!("audio")), ("reference_type", json!("audio")), ("mod_name", json!("")), ("kind", json!("audio")), ("strength", json!(1.0)), ("tokens", json!(0)), ("description", json!("")), ("wears", json!("")), ("label", json!("<Audio 1>"))] {
            entry.insert(k.into(), v);
        }
        labelled.push(entry);
    }
    labelled
}

// -- labels in the prompt -------------------------------------------------------------------------------------------------------

fn pattern(source: &str) -> Option<Regex> {
    Regex::new(source).ok()
}

fn matches_text(source: &str, text: &str) -> bool {
    pattern(source).is_some_and(|re| re.is_match(text).unwrap_or(false))
}

/// The end of a match of `source` at the start of `text`, in bytes.
fn leading(source: &str, text: &str) -> Option<usize> {
    pattern(&format!("^(?:{source})")).and_then(|re| re.find(text).ok().flatten().map(|m| m.end()))
}

/// The sentence that places a reference the writer never named, worded for what it is.
fn sentence_for(item: &Obj, main: &str, user: &str) -> String {
    let (label, name, category) = (str_of(item, "label"), str_of(item, "name"), str_of(item, "category"));
    match category {
        "background" => return format!("The setting is {label}."),
        "style" => return format!("The visual style follows {label}."),
        "voice" => return if user.is_empty() { format!("The voice in the scene is the one heard in {label}.") } else { format!("{user} has the voice heard in {label}.") },
        "motion" => return if user.is_empty() { format!("The movement follows {label}.") } else { format!("{user} performs the movement shown in {label}.") },
        "clothing" => return if main.is_empty() { format!("{label} ({name}) is worn in the scene.") } else { format!("{main} wears {label} ({name}).") },
        "object" => {
            return match text(item.get("reference_type")).as_str() {
                "vehicle" if main.is_empty() => format!("{label} ({name}) is parked in the scene."),
                "vehicle" => format!("{main} stands beside {label} ({name})."),
                "prop" => format!("{label} ({name}) stands in the scene as part of the set."),
                _ if user.is_empty() => format!("{label} ({name}) is placed in the scene."),
                _ => format!("{user} holds {label} ({name})."),
            };
        }
        _ => {}
    }
    format!("{label} ({name}) is in the scene.")
}

/// Put a sentence at the end of the first shot (or the last), or at the end of a prompt without shots.
fn add_sentence(prompt: &str, sentence: &str, last: bool) -> String {
    let shots: Vec<usize> = pattern(r"\[Shot \d+\]").map(|re| re.find_iter(prompt).filter_map(Result::ok).map(|m| m.start()).collect()).unwrap_or_default();
    let Some(&start) = (if last { shots.last() } else { shots.first() }) else { return format!("{} {sentence}", prompt.trim_end()) };
    // The last shot ends where the next section of an assembled prompt begins.
    let following = pattern(r"\n\s*\n(?=[a-z_]+:\n)").and_then(|re| re.find(&prompt[start..]).ok().flatten().map(|m| start + m.start()));
    let end = match shots.get(1) {
        Some(&second) if !last => second,
        _ => following.unwrap_or(prompt.len()),
    };
    let block = &prompt[start..end];
    let body = block.trim_end();
    let trailing = &block[body.len()..];
    format!("{}{body} {sentence}{trailing}{}", &prompt[..start], &prompt[end..])
}

/// Put each reference's real label into a prompt written with `<Subject n>` tags (`attach_refmod_labels`).
///
/// `<Subject n>` is the n-th item. Text Encode with RefMods only binds a reference to the words around its own label, so every tag
/// becomes `<Video 1> (Darrel)`. A reference the text never names gets one sentence in the first shot. Running it again changes
/// nothing.
pub fn attach_refmod_labels(prompt_text: &str, items: &[Obj]) -> String {
    let mut written = prompt_text.to_string();
    let labelled: Vec<(usize, &Obj)> = items.iter().enumerate().filter(|(_, i)| !str_of(i, "label").is_empty()).collect();
    if labelled.is_empty() {
        return written;
    }
    for (position, item) in &labelled {
        let replacement = format!("{} ({})", str_of(item, "label"), str_of(item, "name"));
        if let Some(re) = pattern(&format!(r"<Subject {}>(?:\s*\([^)]*\))?", position + 1)) {
            written = re.replace_all(&written, |_: &Captures| replacement.clone()).into_owned();
        }
    }
    let named = |card_id: &str| -> String {
        labelled
            .iter()
            .map(|(_, c)| *c)
            .find(|c| str_of(c, "category") == "character" && (card_id.is_empty() || str_of(c, "card_id") == card_id))
            .map(|c| format!("{} ({})", str_of(c, "label"), str_of(c, "name")))
            .unwrap_or_default()
    };
    let unnamed: Vec<&Obj> = labelled.iter().map(|(_, i)| *i).filter(|i| !written.contains(str_of(i, "label"))).collect();
    for item in unnamed {
        let wears = item.get("wears").and_then(Value::as_str);
        let wearer = wears.and_then(|wears| labelled.iter().map(|(_, c)| *c).find(|c| str_of(c, "card_id") == wears && written.contains(str_of(c, "label"))));
        // Somebody already shown in one outfit changes into the next; they never wear both.
        let changes = labelled.iter().map(|(_, other)| *other).any(|other| {
            !std::ptr::eq(other, item) && str_of(other, "category") == "clothing" && other.get("wears") == item.get("wears") && written.contains(str_of(other, "label"))
        });
        if let Some(wearer) = wearer.filter(|_| str_of(item, "category") == "clothing" && changes) {
            let sentence = format!("Later in the scene, {} ({}) wears {} ({}) instead.", str_of(wearer, "label"), str_of(wearer, "name"), str_of(item, "label"), str_of(item, "name"));
            written = add_sentence(&written, &sentence, true);
            continue;
        }
        if let Some(wearer) = wearer.filter(|_| str_of(item, "category") == "clothing") {
            let label = str_of(wearer, "label");
            let at = written.find(label).map_or(written.len(), |i| i + label.len());
            let end = at + leading(r"\s*\([^)]*\)", &written[at..]).unwrap_or(0);
            let closing = if leading(r"\s*[.,;]", &written[end..]).is_some() { "" } else { "," };
            written = format!("{}, wearing {} ({}){closing}{}", &written[..end], str_of(item, "label"), str_of(item, "name"), &written[end..]);
            continue;
        }
        let main = named("");
        let mut user = wears.filter(|w| !w.is_empty()).map(named).unwrap_or_default();
        if user.is_empty() {
            user = main.clone();
        }
        written = add_sentence(&written, &sentence_for(item, &main, &user), false);
    }
    // A pack part with several pictures names the others once, so every one of them is tied to what it shows.
    for (_, item) in &labelled {
        let others: Vec<String> = labels_of(item).into_iter().skip(1).filter(|label| !written.contains(label.as_str())).collect();
        let Some((last, head)) = others.split_last() else { continue };
        let listed = if head.is_empty() { last.clone() } else { format!("{} and {last}", head.join(", ")) };
        let verb = if head.is_empty() { "shows" } else { "show" };
        written = add_sentence(&written, &format!("{listed} also {verb} {}.", str_of(item, "name")), false);
    }
    written
}

/// How far a scene's length may differ from its movement clip before it is mentioned.
const MOTION_LENGTH_SLACK: f64 = 0.25;

/// One line for each movement whose clip is not as long as the scene (`motion_length_warnings`).
pub fn motion_length_warnings(items: &[Obj], scene_seconds: f64) -> Vec<String> {
    items
        .iter()
        .filter(|item| str_of(item, "category") == "motion" && item.get("strength").and_then(Value::as_f64).unwrap_or(1.0) > 0.0 && scene_seconds > 0.0)
        .filter_map(|item| {
            let clip = item.get("frames").and_then(to_int).filter(|f| *f > 0)? as f64 / 24.0;
            ((scene_seconds - clip).abs() > MOTION_LENGTH_SLACK).then(|| {
                format!(
                    "{}: the movement clip is {clip:.2} s and the scene is {scene_seconds:.2} s. A movement is copied best when the scene is as long as its clip.",
                    str_of(item, "name")
                )
            })
        })
        .collect()
}

/// Apply `change` to the parts of `value` that are not inside quotes.
fn outside_quotes(value: &str, mut change: impl FnMut(&str) -> String) -> String {
    let Some(quoted) = pattern("“[^”]*”|\"[^\"]*\"") else { return change(value) };
    let mut out = String::new();
    let mut done = 0;
    for found in quoted.find_iter(value).filter_map(Result::ok) {
        out.push_str(&change(&value[done..found.start()]));
        out.push_str(found.as_str());
        done = found.end();
    }
    out.push_str(&change(&value[done..]));
    out
}

/// Repair one shot before the RefMod labels are attached (`enforce_cast_labels`). `people` and `garments` are `(label, name)`.
///
/// A person named without their `<Subject n>` tag gets it, and a sentence in which a garment acts like a person is dropped. Quoted
/// lyrics are left alone.
pub fn enforce_cast_labels(shot_text: &str, people: &[(String, String)], garments: &[(String, String)]) -> String {
    let mut result = shot_text.to_string();
    for (label, name) in people {
        let (label, name) = (label.trim(), name.trim());
        if label.is_empty() || name.is_empty() || result.contains(label) {
            continue;
        }
        let escaped = fancy_regex::escape(name);
        let Some(mention) = pattern(&format!(r"(?i)\b{escaped}(?:\s*\(\s*{escaped}\s*\))?(?!\w)")) else { continue };
        let mut seen = 0;
        result = outside_quotes(&result, |chunk| {
            mention
                .replace_all(chunk, |_: &Captures| {
                    seen += 1;
                    if seen == 1 { format!("{label} ({name})") } else { label.to_string() }
                })
                .into_owned()
        });
    }
    let doing = r"(?:remain|stand|sit|rest|stay|wait|watch|observ|look|lie|lean|hover|float|appear|is|are)\w*";
    for (label, name) in garments {
        let (label, name) = (label.trim(), name.trim());
        let names: Vec<String> = [label, name].into_iter().filter(|v| !v.is_empty()).map(|v| fancy_regex::escape(v).into_owned()).collect();
        if names.is_empty() {
            continue;
        }
        if let Some(sentence) = pattern(&format!(r"(?i)(^|[.!?]\s+)(?:{})(?:\s*\([^)]*\))?\s+{doing}\b[^.!?]*[.!?]\s*", names.join("|"))) {
            result = sentence.replace_all(&result, |c: &Captures| c.get(1).map_or(String::new(), |m| m.as_str().to_string())).into_owned();
        }
        // A garment the writer still names ("wearing Warm Clothing") gets its tag.
        if !label.is_empty() && !name.is_empty() && !result.contains(label) {
            let escaped = fancy_regex::escape(name);
            let source = format!(r"(?i)(?<![\w(]){escaped}(?:\s*\(\s*{escaped}\s*\))?(?![\w)])");
            let Some(plain) = pattern(&source) else { continue };
            let mut found = false;
            result = outside_quotes(&result, |chunk| {
                if found || !matches_text(&source, chunk) {
                    return chunk.to_string();
                }
                found = true;
                plain.replace(chunk, |_: &Captures| format!("{label} ({name})")).into_owned()
            });
        }
    }
    match pattern(r" {2,}") {
        Some(spaces) => spaces.replace_all(&result, " ").trim().to_string(),
        None => result.trim().to_string(),
    }
}

/// The characters the labels add to a finished prompt, kept back from the writer's budget (`refmod_label_reserve`).
pub fn refmod_label_reserve(references: &[Obj], shots: usize) -> i64 {
    let count = |text: &str| text.chars().count() as i64;
    let mut total = 0;
    for item in references {
        let label = str_of(item, "label");
        if matches!(str_of(item, "category"), "character" | "extra") {
            total += (count(label) + 1) * shots as i64;
        } else {
            total += count(label) + 47;
        }
        let labels = labels_of(item);
        if labels.len() > 1 {
            total += count(&labels.join(", ")) + count(str_of(item, "name")) + 20;
        }
    }
    total
}

/// What the prompt writer is given for a scene (`prompt_reference_items`).
#[derive(Debug, Clone, Default)]
pub struct PromptReferences {
    /// The reference images of the standard pipeline. In the RefMod pipeline, the scene's RefMods in the same shape, in render order.
    pub items: Vec<Obj>,
    /// Every labelled RefMod reference (a pack's movement and voice are not subjects, so they are only here). Empty in the standard
    /// pipeline.
    pub refmod_items: Vec<Obj>,
}

/// The references the prompt writer works with: the reference images, or the scene's RefMods when the project renders with them.
pub fn prompt_reference_items(session: &Value, segment: &Obj, mode: &str, index: usize, audio_mode: &str) -> PromptReferences {
    let pipeline = text(session.get("minimax_h3_settings").and_then(Value::as_object).and_then(|s| s.get("pipeline")));
    if pipeline != "refmod" {
        return PromptReferences { items: ordered_reference_items(session, segment, mode, index), refmod_items: Vec::new() };
    }
    let active: Vec<Obj> = refmod_items_for_scene(session, segment, index).into_iter().filter(|i| strength_of(i) > 0.0).collect();
    let references = assign_labels_after(&active, false, audio_mode != "built_in_audio");
    let mut items: Vec<Obj> = Vec::new();
    for item in &references {
        let category = str_of(item, "category");
        if matches!(category, "motion" | "voice") {
            continue;
        }
        let name = if is_pack_item(item) {
            let parts: Vec<&str> = item.get("parts").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            format!("{}#{}", str_of(item, "mod_name"), parts.join("+"))
        } else {
            str_of(item, "mod_name").to_string()
        };
        let kind = match category {
            "background" => "location",
            "extra" => "extra",
            _ => "subject",
        };
        let mut entry = Obj::new();
        for (key, value) in [
            ("key", json!(str_of(item, "key"))),
            ("kind", json!(kind)),
            ("source_id", json!(str_of(item, "card_id"))),
            ("label", json!(str_of(item, "name"))),
            ("name", json!(str_of(item, "name"))),
            ("description", json!(str_of(item, "description"))),
            ("refmod", Value::Object(item.clone())),
            ("image", json!({"path": format!("refmod://{name}")})),
        ] {
            entry.insert(key.into(), value);
        }
        items.push(entry);
    }
    PromptReferences { items, refmod_items: references }
}

pub fn total_tokens(items: &[Obj]) -> i64 {
    items.iter().filter(|i| strength_of(i) > 0.0).map(tokens_of).sum()
}

/// The scene's token total and the character balance. A person whose weight (tokens times strength) is under half of the
/// strongest person's tends to be duplicated or replaced, so the weakest and strongest are named past the ratio.
pub fn token_report(items: &[Obj]) -> Value {
    let active: Vec<&Obj> = items.iter().filter(|i| strength_of(i) > 0.0).collect();
    let total: i64 = active.iter().map(|i| tokens_of(i)).sum();
    let people: Vec<(f64, &Obj)> = active.iter().filter(|i| matches!(str_of(i, "category"), "character" | "extra") && tokens_of(i) > 0).map(|i| (tokens_of(i) as f64 * strength_of(i), *i)).collect();
    let mut imbalance = Value::Null;
    if people.len() >= 2 {
        let weak = people.iter().fold(people[0], |a, b| if b.0 < a.0 { *b } else { a });
        let strong = people.iter().fold(people[0], |a, b| if b.0 > a.0 { *b } else { a });
        if weak.0 > 0.0 && strong.0 / weak.0 > IMBALANCE_RATIO {
            imbalance = json!({"weak": str_of(weak.1, "name"), "strong": str_of(strong.1, "name"), "ratio": crate::pyval::round_to(strong.0 / weak.0, 1)});
        }
    }
    json!({"total": total, "limit": TOKEN_WARN_LIMIT, "over_limit": total > TOKEN_WARN_LIMIT, "imbalance": imbalance})
}

/// The `refmod_references` list a render carries: the references in render order (the scene audio is not one of them).
pub fn reference_payload(items: &[Obj]) -> Vec<Value> {
    items
        .iter()
        .filter(|i| !str_of(i, "mod_name").is_empty())
        .map(|i| {
            let mut entry = json!({"name": str_of(i, "mod_name"), "strength": strength_of(i), "kind": str_of(i, "kind"), "label": str_of(i, "label"), "card_id": str_of(i, "card_id"), "display_name": str_of(i, "name"), "category": str_of(i, "category")});
            if is_pack_item(i) {
                entry["pack"] = json!(true);
                entry["parts"] = i.get("parts").cloned().unwrap_or_else(|| json!([]));
                entry["labels"] = json!(labels_of(i));
            }
            entry
        })
        .collect()
}
