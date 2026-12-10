# =============================================================================
# H3 Studio — CapCut-style transition shader generator (Mojo)
#
# Generates the app's own transition shaders (gl-transitions style) for the
# h3-transitions crate. Each transition is a spec: a header, a list of
# parameter declarations, a set of shared GLSL helpers and the body of
# `vec4 transition(vec2 uv)`. The helpers are composable snippets — easing
# curves, RGB-split sampling, slice displacement — assembled per transition,
# so the same technique never drifts between files.
#
# The generated files must satisfy crates/h3-transitions/src/custom.rs:
#   - header comments (Author / License / Description / Tags), Tags include
#     "original";
#   - `// @param <desc>` directly above every `uniform <ty> <name>; // = <default> (<min> .. <max>)`;
#   - a `vec4 transition(vec2 uv)` that only calls getFromColor, getToColor,
#     progress, ratio and the prelude.glsl helpers (PI, ease, pcg, hash11,
#     hash21, vnoise, rot2, fold, inside, zoomFrom, zoomTo, whip);
#   - valid in GLSL ES 3.00 (WebGL preview) and GLSL 450 (naga -> WGSL final
#     render), so loops need constant bounds and no ES-only syntax.
#
# Run from the repo root (Mojo lives in WSL, the repo is on Windows):
#   wsl -d Ubuntu-24.04 -- bash -lc \
#     "cd /mnt/c/Users/NVMax/Desktop/VideoBuilderH3 && ~/mojo-venv/bin/mojo run tools/mojo/shaders/generate.mojo"
# See run.sh for the wrapper.
# =============================================================================


# -----------------------------------------------------------------------------
# Parameter lines and shared GLSL helper snippets (h_ prefix: never collides
# with prelude.glsl names)
# -----------------------------------------------------------------------------

def param_line(name: String, ty: String, default: String, minimum: String, maximum: String, desc: String) -> String:
    return "// @param " + desc + "\n" \
        + "uniform " + ty + " " + name + "; // = " + default + " (" + minimum + " .. " + maximum + ")\n"


# Extra easing curves CapCut's motion design leans on: overshoot ("back") and
# a hard quintic in-out for slams.
def h_eases() -> String:
    return """float h_back_out(float t) {
  float c = 1.70158;
  float u = t - 1.0;
  return 1.0 + (c + 1.0) * u * u * u + c * u * u;
}
float h_quint_in_out(float t) {
  return t < 0.5 ? 16.0 * t * t * t * t * t : 1.0 - pow(-2.0 * t + 2.0, 5.0) / 2.0;
}
"""


# RGB-split sampling of both pictures in one call: `from_` picks which picture
# (1 = from, 0 = to), `split` is the per-channel horizontal offset.
def h_split3() -> String:
    return """vec4 h_split3(float from_, vec2 p, float split) {
  vec2 o = vec2(split, 0.0);
  vec4 r = from_ > 0.5 ? getFromColor(fold(p + o)) : getToColor(fold(p + o));
  vec4 g = from_ > 0.5 ? getFromColor(fold(p)) : getToColor(fold(p));
  vec4 b = from_ > 0.5 ? getFromColor(fold(p - o)) : getToColor(fold(p - o));
  return vec4(r.r, g.g, b.b, 1.0);
}
"""


# Horizontal slice displacement: the slice id under uv.y, a stable-per-slice
# sideways offset re-rolled over time, and a 0..1 "burst" strength.
def h_slices() -> String:
    return """float h_slice_id(vec2 uv, float slices) {
  return floor(uv.y * slices);
}
float h_slice_shift(float slice_id, float time, float amount) {
  float roll = floor(time * 12.0);
  float rnd = hash11(slice_id + roll);
  float dir = rnd > 0.5 ? 1.0 : -1.0;
  float amt = hash11(slice_id * 7.0 + roll + 3.0) - 0.5;
  float burst = step(0.72, hash11(slice_id + roll * 0.5));
  return amt * 2.0 * dir * amount * (0.4 + burst);
}
float h_slice_burst(float slice_id, float time) {
  float roll = floor(time * 12.0);
  return step(0.72, hash11(slice_id + roll * 0.5));
}
"""


# -----------------------------------------------------------------------------
# Emitter and validation
# -----------------------------------------------------------------------------

