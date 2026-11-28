//! RefPacks against the pack: its shared scene cases (`fixtures/cases/refpack_scene_cases.json`) and the golden cases of
//! `tools/make_refpack_fixtures.py` (`fixtures/refpack/format.json` and `scene.json`).

mod common;

use common::load;
use h3_core::prompt::lyric_free::scene_performers;
use h3_core::pyval::Obj;
use h3_core::refmod::{
    assign_labels, assign_labels_after, attach_refmod_labels, compose_items, enforce_cast_labels, prompt_reference_items, reference_payload, refmod_items_for_scene,
    motion_length_warnings, refmod_label_reserve, token_report, total_tokens,
};
use h3_core::refpack::{clean_name, normalize_spec, pack_entry, part_id, prompt_guide, selected_parts, video_frames};
use h3_core::story::helpers::refmod_card_fields;
use serde_json::{json, Map, Value};

fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

fn objects(v: &Value) -> Vec<Obj> {
    list(v).into_iter().map(|i| i.as_object().cloned().unwrap_or_default()).collect()
}

fn as_values(items: Vec<Obj>) -> Value {
    Value::Array(items.into_iter().map(Value::Object).collect())
}

#[test]
fn the_shared_pack_cases_match() {
    let cases = load("cases/refpack_scene_cases.json");
    let cases = cases.as_array().unwrap();
    assert!(cases.len() >= 4);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let location = Some(&case["location"]).filter(|l| !l.is_null());
        let subjects = list(&case["subjects"]);
        let items = compose_items(&subjects, &[], location, &subjects, None, Some(&case["part_choices"]));
        let labelled = assign_labels_after(&items, case["include_audio"].as_bool().unwrap(), case["scene_audio"].as_bool().unwrap());
        let actual: Vec<Value> = labelled
            .iter()
            .map(|i| {
                let mut row = json!({"card_id": i["card_id"], "category": i["category"], "label": i["label"], "mod_name": i["mod_name"], "wears": i["wears"]});
                if let Some(labels) = i.get("labels") {
                    row["labels"] = labels.clone();
                }
                row
            })
            .collect();
        assert_eq!(Value::Array(actual), case["expected"], "{name}");
        let items: Vec<Obj> = labelled.into_iter().filter(|i| !i["mod_name"].as_str().unwrap_or("").is_empty()).collect();
        assert_eq!(json!(total_tokens(&items)), case["expected_tokens"], "{name}: tokens");
        let written = attach_refmod_labels(case["prompt"].as_str().unwrap(), &items);
        assert_eq!(written, case["expected_prompt"].as_str().unwrap(), "{name}: prompt");
        assert_eq!(attach_refmod_labels(&written, &items), written, "{name}: a second run changes nothing");
    }
}

#[test]
fn pack_headers_are_read_as_the_pack_reads_them() {
    let data = load("refpack/format.json");
    let entries = data["entries"].as_object().unwrap();
    assert!(entries.len() >= 30);
    for (name, case) in entries {
        let got = pack_entry(&format!("packs/character/{name}"), &case["header"]).map_or(Value::Null, |e| e.to_value());
        assert_eq!(got, case["entry"], "{name}");
    }
}

#[test]
fn create_requests_are_checked_as_the_pack_checks_them() {
    let data = load("refpack/format.json");
    for case in list(&data["specs"]) {
        let got = normalize_spec(&case["request"]);
        match case.get("error") {
            Some(error) => assert_eq!(got.err().as_deref(), error.as_str(), "{}", case["request"]),
            None => assert_eq!(got.map(Value::Object), Ok(case["result"].clone()), "{}", case["request"]),
        }
    }
    for case in list(&data["names"]) {
        let got = clean_name(Some(&case["name"]));
        match case.get("error") {
            Some(error) => assert_eq!(got.err().as_deref(), error.as_str(), "{}", case["name"]),
            None => assert_eq!(got.as_deref().ok(), case["result"].as_str(), "{}", case["name"]),
        }
    }
    for case in list(&data["ids"]) {
        let taken: Vec<String> = list(&case["taken"]).iter().map(|t| t.as_str().unwrap().to_string()).collect();
        assert_eq!(part_id(case["label"].as_str().unwrap(), &taken), case["id"].as_str().unwrap(), "{case}");
    }
}

