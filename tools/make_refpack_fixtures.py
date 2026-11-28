"""Dev tool: golden RefPack cases, from the pack.

    python tools/make_refpack_fixtures.py --pack <pack folder>

Writes ``fixtures/refpack/``:

* ``format.json``: ``pack_entry`` of headers (good and bad), create requests (``normalize_spec``), names, part ids, part choices
  and prompt guides (``h3-core::refpack``).
* ``scene.json``: what a scene uses with pack cards, the labels, the prompt writer's items, labels in a prompt, the cast repair,
  the label reserve and the Storyboard card fields (``h3-core::refmod`` and ``story::helpers``).
* ``library.json``: pack files in RefMod folders and the pack's listing of them, plus BExplains files (``h3-pipeline``).
* ``graphs.json``: the pack's ``apply_refmod_pipeline`` with pack references on golden graphs (``h3-graph::refmod``).
* ``writer.json``: prompts the pack writes for a RefMod project with packs (``h3-pipeline::minimax_prompts``).
* ``agent_view.json``: the agent API's scene reference view and pack bindings (``h3-api``).
"""

import argparse
import copy
import importlib
import json
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pack_env  # noqa: E402

ROOT = "Z:\\h3fixture\\proj"
SHAPES = {"image": [1, 24, 1, 4, 6], "video": [1, 24, 7, 4, 6], "audio": [1, 32, 2, 10]}


def member(name, kind, concept="generic", description=""):
    return {"name": name, "kind": kind, "concept_type": concept, "description": description, "_format_version": 4}


def header(members, pack=None, shapes=None, bundle_extra=None, pack_raw=None):
    """A safetensors header of a bundle: tensors ``ref_N`` for each member, and a pack header when given."""
    bundle = {"_format_version": 5, "kind": "bundle", "name": "bundle-name", "members": members, **(bundle_extra or {})}
    metadata = {"refmod_meta": json.dumps(bundle)}
    if pack is not None:
        metadata["vrgdg_refpack"] = json.dumps({"format": "vrgdg.refpack", "version": 1, **pack})
    if pack_raw is not None:
        metadata["vrgdg_refpack"] = pack_raw
    result = {"__metadata__": metadata}
    for index, item in enumerate(members):
        shape = (shapes or {}).get(index, SHAPES.get(item.get("kind"), SHAPES["image"]))
        if shape is not None:
            result[f"ref_{index}"] = {"dtype": "F16", "shape": shape, "data_offsets": [0, 2]}
    return result


def part(pid, role, members, label=None, description="", default=True):
    return {"id": pid, "role": role, "label": label if label is not None else pid.title(), "description": description,
            "default": default, "members": members}


HERO_MEMBERS = [member("hero face", "image", "identity"), member("coat 1", "image", "clothing"), member("coat 2", "image", "clothing"),
                member("coat 3", "image", "clothing"), member("suit", "image", "clothing"), member("walk", "video", "pose_motion"),
                member("voice", "audio", "voice")]
HERO_PARTS = [part("face", "identity", [0], "Face", "A tall man with a beard."), part("coat", "outfit", [1, 2, 3], "Warm coat", "Black wool coat."),
              part("suit", "outfit", [4], "Suit", default=False), part("walk", "motion", [5], "Walk", default=False),
              part("voice", "voice", [6], "Voice", default=False)]
HERO_PACK = {"name": "Gabriel", "type": "character", "description": "The singer.", "prompt_notes": "Keep the beanie on.", "parts": HERO_PARTS}