def validate(id: String, source: String) -> String:
    # Braces must balance, the entry point must exist, and every uniform must
    # sit directly under its @param comment.
    if source.count("{") != source.count("}"):
        return id + ": unbalanced braces"
    if "vec4 transition(vec2 uv)" not in source:
        return id + ": no transition entry point"
    var pos = 0
    while True:
        var u = source.find("uniform ", pos)
        if u < 0:
            break
        var last_param = -1
        var p = 0
        while True:
            var found = source.find("// @param", p)
            if found < 0 or found > u:
                break
            last_param = found
            p = found + 9
        if last_param < 0:
            return id + ": uniform without @param"
        var next_u = source.find("uniform ", last_param + 9)
        if next_u != u:
            return id + ": @param not directly above uniform"
        pos = u + 8
    return ""


def assemble(id: String, description: String, tags: String, uniforms: String, helpers: String, body: String) -> String:
    var source = "// Author: H3 Studio\n"
    source += "// License: H3 Studio\n"
    source += "// Generated by tools/mojo/shaders/generate.mojo - do not edit by hand\n"
    source += "// Description: " + description + "\n"
    source += "// Tags: " + tags + "\n\n"
    source += uniforms
    source += "\n"
    if helpers != "":
        source += helpers
        source += "\n"
    source += body
    var problem = validate(id, source)
    if problem != "":
        print("VALIDATION FAILED: " + problem)
    return source


# -----------------------------------------------------------------------------
# Transition specs
# -----------------------------------------------------------------------------

def spec_camera_crash_zoom() -> String:
    var uniforms = param_line("crash", "float", "1.0", "0.0", "2.0", "How hard the camera slams in")
    uniforms += param_line("blur", "float", "0.8", "0.0", "1.0", "How much the zoom smears the picture")
    uniforms += param_line("shake", "float", "1.0", "0.0", "2.0", "How much the camera shakes on the slam")
    var body = """vec4 transition(vec2 uv) {
  float e = ease(progress);
  float slam = e * e;
  vec2 jitter = vec2(sin(progress * 47.0), cos(progress * 53.0)) * 0.008 * slam * shake;
  vec2 p = uv + jitter;
  float z_from = 1.0 + crash * slam * 1.6;
  float z_to = 1.0 + crash * (1.0 - e) * 1.2;
  vec4 a = zoomFrom(p, z_from, blur * slam);
  vec4 b = zoomTo(p, z_to, blur * (1.0 - e));
  return mix(a, b, smoothstep(0.45, 0.55, progress));
}
"""
    return assemble("CameraCrashZoom", "The picture is slammed into by a crashing zoom that shakes and smears as the next one settles out of it",
                "camera, zoom, blur, slam, trending, original", uniforms, "", body)


def spec_glitch_slice() -> String:
    var uniforms = param_line("slices", "int", "8", "4", "16", "How many horizontal slices tear")
    uniforms += param_line("tear", "float", "0.5", "0.0", "1.0", "How far the slices slide sideways")
    uniforms += param_line("noise", "float", "0.6", "0.0", "1.0", "How much digital noise bursts over the tears")
    var body = """vec4 transition(vec2 uv) {
  float t = progress;
  float gate = sin(PI * t);
  float slice_id = h_slice_id(uv, float(slices));
  float shift = h_slice_shift(slice_id, t, tear) * gate;
  float burst = h_slice_burst(slice_id, t);
  vec2 p = vec2(uv.x + shift * 0.25, uv.y);
  float split = tear * 0.012 * (0.5 + burst) * gate;
  vec4 a = h_split3(1.0, p, split);
  vec4 b = h_split3(0.0, p, split);
  vec4 c = mix(a, b, smoothstep(0.3, 0.7, t + shift * 0.4));
  c.rgb += (hash21(floor(uv * vec2(240.0, 135.0)) + floor(t * 24.0)) - 0.5) * 0.12 * noise * gate;
  return vec4(c.rgb, 1.0);
}
"""
    return assemble("GlitchSlice", "The picture tears into horizontal slices that slide apart with RGB split and digital noise before the next one assembles",
                "glitch, digital, slice, rgb, trending, original", uniforms, h_slices() + h_split3(), body)