#[test]
fn part_choices_and_prompt_guides_match() {
    let data = load("refpack/format.json");
    let entry = |header: &str, name: &str| pack_entry(name, &data["entries"][header]["header"]).expect(name);
    let gabriel = entry("labelled", "packs/character/Gabriel");
    for case in list(&data["choices"]) {
        let wanted = case["wanted"].as_array();
        let got = selected_parts(&gabriel, wanted.map(Vec::as_slice)).map(|parts| parts.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
        match case.get("error") {
            Some(error) => assert_eq!(got.err().as_deref(), error.as_str(), "{case}"),
            None => assert_eq!(got.map(|ids| json!(ids)), Ok(case["result"].clone()), "{case}"),
        }
    }
    for case in list(&data["guides"]) {
        let pack = entry(case["header"].as_str().unwrap(), case["name"].as_str().unwrap());
        let labels: Option<Vec<(String, Vec<String>)>> = case["labels"]
            .as_object()
            .map(|all| all.iter().map(|(id, found)| (id.clone(), list(found).iter().map(|l| l.as_str().unwrap().to_string()).collect())).collect());
        assert_eq!(prompt_guide(&pack, labels.as_deref()), case["guide"].as_str().unwrap(), "{case}");
    }
}

#[test]
fn scenes_with_pack_cards_match() {
    let data = load("refpack/scene.json");
    let cases = list(&data["cases"]);
    assert!(cases.len() >= 14);
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let session = &case["session"];
        let segment: Map<String, Value> = session["segments"][0].as_object().unwrap().clone();
        let items = refmod_items_for_scene(session, &segment, 0);
        assert_eq!(as_values(items.clone()), case["items"], "{name}: items");
        let active: Vec<Obj> = items.iter().filter(|i| i["strength"].as_f64().unwrap_or(0.0) > 0.0).cloned().collect();
        let labelled = &case["labelled"];
        assert_eq!(as_values(assign_labels(&items, false)), labelled["none"], "{name}: no scene audio");
        let with_audio = assign_labels(&items, true);
        assert_eq!(as_values(with_audio.clone()), labelled["audio"], "{name}: with scene audio");
        let voiced = assign_labels_after(&active, false, true);
        assert_eq!(as_values(voiced.clone()), labelled["voice_after_audio"], "{name}: voice after the scene audio");
        assert_eq!(as_values(assign_labels_after(&active, true, false)), labelled["built_in"], "{name}: built-in audio");
        assert_eq!(Value::Array(reference_payload(&voiced)), case["payload"], "{name}: payload");
        assert_eq!(json!(total_tokens(&items)), case["tokens"], "{name}: tokens");
        assert_eq!(token_report(&with_audio), case["report"], "{name}: report");
        assert_eq!(json!([refmod_label_reserve(&voiced, 1), refmod_label_reserve(&voiced, 3)]), case["reserve"], "{name}: reserve");
        for mode in ["input_audio", "built_in_audio"] {
            let given = prompt_reference_items(session, &segment, "reference_to_video", 0, mode);
            assert_eq!(as_values(given.items), case["prompt_items"][mode]["items"], "{name} {mode}: writer items");
            assert_eq!(as_values(given.refmod_items), case["prompt_items"][mode]["refmod_items"], "{name} {mode}: writer references");
        }
        let mut standard = session.clone();
        standard["minimax_h3_settings"]["pipeline"] = json!("standard");
        assert!(prompt_reference_items(&standard, &segment, "reference_to_video", 0, "input_audio").refmod_items.is_empty(), "{name}");
        let (performer, labels) = scene_performers(session.as_object().unwrap(), &segment, "reference_to_video");
        assert_eq!(json!(performer), case["performers"][0], "{name}: performer");
        let found: Map<String, Value> = labels.0.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        assert_eq!(Value::Object(found), case["performers"][1], "{name}: performer labels");
        for attached in list(&case["attached"]) {
            let written = attach_refmod_labels(attached["prompt"].as_str().unwrap(), &voiced);
            assert_eq!(written, attached["written"].as_str().unwrap(), "{name}: {}", attached["prompt"]);
            assert_eq!(attach_refmod_labels(&written, &voiced), attached["again"].as_str().unwrap(), "{name}: again");
        }
    }
}