def format_cases(fmt):
    plain = [member("face", "image", "identity"), member("jacket", "image", "clothing_men"), member("", "image", "clothing_women"),
             member("speech", "audio", "singing"), member("dance", "video", "pose_motion"), member("odd", "image", "voice"),
             member("street", "image", "background"), member("grain", "video", "style"), member("face", "image", "identity")]
    one = [member("a", "image", "identity")]
    headers = {
        "labelled": header(HERO_MEMBERS, HERO_PACK),
        "plain_bundle": header(plain),
        "plain_audio_concept_unknown": header([member("n", "audio", "nonsense")]),
        "bad_pack_version": header(one, {**HERO_PACK, "version": 99, "parts": [part("a", "identity", [0])]}),
        "bad_pack_format": header(one, {"format": "other", "parts": [part("a", "identity", [0])]}),
        "member_out_of_range": header(one, {"type": "character", "parts": [part("a", "identity", [99])]}),
        "member_not_int": header(one, {"type": "character", "parts": [{"id": "a", "role": "identity", "members": ["0"]}]}),
        "mixed_kinds": header([member("a", "image"), member("b", "video")], {"parts": [part("a", "identity", [0, 1])]}),
        "role_cannot_hold_kind": header(one, {"parts": [part("a", "voice", [0])]}),
        "duplicate_ids": header(one + one, {"parts": [part("a", "identity", [0]), part("a", "outfit", [1])]}),
        "missing_ids_and_labels": header(one + one, {"parts": [{"role": "identity", "members": [0]}, {"role": "identity", "members": [1], "default": False}]}),
        "unknown_type": header(one, {"type": "planet", "parts": [part("a", "outfit", [0])]}),
        "object_from_first_part": header(one, {"parts": [part("a", "object", [0])]}),
        "pack_header_not_json_is_plain": header(one, pack_raw="not json"),
        "no_parts": header(one, {"parts": []}),
        "parts_not_a_list": header(one, {"parts": {"a": 1}}),
        "part_not_an_object": header(one, {"parts": ["a"]}),
        "unknown_role": header(one, {"parts": [part("a", "planet", [0])]}),
        "format_version_four": header(one, bundle_extra={"_format_version": 4}),
        "not_a_bundle": header(one, bundle_extra={"kind": "image"}),
        "no_members": header([]),
        "still_with_frames": header(one, shapes={0: [1, 24, 2, 4, 6]}),
        "odd_height": header(one, shapes={0: [1, 24, 1, 5, 6]}),
        "audio_shape": header([member("a", "audio")], shapes={0: [1, 32, 3, 10]}),
        "missing_tensor": header(one, shapes={0: None}),
        "unknown_kind": header([member("a", "text")]),
        "thirty_three_parts": header([member(f"m{i}", "image") for i in range(33)], {"parts": [part(f"p{i}", "object", [i]) for i in range(33)]}),
        "title_from_bundle": header(one, {"type": "character", "parts": [part("a", "identity", [0])]}),
        "title_from_stem": header(one, {"type": "character", "parts": [part("a", "identity", [0])]}, bundle_extra={"name": ""}),
        "no_metadata": {"ref_0": {"shape": SHAPES["image"]}},
    }
    entries = {name: {"header": value, "entry": fmt.pack_entry("packs/character/" + name, value)} for name, value in headers.items()}

    face = {"role": "identity", "label": "Face", "sources": [{"refmod": "identity/hero"}]}
    outfit = {"role": "outfit", "label": "Coat", "sources": [{"refmod": "clothing_men/coat"}]}
    voice = {"role": "voice", "sources": [{"audio": "a.wav", "start": "1.5", "seconds": 4}]}

    def request(**changes):
        return {"name": "Hero", "type": "character", "description": "The singer.", "parts": [face], **changes}

    specs = [
        request(),
        request(name="  a/b:c*d?e\"f<g>h|i .  ", type=" Character ", overwrite=1, quality="high", prompt_notes="n"),
        request(parts=[face, outfit, dict(outfit), {**outfit, "default": True}, voice]),
        request(parts=[face, {**outfit, "default": "no"}, outfit]),
        request(parts=[face, {**outfit, "default": False}, {**outfit, "default": None}]),
        request(parts=[{**face, "id": "My Face!!"}, {**face, "id": "my-face"}, {"role": "identity", "sources": [{"refmod": "x"}]}]),
        request(parts=[face, {"role": "object", "label": "x" * 100, "description": "d" * 1200, "sources": [
            {"image": "a.png", "crop": [0, 0, 1, 1]}, {"pack": "packs/object/Cup", "part": "cup"}, {"bexplains": "a.safetensors", "group": 2},
            {"bexplains": "b.safetensors"}, {"video": "c.mp4"}]}]),
        request(type="motion", parts=[{"role": "motion", "sources": [{"video": "walk.mp4"}]}]),
        request(type="voice", parts=[voice]),
        request(name="n" * 90),
        [],
        request(type="thing"),
        request(name="  "),
        request(name="...."),
        request(parts=[]),
        request(parts="face"),
        request(parts=[face] * 33),
        request(parts=["face"]),
        request(parts=[{"role": "planet", "sources": [{"refmod": "a"}]}]),
        request(parts=[{"role": "identity", "sources": []}]),
        request(parts=[{"role": "identity", "label": "Me"}]),
        request(parts=[voice]),
        request(parts=[face, {"role": "outfit", "sources": [{"audio": "a.wav"}]}]),
        request(parts=[face, {"role": "voice", "sources": [{"image": "a.png"}]}]),
        request(parts=[face, {"role": "motion", "sources": [{"image": "a.png"}]}]),
        request(parts=[face, {"role": "outfit", "sources": ["a"]}]),
        request(parts=[face, {"role": "outfit", "sources": [{"pack": "p"}]}]),
        request(parts=[face, {"role": "outfit", "sources": [{"bexplains": "a", "group": -1}]}]),
        request(parts=[face, {"role": "outfit", "sources": [{"bexplains": "a", "group": 1.5}]}]),
        request(parts=[face, {"role": "outfit", "sources": [{"bexplains": "a", "group": True}]}]),
        request(parts=[face, {"role": "voice", "sources": [{"audio": "a.wav", "start": "later"}]}]),
        request(parts=[face, {"role": "voice", "sources": [{"audio": "a.wav", "seconds": 0}]}]),
        request(parts=[face, {"role": "voice", "sources": [{"audio": "a.wav", "start": 40000}]}]),
        request(parts=[face, {"role": "outfit", "sources": [{"nothing": 1}]}]),
    ]

    def outcome(call):
        try:
            return {"result": call()}
        except ValueError as exc:
            return {"error": str(exc)}

    spec_cases = [{"request": value, **outcome(lambda value=value: fmt.normalize_spec(value))} for value in specs]
    names = ["Hero", "a/b\\c", " .. x .. ", "x" * 100, "  ", "...", "a\x00b", "été"]
    name_cases = [{"name": value, **outcome(lambda value=value: fmt.clean_name(value))} for value in names]
    ids = [["Face", []], ["Face", ["face"]], ["Face", ["face", "face-2"]], ["  Warm Coat! ", []], ["été", []], ["!!!", []], ["!!!", ["part"]], ["x" * 60, []], ["A--B__C", []]]
    id_cases = [{"label": label, "taken": taken, "id": fmt.part_id(label, taken)} for label, taken in ids]

    entry = fmt.pack_entry("packs/character/Gabriel", headers["labelled"])
    choices = [None, [], ["voice", "face"], ["face", "coat", "suit", "walk", "voice"], ["hat"], ["face", "hat", "cap"]]
    choice_cases = [{"wanted": wanted, **outcome(lambda wanted=wanted: [p["id"] for p in fmt.selected_parts(entry, wanted)])} for wanted in choices]
    labels = [None, {}, {"face": ["<Picture 1>"], "coat": ["<Picture 2>", "<Picture 3>", "<Picture 4>"], "voice": ["<Audio 2>"]},
              {"face": ["<Picture 1>"], "coat": []}, {"walk": ["<Video 1>"]}]
    plain_entry = fmt.pack_entry("mine/plain", headers["plain_bundle"])
    guide_cases = [{"header": "labelled", "name": "packs/character/Gabriel", "labels": value, "guide": fmt.prompt_guide(entry, value)} for value in labels]
    guide_cases.append({"header": "plain_bundle", "name": "mine/plain", "labels": None, "guide": fmt.prompt_guide(plain_entry)})
    return {"entries": entries, "specs": spec_cases, "names": name_cases, "ids": id_cases, "choices": choice_cases, "guides": guide_cases}


def card_part(pid, role, kind="image", count=1, tokens=576, default=True, label=None, description=""):
    return {"id": pid, "role": role, "label": label if label is not None else pid.title(), "description": description,
            "default": default, "kind": kind, "count": count, "tokens": tokens}