def spec_iris_wipe() -> String:
    var uniforms = param_line("softness", "float", "0.05", "0.005", "0.2", "How soft the iris edge is")
    uniforms += param_line("rim", "float", "0.7", "0.0", "2.0", "How bright the chromatic rim at the iris edge is")
    var body = """vec4 transition(vec2 uv) {
  float e = ease(progress);
  float max_r = length(vec2(0.5 * ratio, 0.5));
  float r = e * max_r * 1.05;
  vec2 d = (uv - 0.5) * vec2(ratio, 1.0);
  float dist = length(d);
  float m = smoothstep(r, r - softness, dist);
  vec4 c = mix(getFromColor(uv), getToColor(uv), m);
  float rim_band = smoothstep(r + softness, r, dist) * smoothstep(r - softness * 2.0, r, dist);
  vec3 rim_col = vec3(0.75, 0.85, 1.0) * rim_band * rim * sin(PI * progress);
  c.rgb += rim_col;
  return vec4(c.rgb, 1.0);
}
"""
    return assemble("IrisWipe", "A circular iris opens from the centre with a soft chromatic rim to reveal the next picture",
                "mask, iris, circle, wipe, clean, original", uniforms, "", body)


def spec_diagonal_seam() -> String:
    var uniforms = param_line("angle", "float", "0.78", "0.0", "3.14", "The angle of the split line, in radians")
    uniforms += param_line("slide", "float", "0.15", "0.0", "0.5", "How far the two halves slide past each other")
    uniforms += param_line("glow", "float", "0.8", "0.0", "2.0", "How bright the glowing seam is")
    var body = """vec4 transition(vec2 uv) {
  float e = ease(progress);
  vec2 dir = vec2(cos(angle), sin(angle));
  float axis = dot(uv - 0.5, dir);
  float seam = mix(-0.75, 0.75, e);
  float behind = smoothstep(seam + 0.05, seam - 0.05, axis);
  vec4 a = getFromColor(fold(uv + dir * e * slide));
  vec4 b = getToColor(fold(uv - dir * (1.0 - e) * slide));
  vec4 c = mix(a, b, behind);
  float seam_glow = exp(-abs(axis - seam) * 40.0) * glow * sin(PI * progress);
  c.rgb += vec3(1.0, 0.95, 0.85) * seam_glow;
  return vec4(c.rgb, 1.0);
}
"""
    return assemble("DiagonalSeam", "A diagonal split sweeps across the picture, the two halves sliding past each other behind a glowing seam",
                "split, diagonal, slide, seam, original", uniforms, "", body)


def spec_film_burn() -> String:
    var uniforms = param_line("intensity", "float", "1.0", "0.0", "2.0", "How bright the burning edge is")
    uniforms += param_line("erosion", "float", "0.6", "0.0", "1.0", "How unevenly the burn front erodes")
    uniforms += param_line("color", "float", "1.0", "0.0", "2.0", "How warm the flame colour is")
    var body = """vec4 transition(vec2 uv) {
  float t = progress;
  float n = vnoise(uv * 6.0 + vec2(t * 2.0, 0.0)) - 0.5;
  float front = mix(-0.3, 1.3, ease(t)) + n * 0.35 * erosion;
  float behind = smoothstep(front + 0.05, front - 0.05, uv.x);
  vec4 c = mix(getFromColor(uv), getToColor(uv), behind);
  float edge = exp(-pow((uv.x - front) * 18.0, 2.0));
  float flicker = 0.7 + 0.3 * sin(t * 40.0 + uv.y * 20.0);
  vec3 flame = mix(vec3(1.0, 0.35, 0.05), vec3(1.0, 0.9, 0.6), edge * edge * color) * edge * flicker * intensity;
  c.rgb += flame;
  float scorch = exp(-pow((uv.x - front - 0.12) * 10.0, 2.0)) * 0.4;
  c.rgb *= 1.0 - scorch * (1.0 - behind);
  return vec4(c.rgb, 1.0);
}
"""
    return assemble("FilmBurn", "A burning edge erodes across the picture with a flickering flame front, leaving the next one scorched into view",
                "light, burn, film, flame, warm, trending, original", uniforms, "", body)


