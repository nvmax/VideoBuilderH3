//! What the prompt writer is told about each kind of reference, against the cases the pack shares between its Python and its
//! Builder (`fixtures/cases/reference_prompting_cases.json`).

mod common;

use common::load;
use h3_core::prompt::frame::reference_labels;
use h3_core::prompt::reference_prompting::{pack_block, role_guide, subject_labels_line, wardrobe_block, writer_blocks, ROLE_GUIDE};
use h3_core::prompt::task::{build_shot_task, ShotTaskArgs};
use h3_core::pyval::Obj;
use h3_core::refpack::ROLES;
use serde_json::{json, Value};

fn objects(v: &Value) -> Vec<Obj> {
    v.as_array().map(|a| a.iter().map(|i| i.as_object().cloned().unwrap_or_default()).collect()).unwrap_or_default()
}

/// Scene items as the prompt writer passes them to `reference_labels`.
fn scene_items(entries: &[(&str, &str)]) -> Vec<Obj> {
    let rows: Vec<Value> = entries
        .iter()
        .map(|(name, category)| json!({"kind": if *category == "background" { "location" } else { "subject" }, "label": name, "name": name, "refmod": {"category": category}}))
        .collect();
    objects(&Value::Array(rows))
}

#[test]
fn the_shared_writer_rule_cases_match() {
    let cases = load("cases/reference_prompting_cases.json");
    let cases = cases.as_array().unwrap();
    assert!(cases.len() >= 3);
    for case in cases {
        let items = objects(&case["items"]);
        let blocks = writer_blocks(&items, case["scene_audio"].as_bool().unwrap());
        assert_eq!(json!(blocks), case["expected"], "{}", case["name"]);
    }
}

#[test]
fn every_part_role_has_advice_and_an_example() {
    let roles: Vec<&str> = ROLE_GUIDE.iter().map(|(role, ..)| *role).collect();
    assert_eq!(roles, ROLES);
    for role in ROLES {
        assert!(role_guide(role).is_some_and(|(advice, example)| !advice.is_empty() && example.starts_with(['<', 'T'])), "{role}");
    }
    assert_eq!(role_guide("planet"), None);
}

#[test]
fn a_scene_with_nothing_to_say_has_no_blocks() {
    assert_eq!(wardrobe_block(&[], &[]), "");
    assert_eq!(pack_block(&[], true), "");
    assert!(writer_blocks(&[], true).is_empty());
    // Without anybody in the scene the wardrobe names "the main character", and movement is "the performer"'s.
    let coat = objects(&json!([{"label": "<Subject 1>", "name": "", "kind": "clothing"}]));
    assert!(wardrobe_block(&coat, &[]).ends_with("- <Subject 1> (reference) is clothing worn by the main character: write the main character wearing it in every shot where the main character appears."));
    let walk = objects(&json!([{"name": "Walk", "category": "motion", "label": "<Video 1>"}]));
    assert!(pack_block(&walk, false).contains("write once that the performer performs the movement shown in <Video 1>."));
}

#[test]
fn clothing_things_and_styles_are_not_people() {
    let items = scene_items(&[("Mara", "character"), ("Coat", "clothing"), ("Keys", "object"), ("Noir", "style"), ("Roof", "background")]);
    let kinds: Vec<String> = reference_labels(&items).into_iter().map(|l| l.kind).collect();
    assert_eq!(kinds, ["subject", "clothing", "object", "style", "location"]);
    // Reference images of the standard pipeline are unchanged.
    let plain = objects(&json!([{"kind": "subject", "name": "Mara"}, {"kind": "location", "name": "Roof"}]));
    let kinds: Vec<String> = reference_labels(&plain).into_iter().map(|l| l.kind).collect();
    assert_eq!(kinds, ["subject", "location"]);
}

fn task(reference_blocks: Option<Vec<String>>) -> String {
    build_shot_task(&ShotTaskArgs {
        mode_label: "Reference to Video".into(),
        duration: 5.0,
        aspect_ratio: "16:9".into(),
        audio_mode: "input_audio".into(),
        cut_plan: json!({"cut_times_seconds": [], "exact_duration_seconds": 5.0, "continuous": true}).as_object().cloned().unwrap(),
        style: "cinematic".into(),
        labels: reference_labels(&scene_items(&[("Mara", "character"), ("Coat", "clothing")])),
        camera_speed: 4.0,
        character_speed: 4.0,
        lyric_text: "hold the line".into(),
        reference_blocks,
        ..ShotTaskArgs::default()
    })
}

#[test]
fn a_refmod_task_casts_only_people_and_gives_only_subject_labels() {
    let written = task(Some(vec!["WARDROBE rules here".into(), String::new()]));
    let cast = written.split("CAST FOR THIS SCENE").nth(1).and_then(|rest| rest.split("ONLY THESE PEOPLE APPEAR").next()).unwrap();
    assert!(cast.contains("<Subject 1> (Mara): SINGS") && !cast.contains("<Subject 2>"), "{cast}");
    // The blocks follow the cast and come before the speeds.
    assert!(written.contains("crowd appears in any shot.\n\nWARDROBE rules here\n\nCamera speed: 4/10."), "{written}");
    let line = subject_labels_line(&["<Subject 1>".into(), "<Subject 2>".into()]);
    assert!(line.starts_with("Available reference labels: <Subject 1>, <Subject 2>. Never write <Picture n>"), "{line}");
    assert!(written.contains(&line) && !written.contains("Renderer picture assignments") && !written.contains("Available renderer reference labels"), "{written}");
    // A RefMod scene with nothing to explain still lists only its subject labels.
    let plain = task(Some(Vec::new()));
    assert!(plain.contains(&line) && !plain.contains("Renderer picture assignments"), "{plain}");
}

#[test]
fn a_standard_task_still_lists_its_pictures() {
    let written = task(None);
    assert!(written.contains("Available renderer reference labels: <Picture 1>, <Picture 2>."), "{written}");
    assert!(written.contains("Renderer picture assignments for planning only:\n<Picture 1>: <Subject 1> (Mara), subject reference.\n<Picture 2>: <Subject 2> (Coat), clothing reference."), "{written}");
}