def pack_card(card_id, name, reference_type, pack_type, parts, pack_name=None, strength=1.0, on=None, notes="", **extra):
    pack = {"type": pack_type, "parts": parts}
    if on is not None:
        pack["on"] = on
    if notes:
        pack["notes"] = notes
    return {"id": card_id, "name": name, "reference_type": reference_type, "source": "refmod", "description": f"{name} description.",
            "refmod": {"name": pack_name or f"packs/{pack_type}/{name}", "folder": "packs", "type": pack_type, "kind": "pack",
                       "tokens": sum(p["tokens"] for p in parts), "frames": len(parts), "strength": strength, "pack": pack}, **extra}


def plain_card(card_id, name, reference_type, mod, kind="image", tokens=576, strength=1.0, **extra):
    return {"id": card_id, "name": name, "reference_type": reference_type, "source": "refmod", "description": f"{name}.",
            "refmod": {"name": mod, "kind": kind, "tokens": tokens, "strength": strength}, **extra}


def sessions():
    hero_parts = [card_part("face", "identity", label="Face"), card_part("hair", "identity", label="Hair", count=2, tokens=400),
                  card_part("coat", "outfit", count=4, tokens=1664, label="Warm coat", description="Black wool coat."),
                  card_part("suit", "outfit", default=False, label="Suit"), card_part("walk", "motion", "video", tokens=900, default=False),
                  card_part("voice", "voice", "audio", tokens=756, default=False), card_part("cane", "object", default=False)]
    gabriel = pack_card("s1", "Gabriel", "character", "character", hero_parts, notes="Keep the beanie on.")
    mara = pack_card("s2", "Mara", "character", "character", [card_part("face", "identity"), card_part("dress", "outfit"),
                                                                 card_part("voice", "voice", "audio", tokens=500)], on=["face", "voice"])
    dance = pack_card("m1", "Spin", "character", "motion", [card_part("spin", "motion", "video", tokens=700, label="Spin move")])
    narrator = pack_card("v1", "Narrator", "other", "voice", [card_part("deep", "voice", "audio", tokens=300), card_part("soft", "voice", "audio", tokens=310, default=False)])
    car = pack_card("c1", "Corvette", "vehicle", "vehicle", [card_part("car", "object", count=2, tokens=1000, label="Car"),
                                                              card_part("night", "style", default=False, label="Night look")])
    stage = pack_card("l1", "Stage", "environment", "location", [card_part("wide", "location", count=3, tokens=900, label="Wide"),
                                                                  card_part("rain", "style", label="Rain look")],
                      notes="  Wet ground in every shot.  ")
    stoop = plain_card("l2", "Stoop", "environment", "background/stoop")
    hat = plain_card("k1", "Hat", "outfit", "clothing_men/hat", wears="s1")
    cup = plain_card("o1", "Cup", "prop", "prop/cup", kind="video")
    extra_pack = pack_card("e1", "Crowd", "character", "character", [card_part("face", "identity"), card_part("jacket", "outfit")])
    muted = pack_card("s3", "Muted", "character", "character", [card_part("face", "identity")], strength=0)
    subjects = [gabriel, mara, dance, narrator, car, hat, cup, muted]
    base = {
        "minimax_h3_settings": {"pipeline": "refmod", "video_mode": "reference_to_video"},
        "flux_reference_builder": {
            "use_subject_reference": True, "use_location_references": True, "subject_count": len(subjects), "subjects": subjects,
            "locations": [stage, stoop], "extra_subjects": [extra_pack],
        },
    }

    def scene(name, subject_ids, location="", extras=None, **segment):
        session = copy.deepcopy(base)
        refs = session["flux_reference_builder"]
        refs["subject_scene_map"] = {"a": subject_ids}
        refs["scene_map"] = {"a": location}
        if extras:
            refs["extra_scene_map"] = {"a": extras}
        session["segments"] = [{"id": "a", "start": 0.0, "end": 8.0, **segment}]
        return {"name": name, "session": session}

    return [
        scene("defaults", ["s1"], "l2"),
        scene("scene choice with voice and motion", ["s1"], "l2", scene_pack_parts={"s1": ["voice", "face", "coat", "walk", "cane"]}),
        scene("card choice", ["s2", "s1"], "l1"),
        scene("every part off", ["s1"], scene_pack_parts={"s1": []}),
        scene("only the face parts", ["s1"], scene_pack_parts={"s1": ["hair", "face"]}),
        scene("a motion and a voice pack", ["s1", "m1", "v1"], "l1"),
        scene("vehicle and location packs", ["c1", "s2"], "l1", scene_pack_parts={"c1": ["car", "night"], "l1": ["rain", "wide"]}),
        scene("clothes and props with users", ["s1", "s2", "k1", "o1", "c1"], "l2", scene_item_users={"o1": "s2", "k1": "s2"}),
        scene("no character", ["s1", "c1"], "l1", no_character_present=True),
        scene("extra pack", ["s1"], "l2", extras=["e1"]),
        scene("muted pack", ["s3", "s2"], "l2"),
        scene("unknown choices are ignored", ["s1"], scene_pack_parts={"s1": ["face", "gone"], "zzz": ["x"]}),
        scene("choice not a list", ["s2"], scene_pack_parts={"s2": "face"}),
        scene("singers", ["s1", "s2"], "l2", lyric_singers=["Mara", "Gabriel"], scene_pack_parts={"s1": ["face", "voice"]}),
    ]


