# Mojo shader tooling

`generate.mojo` generates the app's own transitions — `crates/h3-transitions/transitions/*.glsl`
— in the gl-transitions style the builder's `custom.rs` parser expects (header comments,
`// @param` + `uniform` lines, a `vec4 transition(vec2 uv)` entry point). The generated
files are marked "do not edit by hand": change a shader by editing the spec in
`generate.mojo` and regenerating, so every file stays consistent.

## Why Mojo runs in WSL

Mojo 1.2 ships wheels for macOS (arm64) and Linux (x86-64/aarch64) only — no native
Windows build. The repo lives on Windows, so the generator runs through WSL with the
repo mounted at `/mnt/c`:

```bash
# one-time setup (inside WSL Ubuntu-24.04):
python3 -m venv ~/mojo-venv
~/mojo-venv/bin/pip install mojo

# regenerate (from Windows or WSL):
bash tools/mojo/shaders/run.sh
```

## What the generator does

- Each transition is a spec: header, parameter declarations, optional shared GLSL
  helper snippets (`h_eases`, `h_split3`, `h_slices` — prefixed `h_` so they can never
  collide with `prelude.glsl` names), and the body.
- `assemble()` emits the file and `validate()` checks brace balance, the entry point,
  and that every `uniform` sits directly under its `@param` comment.
- Bodies must stay valid in both GLSL ES 3.00 (WebGL preview) and GLSL 450 → WGSL via
  naga (final render): constant loop bounds, no ES-only syntax, and only the prelude
  helpers (`PI`, `ease`, `pcg`, `hash11`, `hash21`, `vnoise`, `rot2`, `fold`, `inside`,
  `zoomFrom`, `zoomTo`, `whip`) plus `getFromColor`/`getToColor`/`progress`/`ratio`.
- Endpoints matter: `cargo test -p h3-transitions` renders every transition at
  progress 0 and 1 and requires an exact match with the `from`/`to` pictures
  (tolerance 0.06 mean difference). Gate any time-varying effect by `sin(PI * progress)`
  or blend it out near the ends.

## After regenerating

```bash
cargo test -p h3-transitions          # must pass
H3_SHEET_DIR=<folder> cargo test -p h3-transitions --release -- --ignored contact_sheet   # visual check
```