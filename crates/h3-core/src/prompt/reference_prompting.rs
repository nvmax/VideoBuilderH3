//! What the prompt writer is told about each kind of reference in a scene. Port of `minimax/reference_prompting.py`.
//!
//! The Builder's front end builds the same words (`reference_prompting.mjs`). `fixtures/cases/reference_prompting_cases.json`
//! holds the cases the pack shares between the two.
//!
//! A writer names people and things by `<Subject n>`, the n-th reference of the scene; each is swapped for the reference's own
//! label afterwards. A pack's movement and voice are not subjects, so the writer is given their real `<Video n>` and `<Audio n>`
//! labels.

use serde_json::{json, Value};

use crate::pyval::{py_str, truthy, Obj};

/// What each part of a pack is for and how a prompt uses it: `(role, advice, example)`. Shown to people, agents and writers.
pub const ROLE_GUIDE: [(&str, &str, &str); 7] = [
    (
        "identity",
        concat!(
            "Who the character is. Name them with their label and give them their own actions. The pictures supply face, ",
            "hair and body only: the scene decides pose, framing and background."
        ),
        "<Picture 1> (Mara) walks toward the camera and looks up.",
    ),
    (
        "outfit",
        concat!(
            "Clothes, never a person. Write the character wearing it in every shot they appear in, or with several outfits ",
            "on, one at a time, changing where the scene says. It has no face, action or place of its own."
        ),
        "<Picture 1> (Mara), wearing <Picture 2> (Mara's Red coat), crosses the street.",
    ),
    (
        "location",
        "The setting. Place the action inside it. The scene decides the camera and framing, and it is never a person.",
        "<Picture 1> (Mara) waits under the lamps of <Picture 2> (Old station).",
    ),
    (
        "style",
        "A look only: colours, light, medium and texture for the whole scene. It adds no people, objects or places.",
        "The whole shot is rendered in the style of <Picture 2> (Neon noir).",
    ),
    (
        "object",
        "A thing in the scene. Say who holds, uses or stands beside it. It never acts on its own.",
        "<Picture 1> (Mara) lifts <Picture 2> (Mara's Lantern) to see ahead.",
    ),
    (
        "motion",
        "Movement only. Say once who performs it. Describe that person from their own pictures, never from the video.",
        "<Picture 1> (Mara) performs the movement shown in <Video 1>.",
    ),
    (
        "voice",
        concat!(
            "How the character sounds. Say once whose voice it is. It is not the soundtrack: never ask for its words or ",
            "music to be played."
        ),
        "<Picture 1> (Mara) has the voice heard in <Audio 2>.",
    ),
];

const WARDROBE_HEADER: &str = concat!(
    "WARDROBE, OBJECTS AND PROPS — MANDATORY: These labels are things, not people. Never give one a face, a pose, an ",
    "action, dialogue or a will of its own, and never list one among the people in a shot. The name in parentheses ",
    "says what each thing is: use it as exactly that kind of thing, the way it is normally worn, held, used or placed."
);
const PACK_HEADER: &str = concat!(
    "REFPACK REFERENCES — MANDATORY: Use each of these only for what it is. For a person or a thing write its ",
    "<Subject n> label. For movement and voice write the <Video n> or <Audio n> label shown."
);
const SUBJECT_LABELS_NOTE: &str =
    "Never write <Picture n> or <Video n> for a person or a thing: the Builder puts each reference's own label in.";

/// The advice and example of a part role. `None` for a role that does not exist.
pub fn role_guide(role: &str) -> Option<(&'static str, &'static str)> {
    ROLE_GUIDE.iter().find(|(name, ..)| *name == role).map(|(_, advice, example)| (*advice, *example))
}

/// `str(value if value is not None else "").strip()`.
fn text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(other) => py_str(Some(other)).trim().to_string(),
    }
}

fn is(item: &Obj, key: &str, wanted: &str) -> bool {
    item.get(key).and_then(Value::as_str) == Some(wanted)
}

fn is_person(item: &Obj) -> bool {
    is(item, "category", "character") || is(item, "category", "extra")
}

/// The labels a RefMod scene's writer may use.
pub fn subject_labels_line(labels: &[String]) -> String {
    format!("Available reference labels: {}. {SUBJECT_LABELS_NOTE} Do not define labels in the shot text.", labels.join(", "))
}

