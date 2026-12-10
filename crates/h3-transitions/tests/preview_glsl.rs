//! The app's preview compiles every transition, effect and filter as GLSL ES 3.00 in the page's
//! WebGL2 (ANGLE — the same frontend WebView2 uses), while the other tests only translate the
//! final render's GLSL 450 through naga. The two dialects disagree: ESSL 3.00 reserves words that
//! desktop GLSL accepts as identifiers, and ANGLE reserves a few more, so a source can translate
//! to WGSL and still fail to compile in the preview — which is how the effect lane showed a batch
//! of red tiles when a particle template named a variable `active`. This test scans every source
//! the preview compiles for those words. The rejected set was verified empirically against
//! headless Edge's WebGL2 compiler (a `float <word>;` probe per candidate).

use h3_transitions::{custom, looks, Kind};

/// Words ANGLE's ES 3.00 compiler rejects as identifiers: the ESSL 3.00 keywords reserved for
/// future use, plus the desktop-legal words ANGLE reserves (`active` and friends).
const RESERVED: &[&str] = &[
    "asm", "class", "union", "enum", "typedef", "template", "this", "packed", "resource", "goto",
    "noinline", "volatile", "public", "static", "extern", "external", "interface", "long",
    "short", "double", "half", "fixed", "unsigned", "superp", "input", "output", "hvec2",
    "hvec3", "hvec4", "dvec", "fvec", "sampler3DRect", "cast", "namespace", "using", "active",
    "sample", "filter", "patch", "subroutine",
];

/// The identifiers of a GLSL source, with `//` and `/* */` comments stripped.
fn identifiers(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut in_line, mut in_block) = (0, false, false);
    while i < bytes.len() {
        let c = bytes[i];
        if in_line {
            if c == b'\n' {
                in_line = false;
            }
            i += 1;
            continue;
        }
        if in_block {
            if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                in_block = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if c == b'/' {
            if bytes.get(i + 1) == Some(&b'/') {
                in_line = true;
                i += 2;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'*') {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(source[start..i].to_string());
            continue;
        }
        i += 1;
    }
    out
}

/// The reserved words one source uses, as problem messages.
fn reserved_uses(id: &str, source: &str) -> Vec<String> {
    identifiers(source)
        .into_iter()
        .filter(|word| RESERVED.contains(&word.as_str()))
        .map(|word| format!("{id}: uses the reserved word `{word}`"))
        .collect()
}

#[test]
fn nothing_the_preview_compiles_uses_a_reserved_word() {
    let mut problems: Vec<String> = Vec::new();
    let mut checked = 0;
    for result in custom::try_entries() {
        match result {
            Ok(entry) => {
                problems.extend(reserved_uses(&entry.id, &entry.glsl3));
                checked += 1;
            }
            Err(error) => problems.push(error),
        }
    }
    for kind in [Kind::Effect, Kind::Filter] {
        for result in looks::try_entries(kind) {
            match result {
                Ok(entry) => {
                    problems.extend(reserved_uses(&entry.id, &entry.glsl3));
                    checked += 1;
                }
                Err(error) => problems.push(error),
            }
        }
    }
    assert!(checked >= 280, "only {checked} sources checked");
    assert!(problems.is_empty(), "the preview would reject these:\n{}", problems.join("\n"));
}