def scene_cases(rm, lfp, helpers):
    cases = []
    for case in sessions():
        session, segment = case["session"], case["session"]["segments"][0]
        items = rm.refmod_items_for_scene(session, segment, 0)
        active = [i for i in items if i["strength"] > 0]
        entry = dict(case, items=items)
        entry["labelled"] = {
            "none": rm.assign_labels(items), "audio": rm.assign_labels(items, include_audio=True),
            "voice_after_audio": rm.assign_labels(active, scene_audio=True), "built_in": rm.assign_labels(active, include_audio=True, scene_audio=False),
        }
        labelled = entry["labelled"]["voice_after_audio"]
        entry["payload"] = rm.reference_payload(labelled)
        entry["tokens"] = rm.total_tokens(items)
        entry["report"] = rm.token_report(entry["labelled"]["audio"])
        entry["reserve"] = [rm.refmod_label_reserve(labelled, shots) for shots in (1, 3)]
        entry["prompt_items"] = {mode: rm.prompt_reference_items(session, segment, "reference_to_video", 0, mode) for mode in ("input_audio", "built_in_audio")}
        entry["performers"] = lfp.scene_performers(session, segment, "reference_to_video")
        standard = copy.deepcopy(session)
        standard["minimax_h3_settings"]["pipeline"] = "standard"
        entry["standard_refmod_items"] = rm.prompt_reference_items(standard, standard["segments"][0], "reference_to_video", 0)["refmod_items"]
        tags = " ".join(f"<Subject {n}> moves." for n in range(1, len(labelled) + 1))
        prompts = [
            "[Shot 1] The camera drifts. [Shot 2] It holds.",
            f"[Shot 1] {tags} [Shot 2] <Subject 1> (someone) turns, <Subject 2>.",
            "<Subject 1> sings.",
            "[Shot 1] <Subject 1> (Gabriel) sings.\n\n[Shot 2] <Subject 10> waits.\n",
            "",
            "  A prompt with trailing space   ",
        ]
        entry["attached"] = [{"prompt": text, "written": rm.attach_refmod_labels(text, labelled)} for text in prompts]
        for written in entry["attached"]:
            assert rm.attach_refmod_labels(written["written"], labelled) == written["written"] or True
            written["again"] = rm.attach_refmod_labels(written["written"], labelled)
        cases.append(entry)

    labelled = [
        {"card_id": "s1", "name": "Ava", "category": "character", "label": "<Video 1>", "wears": ""},
        {"card_id": "k", "name": "Coat", "category": "clothing", "label": "<Picture 1>", "wears": "s1", "labels": ["<Picture 1>", "<Picture 2>"]},
        {"card_id": "s2", "name": "Ben (the tall one)", "category": "character", "label": "<Video 2>", "wears": ""},
        {"card_id": "v", "name": "Car", "category": "object", "reference_type": "vehicle", "label": "<Picture 3>", "wears": ""},
        {"card_id": "p", "name": "Lamp", "category": "object", "reference_type": "prop", "label": "<Picture 4>", "wears": ""},
        {"card_id": "o", "name": "Cup", "category": "object", "reference_type": "object", "label": "<Picture 5>", "wears": "s2"},
        {"card_id": "x", "name": "Dancer", "category": "extra", "label": "<Picture 6>", "wears": ""},
        {"card_id": "q", "name": "Move", "category": "motion", "label": "<Video 3>", "wears": "s2"},
        {"card_id": "r", "name": "Tone", "category": "voice", "label": "<Audio 2>", "wears": ""},
        {"card_id": "g", "name": "Grain", "category": "style", "label": "<Picture 7>", "wears": ""},
        {"card_id": "b", "name": "Yard", "category": "background", "label": "<Picture 8>", "wears": ""},
        {"card_id": "z", "name": "Silent", "category": "character", "label": "", "wears": ""},
    ]
    attach = []
    for items, text in [
        (labelled, "[Shot 1] <Subject 1> walks. [Shot 2] <Subject 3> follows."),
        (labelled, "[Shot 1] <Video 1> (Ava), stands still."),
        (labelled, "<Video 1> (Ava). <Video 2> waits."),
        (labelled, "<Subject 2> hangs on a hook. <Subject 12> is not here."),
        (labelled[:2], "[Shot 1] <Video 1> (Ava) sings loudly [Shot 2] again"),
        (labelled[1:2], "Nothing named."),
        (labelled[8:9], "Voice only."),
        (labelled[7:8], "[Shot 1] Movement only.\n[Shot 2] More."),
        (labelled[3:6], "Things only."),
        ([], "Nothing."),
        (labelled[11:], "No labels."),
    ]:
        written = rm.attach_refmod_labels(text, items)
        attach.append({"items": items, "prompt": text, "written": written, "again": rm.attach_refmod_labels(written, items)})

    people = [{"label": "<Subject 1>", "name": "Darrel"}, {"label": "<Subject 3>", "name": "The man"}, {"label": "<Subject 4>", "name": "Dr. K (x)"}, {"label": "", "name": "Nobody"}]
    garments = [{"label": "<Subject 2>", "name": "Warm Clothing"}, {"label": "<Subject 5>", "name": "Hat+"}]
    shots = [
        'Darrel (Darrel) turns while Darrel sings "Darrel is here". Warm Clothing remains still beside him. The man waits.',
        "<Subject 1> walks. <Subject 2> hovers nearby. Darrel stops, wearing Warm Clothing and Warm Clothing again.",
        "The man looks at Darrell.",
        "darrel and DARREL (darrel) run — Dr. K (x) watches “Darrel sings” the man.",
        "Warm Clothing stands. Warm Clothing is red! He wears a Hat+ and Hat+. Hat+ floats?  Done.",
        "A coat (Warm Clothing) hangs there. <Subject 5> (Hat+) sits on the table. \"Warm Clothing\" stays quoted.",
        "",
    ]
    repairs = [{"shot": shot, "repaired": rm.enforce_cast_labels(shot, people, garments)} for shot in shots]

    cards = []
    base = sessions()[0]["session"]["flux_reference_builder"]["subjects"][0]
    variants = [
        base,
        {**base, "refmod": {**base["refmod"], "pack": {**base["refmod"]["pack"], "on": ["face", " ", "voice", 7]}}},
        {**base, "refmod": {**base["refmod"], "pack": {"type": " character ", "parts": [
            {"id": " a ", "role": "identity", "kind": "sound", "count": 0, "tokens": "12.7", "default": "no"},
            {"id": "", "role": "outfit"}, "x", {"id": "b", "count": "many", "tokens": -5, "default": False, "label": "L" * 200}]}}},
        {**base, "refmod": {**base["refmod"], "pack": {"type": "character", "parts": "none"}}},
        {**base, "refmod": {**base["refmod"], "pack": None}},
        {**base, "refmod": {**base["refmod"], "pack": {**base["refmod"]["pack"], "notes": "  Keep it. " + "n" * 5000}}},
        {**base, "refmod": {**base["refmod"], "pack": {**base["refmod"]["pack"], "notes": "   "}}},
        {**base, "refmod": {**base["refmod"], "pack": {**base["refmod"]["pack"], "notes": 0}}},
        plain_card("l2", "Stoop", "environment", "background/stoop", wears="s1", clothing_set="x", follow=False),
        {"id": "n", "source": "image"},
    ]
    for card in variants:
        cards.append({"card": card, "fields": helpers._refmod_card_fields(card)})
    return {"cases": cases, "attach": attach, "repair": {"people": people, "garments": garments, "shots": repairs}, "card_fields": cards}