/// How clothing, objects, props and vehicles appear. Empty when the scene has none.
///
/// `things`: `{"label", "name", "kind": "clothing"|"object", "reference_type", "wears"}`. `cast`: `{"label", "card_id"}` of the
/// people and creatures, first one first.
pub fn wardrobe_block(things: &[Obj], cast: &[Obj]) -> String {
    if things.is_empty() {
        return String::new();
    }
    let main = cast.first().map_or_else(|| "the main character".to_string(), |person| py_str(person.get("label")));
    let named = |thing: &Obj| {
        let name = text(thing.get("name"));
        format!("{} ({})", py_str(thing.get("label")), if name.is_empty() { "reference".to_string() } else { name })
    };
    let wearer_of = |thing: &Obj| -> String {
        cast.iter()
            .find(|person| !text(thing.get("wears")).is_empty() && person.get("card_id") == thing.get("wears"))
            .map_or_else(|| main.clone(), |person| py_str(person.get("label")))
    };
    let mut lines = vec![WARDROBE_HEADER.to_string()];
    for thing in things {
        let name = text(thing.get("name"));
        let or = |fallback: &str| if name.is_empty() { fallback.to_string() } else { name.clone() };
        let label = named(thing);
        let wearer = wearer_of(thing);
        if is(thing, "kind", "clothing") {
            let worn: Vec<String> = things.iter().filter(|other| is(other, "kind", "clothing") && wearer_of(other) == wearer).map(&named).collect();
            if worn.len() == 1 {
                lines.push(format!("- {label} is clothing worn by {wearer}: write {wearer} wearing it in every shot where {wearer} appears."));
            } else if let Some((last, head)) = worn.split_last().filter(|_| worn.first() == Some(&label)) {
                // Several outfits of one person are one rule, in the place of the first.
                lines.push(format!(
                    "- {} and {last} are different outfits of {wearer}, worn one at a time and never together: write {wearer} in {label} \
                     at the start and change only where the scene directions say, in the order they give. Every shot where {wearer} \
                     appears says which one outfit {wearer} wears and names its main garments and colours from its details or \
                     picture, which overrides any rule against describing clothing. Where the outfit changes, write that it \
                     changes instantly to the new outfit, name the new garments and colours, and say that they completely \
                     replace the earlier ones, naming those too. Word this positively, because a sentence with \"no\" or \
                     \"not\" is removed.",
                    head.join(", ")
                ));
            }
            continue;
        }
        lines.push(if is(thing, "reference_type", "vehicle") {
            format!("- {label} is a vehicle ({}): show {main} driving it, or standing in front of or beside it.", or("item"))
        } else if is(thing, "reference_type", "prop") {
            format!(
                "- {label} is a prop ({}) that is part of the set: place it where it naturally belongs in the scene and stage the \
                 action around it. Nobody needs to hold it, and it stays where it is unless a person moves it.",
                or("item")
            )
        } else {
            format!(
                "- {label} is an object ({}) used by {wearer}: show {wearer} holding and using it the way it is normally used, in \
                 the shots where {wearer} appears.",
                or("item")
            )
        });
    }
    lines.join("\n")
}