def spec_warp_ripple() -> String:
    var uniforms = param_line("strength", "float", "1.0", "0.0", "2.0", "How hard the wave distorts the picture")
    uniforms += param_line("frequency", "float", "1.5", "0.5", "4.0", "How many ripple rings cross the picture")
    var body = """vec4 transition(vec2 uv) {
  float t = progress;
  vec2 d = uv - 0.5;
  float dist = length(d * vec2(ratio, 1.0));
  float wave = sin(dist * frequency * 6.2831 - t * 10.0) * strength * sin(PI * t);
  vec2 dir = dist > 0.001 ? d / dist : vec2(0.0, 0.0);
  vec2 p = uv + dir * wave * 0.05;
  float split = abs(wave) * 0.008;
  float m = smoothstep(0.35, 0.65, t);
  vec4 a = h_split3(1.0, p, split);
  vec4 b = h_split3(0.0, p, split);
  return mix(a, b, m);
}
"""
    return assemble("WarpRipple", "Ripple waves bend and smear the picture with an RGB fringe as it dissolves into the next one",
                "distortion, wave, ripple, chromatic, original", uniforms, h_split3(), body)


def spec_spin_whip() -> String:
    var uniforms = param_line("turns", "float", "0.75", "0.25", "2.0", "How many turns the camera spins")
    uniforms += param_line("smear", "float", "0.8", "0.0", "1.0", "How much the spin smears the picture")
    var body = """vec4 transition(vec2 uv) {
  float t = progress;
  float ang = turns * 2.0 * PI * ease(t);
  float smear = sin(PI * t) * t;
  vec4 sum = vec4(0.0);
  for (int i = 0; i < 12; i++) {
    float fi = float(i) / 11.0 - 0.5;
    float a2 = ang + fi * smear * 1.6;
    vec2 p = rot2(uv - 0.5, a2) + 0.5;
    vec4 s = t < 0.5 ? getFromColor(fold(p)) : getToColor(fold(p));
    sum += s;
  }
  vec4 c = sum / 12.0;
  c = mix(c, getToColor(uv), smoothstep(0.8, 1.0, t));
  float vign = 1.0 - 0.35 * smear * length(uv - 0.5);
  return vec4(c.rgb * vign, 1.0);
}
"""
    return assemble("SpinWhip", "The camera spins through the cut, the picture smeared along the rotation as it whips into the next one",
                "camera, spin, whip, blur, trending, original", uniforms, "", body)


def spec_split_screen() -> String:
    var uniforms = param_line("push", "float", "0.25", "0.0", "0.6", "How far the incoming picture lags behind the split line")
    uniforms += param_line("softness", "float", "0.01", "0.002", "0.05", "How soft the split line is")
    uniforms += param_line("shadow", "float", "0.6", "0.0", "1.0", "How dark the shadow at the split line is")
    var body = """vec4 transition(vec2 uv) {
  float e = ease(progress);
  float edge = mix(-0.15, 1.15, e);
  vec2 p_to = vec2(uv.x - (1.0 - e) * push, uv.y);
  vec4 a = getFromColor(uv);
  vec4 b = getToColor(fold(p_to));
  float m = smoothstep(edge + softness, edge - softness, uv.x);
  vec4 c = mix(a, b, m);
  float seam = exp(-pow((uv.x - edge) * 30.0, 2.0)) * sin(PI * progress);
  c.rgb *= 1.0 - seam * 0.35 * shadow;
  c.rgb += vec3(1.0) * seam * 0.12;
  return vec4(c.rgb, 1.0);
}
"""
    return assemble("SplitScreen", "A vertical split pushes the next picture in over the old one, lagging behind a shadowed seam",
                "split, slide, panel, social, original", uniforms, "", body)


# -----------------------------------------------------------------------------
# Write everything out
# -----------------------------------------------------------------------------

def write_transition(out_dir: String, id: String, source: String) raises -> Int:
    var path = out_dir + "/" + id + ".glsl"
    with open(path, "w") as f:
        f.write_string(source)
    print("wrote " + path + " (" + String(source.byte_length()) + " bytes)")
    return 1


def main() raises:
    var out_dir = "crates/h3-transitions/transitions"
    var count = 0
    count += write_transition(out_dir, "CameraCrashZoom", spec_camera_crash_zoom())
    count += write_transition(out_dir, "GlitchSlice", spec_glitch_slice())
    count += write_transition(out_dir, "IrisWipe", spec_iris_wipe())
    count += write_transition(out_dir, "DiagonalSeam", spec_diagonal_seam())
    count += write_transition(out_dir, "FilmBurn", spec_film_burn())
    count += write_transition(out_dir, "WarpRipple", spec_warp_ripple())
    count += write_transition(out_dir, "SpinWhip", spec_spin_whip())
    count += write_transition(out_dir, "SplitScreen", spec_split_screen())
    print("done: " + String(count) + " transitions generated into " + out_dir)