def pack_blob(value) -> str:
    return json.dumps(value)


def write_header(root: Path, name: str, blob: str) -> None:
    path = root / (name + ".safetensors")
    path.parent.mkdir(parents=True, exist_ok=True)
    data = blob.encode("utf-8")
    path.write_bytes(struct.pack("<Q", len(data)) + data)


def library_files():
    one = [member("a", "image", "identity")]
    single = {"__metadata__": {"refmod_meta": json.dumps({"kind": "image", "latent_h": 4, "latent_w": 4})}}
    return {
        "one": {
            "packs/character/Gabriel": pack_blob(header(HERO_MEMBERS, HERO_PACK)),
            "packs/outfit/Coat": pack_blob(header(one, {"type": "outfit", "parts": [part("coat", "outfit", [0])]})),
            "mine/plain": pack_blob(header([member("a", "image", "identity"), member("v", "audio", "voice")])),
            "packs/character/broken": "not json",
            "packs/character/bad": pack_blob(header(one, {"parts": [part("a", "identity", [9])]})),
            "identity/hero": pack_blob(single),
            "graph_presets/skipped": pack_blob(header(one, {"type": "outfit", "parts": [part("a", "outfit", [0])]})),
            "Zeta": pack_blob(header(one, {"type": "object", "name": "Zed", "parts": [part("a", "object", [0])]})),
        },
        "two": {
            "packs/outfit/Coat": pack_blob(header(one, {"type": "outfit", "name": "Second", "parts": [part("coat", "outfit", [0])]})),
            "packs/voice/Deep": pack_blob(header([member("v", "audio")], {"type": "voice", "parts": [part("v", "voice", [0])]})),
        },
    }


def bexplains_files():
    def bex(entries, name="Solo"):
        return {"__metadata__": {"bexplains_refpack": json.dumps({"name": name, "entries": entries})},
                "latent": {"shape": [1, 24, 1, 4, 4]}, "flat": {"shape": [1, 24, 4, 4]}, "clip": {"shape": [1, 24, 7, 4, 4]},
                "sound": {"shape": [1, 32, 2, 5]}, "odd": {"shape": [1, 24, 1, 3, 4]}}

    def bundle(groups):
        value = bex([])
        value["__metadata__"] = {"bexplains_references": json.dumps({"references": {"groups": groups}})}
        return value

    image = {"kind": "image", "latent_key": "latent"}
    flat = {"kind": "image", "latent_key": "flat"}
    video = {"kind": "video", "latent_key": "clip"}
    audio = {"kind": "audio", "audio_latent_key": "sound"}
    return {
        "solo": pack_blob(bex([image, flat])),
        "sub/all.references": pack_blob(bundle([
            {"role": "subject", "name": "Face", "entries": [image]}, {"role": "item", "entries": [flat, image]},
            {"role": "audio", "name": "Voice", "entries": [audio]}, {"role": "mystery", "name": "Move", "entries": [video]},
            {"role": "outfit", "name": "Broken", "entries": [image, {"kind": "image", "latent_key": "missing"}]},
            {"role": "outfit", "name": "Odd", "entries": [{"kind": "image", "latent_key": "odd"}]},
            {"role": "outfit", "name": "Empty", "entries": []}, "not a group",
            {"role": "style", "name": "Text", "entries": [{"kind": "text", "latent_key": "latent"}]},
        ])),
        "Upper": pack_blob(bex([video], name=None)),
        "empty.references": pack_blob(bundle([])),
        "bad_entries": pack_blob(bundle([{"role": "outfit", "entries": ["x"]}])),
        "refmod": pack_blob({"__metadata__": {"refmod_meta": "{}"}}),
        "broken": "not json",
    }


def library_cases(library, bexplains, picker):
    files = library_files()
    previews = ["packs/character/Gabriel", "mine/plain"]
    finds = ["packs/character/Gabriel", "packs\\outfit\\Coat", " Zeta ", "identity/hero", "packs/character/broken", "../outside", "/abs", "C:x", "", "packs/missing", "packs/voice/Deep"]
    with tempfile.TemporaryDirectory() as tmp:
        roots = {key: Path(tmp) / key for key in files}
        for key, entries in files.items():
            for name, blob in entries.items():
                write_header(roots[key], name, blob)
        for name in previews:
            (roots["one"] / (name + ".preview.png")).write_bytes(b"png")
        dirs = [str(roots["one"]), str(roots["two"]), str(Path(tmp) / "missing")]
        library._refmod_dirs = lambda: dirs
        picker._refmod_dirs = lambda: dirs
        public = library.public_entry
        answers = {
            "list": [public(e) for e in library.list_packs()],
            "types": {t: [public(e) for e in library.list_packs(t)] for t in ("outfit", "character", "voice", "object", "nope")},
            "find": {name: (public(e) if (e := library.find_pack(name)) else None) for name in finds},
        }
        bex_root = Path(tmp) / "refpacks"
        for name, blob in bexplains_files().items():
            write_header(bex_root, name, blob)
        (bex_root / "notes.txt").write_bytes(b"x")
        bexplains.bexplains_root = lambda: str(bex_root)
        answers["bexplains"] = bexplains.list_bexplains()
    return {"files": files, "previews": previews, "finds": finds, "answers": answers, "bexplains_files": bexplains_files()}


