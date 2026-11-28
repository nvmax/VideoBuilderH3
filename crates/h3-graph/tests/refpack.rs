//! The RefMod rewire with RefPack references against `fixtures/refpack/graphs.json`: the pack's `apply_refmod_pipeline` run on
//! golden graphs (`tools/make_refpack_fixtures.py`).

use std::path::Path;

mod common;

use common::StubEnv;
use h3_core::refpack::{PackEntry, PackPart};
use h3_graph::chunked_pass2::apply_chunked_pass2;
use h3_graph::refmod::{apply_refmod_pipeline, RefmodEntry, PACK_LOADER_CLASS};
use serde_json::{json, Value};

fn read(relative: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(relative);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_string()
}

fn pack_of(value: &Value) -> PackEntry {
    let parts = value["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| PackPart {
            id: text(&p["id"]),
            role: text(&p["role"]),
            label: String::new(),
            description: String::new(),
            default: p["default"].as_bool().unwrap(),
            kind: text(&p["kind"]),
            count: p["count"].as_u64().unwrap() as usize,
            tokens: p["tokens"].as_i64().unwrap(),
            members: p["members"].as_array().unwrap().iter().map(|m| m.as_u64().unwrap() as usize).collect(),
            pose: false,
            frames: 0,
        })
        .collect();
    PackEntry {
        name: text(&value["name"]),
        stem: String::new(),
        pack_type: "character".into(),
        labelled: true,
        title: String::new(),
        description: String::new(),
        prompt_notes: String::new(),
        parts,
        features: vec![],
        members: 0,
        tokens: 0,
        all_tokens: 0,
    }
}

#[test]
fn rewired_pack_graphs_match_the_pack() {
    let data = read("refpack/graphs.json");
    let library: Vec<RefmodEntry> = data["library"].as_object().unwrap().values().map(|e| RefmodEntry { name: text(&e["name"]), kind: text(&e["kind"]), tokens: e["tokens"].as_i64().unwrap() }).collect();
    let packs: Vec<(String, PackEntry)> = data["packs"].as_object().unwrap().iter().map(|(name, value)| (name.clone(), pack_of(value))).collect();
    let find = |name: &str| library.iter().find(|e| e.name == name).cloned();
    let find_pack = |name: &str| packs.iter().find(|(n, _)| n == name).map(|(_, e)| e.clone());
    let (mut ok, mut refused, mut loaded_by_pack, mut windowed) = (0, 0, 0, 0);
    for case in data["cases"].as_array().unwrap() {
        let label = format!("{} / {}", case["graph"], case["payload_name"]);
        let graph = read(&format!("graphs/{}.json", case["graph"].as_str().unwrap()));
        let mut prompt = graph["result"]["prompt"].as_object().unwrap().clone();
        let payload = case["payload"].as_object().unwrap();
        match (apply_refmod_pipeline(&mut prompt, payload, &find, &find_pack), case["return"].get("error")) {
            (Ok(summary), None) => {
                // The loader's reference list is compared as text, so the JSON the node reads is spelled like the pack's.
                assert_eq!(Value::Object(prompt.clone()), case["return"]["prompt"], "{label}: graph");
                assert_eq!(summary, case["return"]["summary"], "{label}: summary");
                ok += 1;
                loaded_by_pack += usize::from(prompt.values().any(|n| n["class_type"] == PACK_LOADER_CLASS));
                if let Some(chunked) = case.get("chunked") {
                    let asked = json!({"pass2_chunking": "auto", "pass2_chunking_min_seconds": 8}).as_object().unwrap().clone();
                    let result = apply_chunked_pass2(&StubEnv { has_chunk_node: true }, &mut prompt, &asked, chunked["frames"].as_i64());
                    assert_eq!(Value::Object(prompt), chunked["prompt"], "{label}: chunked graph");
                    assert_eq!(Value::Object(result), chunked["summary"], "{label}: chunked summary");
                    windowed += 1;
                }
            }
            (Err(e), Some(error)) => {
                assert_eq!(e.to_string(), error.as_str().unwrap(), "{label}");
                refused += 1;
            }
            (got, want) => panic!("{label}: {got:?} vs {want:?}"),
        }
    }
    assert!(ok >= 80 && refused >= 30, "{ok} rewired, {refused} refused");
    assert!(loaded_by_pack >= 60 && loaded_by_pack < ok, "{loaded_by_pack} of {ok} use the pack loader");
    assert!(windowed >= 6, "only {windowed} pack graphs went through the chunked second pass");
}