/// The rules for a scene's RefPack parts and any style reference, plus each pack author's notes.
///
/// `items` are the scene's labelled references in render order, movement and voice last. `scene_audio` says the render already has
/// a soundtrack as `<Audio 1>`. Empty when there is nothing to say.
pub fn pack_block(items: &[Obj], scene_audio: bool) -> String {
    let tag = |index: usize| format!("<Subject {}>", index + 1);
    // Whose movement or voice this is: the person who has it, else the first character.
    let owner_of = |item: &Obj| -> String {
        let owner = items
            .iter()
            .position(|p| is_person(p) && !text(item.get("wears")).is_empty() && p.get("card_id") == item.get("wears"))
            .or_else(|| items.iter().position(|p| is(p, "category", "character")));
        owner.map_or_else(|| "the performer".to_string(), tag)
    };
    let labelled = |item: &Obj| item.get("label").is_some_and(truthy);

    let mut lines: Vec<String> = Vec::new();
    for (index, item) in items.iter().enumerate().filter(|(_, item)| labelled(item)) {
        let category = item.get("category").and_then(Value::as_str).unwrap_or("");
        let packed = item.get("pack").is_some_and(truthy);
        let label = py_str(item.get("label"));
        let named = format!("{} ({})", tag(index), py_str(item.get("name")));
        match category {
            "style" => lines.push(format!(
                "- {named} is a look only: colours, light, medium and texture for the whole scene. Say once that the shot is \
                 rendered in the style of {}. Never put people, objects or places from it into the scene, and never list it among \
                 the people.",
                tag(index)
            )),
            "background" if packed => lines.push(format!(
                "- {named} is the setting: place the action inside it. Choose the camera and framing from the scene directions, \
                 not from the reference. It is not a person."
            )),
            "motion" if item.get("pose").is_some_and(truthy) => {
                let mover = owner_of(item);
                lines.push(format!(
                    "- {label} is the choreography and alone decides how {mover}'s body moves, overriding the action, motion energy and acting rules for the body: write once, as the whole action, that {mover} performs exactly the movement of {label} from the first frame to the last. Add nothing about what {mover}'s head, shoulders, torso, arms, hips, legs, feet or weight do, or how fast or strong it is. Acting covers brows, eyes and mouth only. Unless the scene directions ask for a camera move, open with a still full-body wide shot that holds {mover} from head to feet, overriding the camera movement rules. Word every sentence positively, because a sentence with \"no\" or \"not\" is removed. Never mention a stick figure, a pose video, lines or a black background, and add no spoken or sung lines of your own."
                ));
            }
            "motion" => {
                let mover = owner_of(item);
                lines.push(format!(
                    "- {label} is movement only: write once that {mover} performs the movement shown in {label}. Do not describe \
                     the person, clothes or place in that video."
                ));
            }
            "voice" => {
                let speaker = owner_of(item);
                let soundtrack = if scene_audio { " <Audio 1> stays the only soundtrack." } else { "" };
                lines.push(format!(
                    "- {label} is how {speaker} sounds: write once that {speaker} has the voice heard in {label}. Never ask for \
                     its words or music to be played.{soundtrack}"
                ));
            }
            _ => {}
        }
        // A pose clip is the whole description of its movement: words about it would compete with it.
        if packed && matches!(category, "clothing" | "object" | "background" | "style" | "motion" | "voice") && !item.get("pose").is_some_and(truthy) {
            let detail = text(item.get("description"));
            if !detail.is_empty() {
                let subject = if matches!(category, "motion" | "voice") { &label } else { &named };
                lines.push(format!("- {subject} details: {detail}"));
            }
        }
    }
    let mut seen: Vec<(String, String)> = Vec::new();
    for item in items.iter().filter(|item| labelled(item)) {
        let (notes, owner) = (text(item.get("pack_notes")), text(item.get("pack_owner")));
        let key = (owner, notes);
        if !key.1.is_empty() && !seen.contains(&key) {
            lines.push(format!("- Notes from the author of the {} pack (follow them): {}", key.0, key.1));
            seen.push(key);
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    lines.insert(0, PACK_HEADER.to_string());
    lines.join("\n")
}

/// The wardrobe and RefPack blocks for a RefMod scene's writer task.
pub fn writer_blocks(items: &[Obj], scene_audio: bool) -> Vec<String> {
    let entry = |pairs: Vec<(&str, Value)>| -> Obj { pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect() };
    let of = |item: &Obj, key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    let (mut cast, mut things) = (Vec::new(), Vec::new());
    for (index, item) in items.iter().enumerate() {
        let tag = json!(format!("<Subject {}>", index + 1));
        if is_person(item) {
            cast.push(entry(vec![("label", tag), ("card_id", of(item, "card_id"))]));
        } else if is(item, "category", "clothing") || is(item, "category", "object") {
            things.push(entry(vec![
                ("label", tag),
                ("name", of(item, "name")),
                ("kind", of(item, "category")),
                ("reference_type", of(item, "reference_type")),
                ("wears", of(item, "wears")),
            ]));
        }
    }
    [wardrobe_block(&things, &cast), pack_block(items, scene_audio)].into_iter().filter(|block| !block.is_empty()).collect()
}