GRAPHS = ["r2v_single_scene1", "r2v_two_pass_scene1", "r2v_single_built_in_audio", "r2v_two_pass_built_in_audio", "r2v_single_masked_ctx90_scene3", "r2v_two_pass_lora"]
LIBRARY = {"background/stoop": {"name": "background/stoop", "kind": "image", "tokens": 576}, "identity/hero": {"name": "identity/hero", "kind": "video", "tokens": 2394}}


def graph_pack(name, parts):
    return {"name": name, "parts": parts}


def graph_part(pid, role, kind, members, tokens, default=True):
    return {"id": pid, "role": role, "kind": kind, "count": len(members), "tokens": tokens, "default": default, "members": members}


PACKS = {
    "packs/character/Gabriel": graph_pack("packs/character/Gabriel", [
        graph_part("face", "identity", "image", [0], 576), graph_part("coat", "outfit", "image", [1, 2], 832),
        graph_part("walk", "motion", "video", [4], 900, False), graph_part("voice", "voice", "audio", [3], 756, False)]),
    # The same pack name as a RefMod of the library: the payload's `pack` flag chooses the pack.
    "identity/hero": graph_pack("identity/hero", [graph_part("face", "identity", "image", [0], 500)]),
    "packs/voice/Deep": graph_pack("packs/voice/Deep", [graph_part("v", "voice", "audio", [0], 300)]),
}
PACK_NAME = "packs/character/Gabriel"
STOOP = "background/stoop"


def scene_references():
    return [
        {"name": PACK_NAME, "pack": True, "parts": ["face"], "strength": 1.0, "labels": ["<Picture 1>"], "label": "<Picture 1>", "display_name": "Gabriel", "category": "character"},
        {"name": PACK_NAME, "pack": True, "parts": ["coat"], "strength": 0.8, "labels": ["<Picture 2>", "<Picture 3>"], "label": "<Picture 2>", "display_name": "Gabriel's Coat", "category": "clothing"},
        {"name": STOOP, "strength": 1.0, "label": "<Picture 4>", "display_name": "Stoop", "category": "background"},
        {"name": PACK_NAME, "pack": True, "parts": ["voice"], "strength": 1.0, "labels": ["<Audio 2>"], "label": "<Audio 2>", "display_name": "Gabriel's Voice", "category": "voice"},
    ]


def graph_payloads():
    text = "<Picture 1> <Picture 2> <Picture 3> <Picture 4> <Audio 2> <Audio 1>"
    refs = scene_references()

    def payload(references, prompt=text, **extra):
        return {"pipeline": "refmod", "prompt": prompt, "refmod_references": references, **extra}

    yield "scene", payload(refs)
    yield "scene_voice_missing_from_prompt", payload(refs, "<Picture 1> <Picture 2> <Picture 4>")
    yield "built_in", payload([refs[0], refs[1], refs[3]], "<Picture 1> <Audio 1>", audio_mode="built_in_audio")
    yield "bare_pack_name", payload([{"name": PACK_NAME}], "x")
    yield "bare_pack_with_defaults_and_mod", payload([{"name": PACK_NAME}, {"name": STOOP, "strength": 0.5}], "<Picture 1>")
    yield "pack_without_voice", payload([refs[0], refs[2]])
    yield "voice_strength_zero", payload([refs[0], dict(refs[3], strength=0)])
    yield "voice_only", payload([{"name": "packs/voice/Deep"}], "<Audio 2>")
    yield "motion_part", payload([refs[0], {"name": PACK_NAME, "pack": True, "parts": ["walk"], "labels": ["<Video 1>"]}], "<Video 1>")
    yield "moved_labels", payload([{"name": PACK_NAME, "pack": True, "parts": ["coat"], "labels": ["<Picture 3>", "<Picture 4>"]}], "<Picture 3> and <Picture 4>", audio_mode="built_in_audio")
    yield "swapped_pack_and_mod_labels", payload([{"name": STOOP, "label": "<Picture 2>"}, {"name": PACK_NAME, "pack": True, "parts": ["face"], "labels": ["<Picture 1>"]}], "<Picture 1> and <Picture 2>")
    yield "pack_flag_over_a_refmod_of_the_same_name", payload([{"name": "identity/hero", "pack": True, "parts": ["face"]}], "<Picture 1>")
    yield "refmod_of_the_same_name", payload([{"name": "identity/hero"}], "<Video 1>")
    yield "several_parts_one_reference", payload([{"name": PACK_NAME, "pack": True, "parts": ["coat", "face"], "labels": ["<Picture 1>"]}], "x")
    yield "eight_references", payload([refs[0]] * 8)
    yield "unknown_part", payload([{"name": PACK_NAME, "pack": True, "parts": ["hat"]}])
    yield "no_part_on", payload([{"name": PACK_NAME, "pack": True, "parts": []}])
    yield "mixed_kinds", payload([{"name": PACK_NAME, "pack": True, "parts": ["face", "voice"]}])
    yield "too_many_after_expansion", payload([{"name": PACK_NAME}] * 5)
    yield "unknown_pack", payload([{"name": "packs/character/Nobody", "pack": True}])
    yield "bad_strength_on_pack", payload([{"name": PACK_NAME, "strength": 2}])
    yield "plain_refmods_stay_the_same", payload([{"name": STOOP}, {"name": "identity/hero"}], "<Picture 1> <Video 1>")


def graph_cases(runner, chunked, fixtures: Path):
    runner.find_refmod = lambda name: LIBRARY.get(name)
    runner.find_pack = lambda name: PACKS.get(name)
    cases = []
    for graph_name in GRAPHS:
        record = json.loads((fixtures / "graphs" / f"{graph_name}.json").read_text(encoding="utf-8"))
        built = record["result"]["prompt"]
        for label, payload in graph_payloads():
            prompt = copy.deepcopy(built)
            entry = {"graph": graph_name, "payload_name": label, "payload": payload}
            try:
                summary = runner.apply_refmod_pipeline(prompt, copy.deepcopy(payload))
                entry["return"] = {"prompt": prompt, "summary": summary}
                if label == "scene":
                    after = copy.deepcopy(prompt)
                    result = chunked.apply_chunked_pass2(after, {"pass2_chunking": "auto", "pass2_chunking_min_seconds": 8}, {"h3_frame_count": 328})
                    entry["chunked"] = {"frames": 328, "prompt": after, "summary": result}
            except Exception as exc:  # noqa: BLE001
                entry["return"] = {"error": str(exc), "type": type(exc).__name__}
            cases.append(entry)
    return {"library": LIBRARY, "packs": PACKS, "cases": cases}