#[test]
fn labels_in_a_prompt_and_the_cast_repair_match() {
    let data = load("refpack/scene.json");
    for case in list(&data["attach"]) {
        let items = objects(&case["items"]);
        let written = attach_refmod_labels(case["prompt"].as_str().unwrap(), &items);
        assert_eq!(written, case["written"].as_str().unwrap(), "{}", case["prompt"]);
        assert_eq!(attach_refmod_labels(&written, &items), case["again"].as_str().unwrap(), "again: {}", case["prompt"]);
    }
    let pairs = |rows: &Value| -> Vec<(String, String)> { list(rows).iter().map(|r| (r["label"].as_str().unwrap().into(), r["name"].as_str().unwrap().into())).collect() };
    let (people, garments) = (pairs(&data["repair"]["people"]), pairs(&data["repair"]["garments"]));
    for case in list(&data["repair"]["shots"]) {
        assert_eq!(enforce_cast_labels(case["shot"].as_str().unwrap(), &people, &garments), case["repaired"].as_str().unwrap(), "{}", case["shot"]);
    }
}

#[test]
fn storyboard_cards_keep_the_pack_fields() {
    let data = load("refpack/scene.json");
    let cases = list(&data["card_fields"]);
    assert!(cases.len() >= 10);
    for case in cases {
        let got = refmod_card_fields(case["card"].as_object().unwrap());
        assert_eq!(Value::Object(got), case["fields"], "{}", case["card"]["refmod"]);
    }
}

#[test]
fn a_talk_and_a_dance_are_worded_as_the_pack_words_them() {
    let item = |card: &str, name: &str, category: &str, label: &str, frames: i64| {
        objects(&json!([{"card_id": card, "name": name, "category": category, "label": label, "strength": 1.0, "frames": frames,
            "wears": if card == "c1" { "" } else { "c1" }}])).remove(0)
    };
    let items = vec![
        item("c1", "Gabriel", "character", "<Picture 1>", 0),
        item("c1#a", "Mustard", "clothing", "<Picture 2>", 0),
        item("c1#b", "Teal", "clothing", "<Picture 3>", 0),
        item("c1#dance", "Dance", "motion", "<Video 1>", 107),
    ];
    let prompt = "detailed_description:\n[Shot 1] <Subject 1> wearing <Subject 2> waves.\n\n[Shot 2] At 00:03.000, <Subject 1> smiles and performs <Video 1>.\n\noverall_soundscape:\nRoom tone.";
    let text = attach_refmod_labels(prompt, &items);
    assert!(text.contains("performs <Video 1>. Later in the scene, <Picture 1> (Gabriel) wears <Picture 3> (Teal) instead.\n\noverall_soundscape:"), "{text}");
    assert!(!text.contains("wearing <Picture 3>"), "{text}");
    assert_eq!(attach_refmod_labels(&text, &items), text);
    assert!(motion_length_warnings(&items, 4.458).is_empty());
    assert_eq!(
        motion_length_warnings(&items, 9.0),
        ["Dance: the movement clip is 4.46 s and the scene is 9.00 s. A movement is copied best when the scene is as long as its clip."]
    );
    assert_eq!([1, 2, 7, 32, 37].map(video_frames), [1, 5, 22, 107, 124]);
}