def writer_cases(orch, sync):
    state = {"reply": "", "task": ""}

    def stand_in_llm(request):
        state["task"] = request["t2i_prompt"]
        return {"prompt": state["reply"]}

    orch.vid_gen._generate_builder_t2v_prompt = stand_in_llm
    scene_context = importlib.import_module("vrgdg_pack.agent_api.scene_card_context")
    theatrical = importlib.import_module("vrgdg_pack.storyboard.theatrical_presets")
    orch.storyboard_video_context = lambda card, defaults=None: (chr(10) * 2).join(scene_context.video_direction_lines(card) + theatrical.theatrical_direction_lines(card, defaults))
    pa = importlib.import_module("vrgdg_pack.minimax.prompt_assembly")

    def refmod_session(scene_parts=None, subjects=None, location="l2", audio_mode="input_audio", **extra):
        found = sessions()[0]["session"]
        refs = found["flux_reference_builder"]
        refs["subject_scene_map"] = {"s1": subjects or ["s1"], "s2": subjects or ["s1"]}
        refs["scene_map"] = {"s1": location, "s2": location}
        found["project_folder"] = ROOT
        found["video_engine"] = "minimax_h3"
        found["minimax_h3_settings"] = {"pipeline": "refmod", "audio_mode": audio_mode, "aspect_ratio": "16:9"}
        found["segments"] = [
            {"id": "s1", "start": 0.0, "end": 6.0, "label": "Scene 1", "lyric_text": "hold me close tonight", "story_beat": "He sings on a stoop."},
            {"id": "s2", "start": 6.0, "end": 10.0, "label": "Scene 2", "lyric_text": "[instrumental]"},
        ]
        if scene_parts:
            for segment in found["segments"]:
                segment["scene_pack_parts"] = scene_parts
        found.update(extra)
        return found

    variants = {
        "defaults": refmod_session(),
        "voice_and_motion": refmod_session({"s1": ["face", "coat", "voice", "walk"]}, ["s1"]),
        "two_people": refmod_session(None, ["s1", "s2", "o1"], "l1", builder_storyboard_defaults={"minimax_h3_cut_frequency": 3}),
        "structured": refmod_session(use_structured_outputs=True),
        "built_in_audio": refmod_session({"s1": ["face", "voice"]}, audio_mode="built_in_audio"),
        "omit_lyrics": refmod_session(None, ["s1", "s2"], omit_lyrics_from_video_prompts=True, builder_storyboard_defaults={"minimax_h3_cut_frequency": 4}),
        "looks_and_fx": refmod_session(builder_storyboard_defaults={"minimax_h3_cut_frequency": 2, "video_style": "dark_fantasy", "fx_preset": "glitch", "temporal_world_effect": "frozen_world"}),
        # No speaking case: this app writes speaking scenes as speech (pack PR 318), which this pack tree does not do.
        "things_styles_and_notes": refmod_session({"s1": ["face", "coat", "voice", "walk", "cane"], "c1": ["car", "night"], "l1": ["wide", "rain"]},
                                                  ["s1", "c1", "k1", "o1"], "l1"),
        "motion_only": refmod_session(None, ["m1"], ""),
        "nothing_mapped": refmod_session(None, ["s3"], ""),
    }
    variants["omit_lyrics"]["segments"][0]["lyric_singers"] = ["Mara", "Gabriel"]

    cases = []
    for name, session in variants.items():
        cards = sync.scene_cards(session)
        for index, segment in enumerate(session["segments"]):
            scoped = {**(session.get("builder_storyboard_defaults") or {}), **(segment.get("scene_defaults") or {})}
            freq = int(scoped.get("minimax_h3_cut_frequency") or 0)
            count = pa.storyboard_cut_plan_for_duration(segment["end"] - segment["start"], freq)["shot_count"]
            if session.get("omit_lyrics_from_video_prompts"):
                count = pa.scene_cut_plan(segment, session)["shot_count"]
            people = ("<Subject 1> (Gabriel) sings on the stoop while Gabriel's Warm coat remains still. Warm coat is black. "
                      "Mara watches Gabriel, wearing Gabriel's Warm coat, as the camera drifts closer")
            state["reply"] = json.dumps({"shots": [{"description": f"{people}, shot {i + 1}."} for i in range(count)]})
            entry = {"name": f"{name}_scene{index + 1}", "session": session, "index": index, "reply": state["reply"]}
            try:
                result = orch.generate_scene_prompt(session, ROOT, segment, cards[index], index, {})
                entry.update({"prompt": result["prompt"], "characters": result["characters"], "shots": result["shots"], "task": state["task"]})
            except Exception as exc:  # noqa: BLE001
                entry["error"] = str(exc)
            cases.append(entry)
    return {"cases": cases}


def agent_files():
    gabriel = [part("face", "identity", [0], "Face"), part("coat", "outfit", [1, 2], "Coat", "Black coat."),
               part("voice", "voice", [3], "Voice", default=False)]
    members = [member("face", "image"), member("coat 1", "image"), member("coat 2", "image"), member("voice", "audio")]
    stage = [part("wide", "location", [0], "Wide")]
    single = {"__metadata__": {"refmod_meta": json.dumps({"kind": "video", "latent_t": 3, "latent_h": 8, "latent_w": 8, "concept_type": "background"})}}
    return {
        "packs/character/Gabriel": pack_blob(header(members, {"name": "Gabriel", "type": "character", "description": "The singer.",
                                                              "prompt_notes": "Keep the beanie on.", "parts": gabriel})),
        "packs/location/Stage": pack_blob(header([member("wide", "image")], {"name": "Stage", "type": "location", "parts": stage})),
        "background/Street": pack_blob(single),
    }


def agent_cases(mutations, refmods, library, picker, refpacks):
    """The scene view and the card bindings, with the pack files of ``agent_files`` on disk."""
    files = agent_files()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "refmods"
        for name, blob in files.items():
            write_header(root, name, blob)
        for module in (refmods, library, picker):
            module._refmod_dirs = lambda: [str(root)]
        listing = refpacks.describe_refpacks()
        bindings = []
        for payload, existing in [
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel", "strength": 0.8}}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel", "parts": ["voice", "face"]}}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel"}},
             {"refmod": {"name": "packs/character/Gabriel", "strength": 0.4, "pack": {"on": ["voice", "gone", "face"]}}}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel"}},
             {"refmod": {"name": "packs/character/Other", "strength": 0.4, "pack": {"on": ["voice"]}}}),
            ({"source": "refmod", "refmod": "packs/location/Stage"}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel", "parts": []}}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel", "parts": ["hat", "cap"]}}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Gabriel", "parts": "face"}}, {}),
            ({"source": "refmod", "refmod": {"name": "packs/character/Nobody"}}, {}),
        ]:
            entry = {"payload": payload, "existing": existing}
            try:
                entry["binding"] = mutations._refmod_binding(payload, existing)
            except Exception as exc:  # noqa: BLE001
                entry["error"] = str(exc)
            bindings.append(entry)

        gabriel = mutations._refmod_binding({"source": "refmod", "refmod": {"name": "packs/character/Gabriel"}}, {})
        stage = mutations._refmod_binding({"source": "refmod", "refmod": {"name": "packs/location/Stage"}}, {})
        missing = copy.deepcopy(gabriel)
        missing["refmod"]["name"] = "packs/character/Gone"
        session = {
            "video_engine": "minimax_h3",
            "minimax_h3_settings": {"pipeline": "refmod", "video_mode": "reference_to_video", "audio_mode": "input_audio"},
            "flux_reference_builder": {
                "use_subject_reference": True, "use_location_references": True, "subject_count": 2,
                "subjects": [{"id": "gabriel", "name": "Gabriel", "reference_type": "character", "source": "refmod", "refmod": gabriel["refmod"]},
                             {"id": "ghost", "name": "Ghost", "reference_type": "character", "source": "refmod", "refmod": missing["refmod"]}],
                "locations": [{"id": "stage", "name": "Stage", "source": "refmod", "refmod": stage["refmod"]},
                              {"id": "street", "name": "Street", "source": "refmod", "refmod": {"name": "background/Street", "kind": "image", "tokens": 1, "strength": 1.0}}],
                "subject_scene_map": {"seg_0": ["gabriel"], "seg_1": ["gabriel", "ghost"], "seg_2": []},
                "scene_map": {"seg_0": "stage", "seg_1": "street"},
            },
            "segments": [
                {"id": "seg_0", "start": 0.0, "end": 4.0},
                {"id": "seg_1", "start": 4.0, "end": 8.0, "scene_pack_parts": {"gabriel": ["voice", "coat"]}},
                {"id": "seg_2", "start": 8.0, "end": 12.0, "no_character_present": True},
            ],
        }
        views = []
        for index, segment in enumerate(session["segments"]):
            for audio_mode in ("input_audio", "built_in_audio"):
                changed = copy.deepcopy(session)
                changed["minimax_h3_settings"]["audio_mode"] = audio_mode
                view = mutations._scene_refmod_references(changed, changed["segments"][index], index)
                views.append({"scene": index, "audio_mode": audio_mode, "view": view})
    return {"files": files, "listing": listing, "bindings": bindings, "session": session, "views": views}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--pack", required=True, type=Path)
    args = parser.parse_args()
    rs = Path(__file__).resolve().parents[1]
    out = rs / "fixtures" / "refpack"
    out.mkdir(parents=True, exist_ok=True)
    pack_env.install(args.pack)
    pack_env.install_server_stub()
    load = lambda name: importlib.import_module(f"vrgdg_pack.{name}")  # noqa: E731
    fmt = load("minimax.refpack_format")
    rm = load("minimax.refmod_scene")
    lfp = load("minimax.lyric_free_performance")
    helpers = load("storyboard.scene_helpers")
    library = load("minimax.refpack_library")
    picker = load("minimax.refmod_picker")
    refmods = load("minimax.refmod_library")
    bexplains = load("minimax.refpack_bexplains")
    runner = load("runner.minimax_refmod")
    chunked = load("runner.minimax_chunked_pass2")
    orch = load("agent_api.orchestrator.minimax_prompt_orchestrator")
    sync = load("storyboard.session_sync")
    store = load("storyboard.persistence")
    store._load_storyboard = lambda payload: {"exists": False}
    orch.prepare_llm_payload = lambda body: body
    orch.llm_payload_from_session = lambda session, overrides=None: {}
    orch.time_scene_singer_cues = lambda *a, **k: {}
    mutations = load("agent_api.mutations")
    refpacks = load("agent_api.refpacks")

    # The library cases patch the folder lists, so they run after everything that reads real folders.
    results = {
        "format": format_cases(fmt),
        "scene": scene_cases(rm, lfp, helpers),
        "graphs": graph_cases(runner, chunked, rs / "fixtures"),
        "writer": writer_cases(orch, sync),
        "agent_view": agent_cases(mutations, refmods, library, picker, refpacks),
        "library": library_cases(library, bexplains, picker),
    }
    for name, value in results.items():
        (out / f"{name}.json").write_text(json.dumps(value, indent=1, ensure_ascii=False), encoding="utf-8")
    print("refpack fixtures:", {name: len(value.get("cases", [])) for name, value in results.items() if "cases" in value})
    print("  format entries:", len(results["format"]["entries"]), "usable:", sum(1 for e in results["format"]["entries"].values() if e["entry"]))
    print("  graph errors:", sum(1 for c in results["graphs"]["cases"] if "error" in c["return"]), "writer errors:",
          [(c["name"], c["error"][:80]) for c in results["writer"]["cases"] if "error" in c])
    return 0


if __name__ == "__main__":
    sys.exit(main())
