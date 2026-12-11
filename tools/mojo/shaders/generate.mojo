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

def validate(id: String, source: String, entry: String) -> String:
    # Braces must balance, the entry point must exist, and every uniform must
    # sit directly under its @param comment.
    if source.count("{") != source.count("}"):
        return id + ": unbalanced braces"
    if entry not in source:
        return id + ": no " + entry + " entry point"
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
    var problem = validate(id, source, "vec4 transition(vec2 uv)")
    if problem != "":
        print("VALIDATION FAILED: " + problem)
    return source


def assemble_effect(id: String, description: String, category: String, tags: String, uniforms: String, helpers: String, body: String) -> String:
    # A look changes one picture instead of blending two: the entry point is
    # `vec4 effect(vec2 uv)`, it reads the picture with getColor, and the
    # header carries a Category instead of the transitions' "original" tag.
    var source = "// Author: H3 Studio\n"
    source += "// License: H3 Studio\n"
    source += "// Generated by tools/mojo/shaders/generate.mojo - do not edit by hand\n"
    source += "// Description: " + description + "\n"
    source += "// Category: " + category + "\n"
    source += "// Tags: " + tags + "\n\n"
    source += uniforms
    source += "\n"
    if helpers != "":
        source += helpers
        source += "\n"
    source += body
    var problem = validate(id, source, "vec4 effect(vec2 uv)")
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
# CapCut-style effects (looks/effects): overlay looks driven by `time`
# -----------------------------------------------------------------------------

def spec_blood_drip() -> String:
    # Viscous red drips running down from the top edge: per-drip hashed
    # position/speed/width, a rounded bulb at the falling head, a glossy
    # highlight streak, and a pooled band along the top.
    var uniforms = param_line("drips", "int", "7", "3", "12", "How many drips run down the frame")
    uniforms += param_line("speed", "float", "0.9", "0.2", "2.5", "How fast the drips run")
    uniforms += param_line("amount", "float", "0.95", "0.0", "1.0", "How opaque the blood is")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  // Collective cycle over one loop: the black paint mass hangs from the top,
  // drip fingers grow down and thin into stalactites, the black recedes to
  // reveal a static white|red split field, then black re-grows from the top.
  float cyc = fract(time * speed * 0.25);
  float drain = ease(clamp(cyc / 0.45, 0.0, 1.0));
  float regrow = ease(clamp((cyc - 0.62) / 0.38, 0.0, 1.0));
  float blackTop = mix(mix(-0.15, 1.15, drain), mix(1.15, -0.15, regrow), step(0.62, cyc));
  // The static split field the black recedes to reveal: white left, red right.
  float split = smoothstep(0.496, 0.504, uv.x);
  vec3 field = mix(vec3(0.93, 0.92, 0.89), vec3(0.60, 0.05, 0.08), split);
  field *= 0.90 + 0.10 * uv.y;
  c = mix(c, field, amount);
  // Black paint mass with a wobbling edge as it moves.
  float wob = sin(uv.x * 26.0 + cyc * 18.85) * 0.008 + sin(uv.x * 53.0 - cyc * 12.57) * 0.005;
  float edge = blackTop + wob;
  float black = smoothstep(edge - 0.012, edge + 0.012, uv.y);
  // Drip fingers: thinning stalactites hanging below the moving edge.
  float fingerAmp = 0.35 + 0.65 * (smoothstep(0.0, 0.08, cyc) * (1.0 - smoothstep(0.40, 0.50, cyc))
                     + smoothstep(0.62, 0.70, cyc) * (1.0 - smoothstep(0.94, 1.0, cyc)));
  float fingers = 0.0;
  float gloss = 0.0;
  for (int i = 0; i < 12; i++) {
    float alive = step(float(i) + 0.5, float(drips));
    float fi = float(i);
    float x = 0.08 + hash11(fi * 17.31 + 3.7) * 0.84;
    float w = 0.008 + hash11(fi * 5.7) * 0.014;
    float len = (0.10 + 0.24 * hash11(fi * 11.3)) * fingerAmp;
    float tipY = blackTop - len;
    float yy = clamp((uv.y - tipY) / max(len, 0.001), 0.0, 1.0);
    float wcol = w * (0.22 + 0.78 * yy);
    float sway = sin(uv.y * (22.0 + hash11(fi * 9.1) * 20.0) + cyc * 12.57 + fi) * w * 0.35;
    float dx = abs((uv.x - x) * ratio + sway);
    float seg = smoothstep(wcol * 1.6, wcol * 0.4, dx) * step(tipY, uv.y) * step(uv.y, edge + 0.02);
    float bulb = smoothstep(w * 2.2, w * 0.8, length(vec2((uv.x - x) * ratio, uv.y - tipY - w * 0.5)));
    float fm = max(seg, bulb) * alive;
    fingers = max(fingers, fm);
    gloss = max(gloss, smoothstep(wcol * 0.6, 0.0, abs(dx - wcol * 0.45)) * seg);
  }
  black = max(black, fingers);
  // Paint colour: near-black with a dark red sheen on the finger edges.
  vec3 paint = mix(vec3(0.030, 0.012, 0.016), vec3(0.34, 0.03, 0.05), gloss * 0.7);
  // A paint lip stays along the very top edge through the whole cycle.
  float band = smoothstep(0.965, 0.995, uv.y);
  black = max(black, band * 0.9);
  paint = mix(paint, vec3(0.10, 0.02, 0.03), band * 0.4);
  c = mix(c, paint, black * amount);
  c *= 1.0 - black * amount * 0.15;
  return vec4(clamp(c, 0.0, 1.0), 1.0);
}"""
    return assemble_effect(
        "BloodDrip",
        "Red drips run down from the top edge of the picture",
        "Stylize",
        "effect, blood, drip, horror, red, liquid",
        uniforms,
        "",
        body,
    )


def spec_celestial_twist() -> String:
    # A swirling star vortex: spiral-arm density rotated by time, two noise-peaked
    # star layers at incommensurate frequencies with per-star twinkle, and a
    # nebula tint along the arms that also darkens the picture beneath it.
    var uniforms = param_line("arms", "int", "4", "2", "8", "How many spiral arms the swirl has")
    uniforms += param_line("spin", "float", "0.5", "0.0", "2.0", "How fast the vortex rotates")
    uniforms += param_line("density", "float", "40", "20", "80", "How many stars fill the frame")
    uniforms += param_line("glow", "float", "0.5", "0.0", "1.0", "How strong the nebula glow is")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  vec2 p = centred(uv);
  float r = length(p);
  float a = atan(p.y, p.x);
  float arms_phase = a + r * 5.0 - time * spin;
  float arm_wave = max(sin(arms_phase * float(arms)), 0.0);
  float arms = pow(arm_wave, 2.0) * exp(-r * 1.1);
  float wide = pow(arm_wave, 0.8) * exp(-r * 0.55);
  vec2 sp = rot2(p, -time * spin * 0.25);
  float n = vnoise((sp + 3.5) * density * 1.75);
  float star = smoothstep(0.82, 0.95, n) * (0.55 + 0.45 * sin(time * 7.0 + n * 90.0));
  vec2 sp2 = rot2(p, time * spin * 0.18);
  float m = vnoise((sp2 + 3.5) * density * 2.75 + 17.0);
  star = max(star, smoothstep(0.84, 0.96, m) * (0.5 + 0.5 * sin(time * 9.0 + m * 70.0)));
  vec3 neb = mix(vec3(0.35, 0.18, 0.75), vec3(0.95, 0.65, 0.25), 0.5 + 0.5 * sin(arms_phase * 2.0));
  float neb_arm = (arms + wide * 0.4) * glow;
  c *= 1.0 - neb_arm * 0.35;
  c += vec3(1.0, 0.96, 0.85) * star * 1.2;
  c += neb * neb_arm;
  return vec4(c, 1.0);
}"""
    return assemble_effect(
        "CelestialTwist",
        "A swirling vortex of twinkling stars with a nebula glow",
        "Light",
        "effect, celestial, stars, swirl, twist, sparkle, cosmic",
        uniforms,
        "",
        body,
    )


def spec_light_streak() -> String:
    # Bright beams sweeping across the frame: hashed angle/speed/phase per
    # streak, a thin hot core over a wide blue halo, additive like a lens flare.
    var uniforms = param_line("streaks", "int", "3", "2", "6", "How many beams sweep the frame")
    uniforms += param_line("speed", "float", "1", "0.2", "2", "How fast the beams sweep")
    uniforms += param_line("brightness", "float", "1.4", "0.0", "3.0", "How bright the beams are")
    var body = """vec4 effect(vec2 uv) {
  vec2 pc = centred(uv);
  vec2 dir = vec2(0.70710678, 0.70710678);     // (1,1)/sqrt2
  vec2 perp = vec2(-dir.y, dir.x);
  // Single diagonal beam sweeping bottom-left to top-right.
  // Phase offset puts the head mid-frame at the density instant; period 2s/speed loops cleanly.
  float ph = fract(time * speed * 0.5 + 0.35);
  float headS = mix(-1.27, 1.33, ph);          // beamRange 2.6 from sweepStart
  float s = dot(pc, dir);
  float q = dot(pc, perp);
  // Beam segment: bright head at headS, tail trailing behind.
  float beamLen = 1.7;
  float along = smoothstep(headS - beamLen, headS - beamLen + 0.35, s)
              * (1.0 - smoothstep(headS - 0.1, headS + 0.06, s));
  // Core and halo across the beam, sweepWidth 0.25, sweepSharpness 0.35.
  float x = abs(q) / 0.25;
  float core = pow(max(0.0, 1.0 - x), 1.0 / 0.35) * 0.9 + exp(-x * x * 6.0) * 0.6;
  float halo = exp(-x * x * 1.2);
  vec3 coreCol = vec3(1.0, 0.97, 0.88);
  vec3 haloCol = vec3(0.35, 0.55, 1.0);
  // Two-stage background reveal behind the beam head: shadow -> blur -> image.
  // Everything the beam has already passed (s < headS) is revealed in stages.
  float behind = 1.0 - smoothstep(headS - 0.5, headS + 0.1, s);
  vec3 sharp = getColor(uv).rgb;
  vec3 shadowed = sharp * 0.25;
  vec3 blurred = blurDisc(uv, 0.02).rgb;
  float stage2 = smoothstep(headS - 1.6, headS - 0.5, s);
  vec3 revealed = mix(shadowed, mix(blurred, sharp, stage2), behind);
  vec3 c = mix(sharp, revealed, behind * 0.9);
  // Beam-lift brightening + glow.
  c += (coreCol * core + haloCol * halo) * along * brightness;
  // Sparkle flare along the beam: cell noise, warm flareColor.
  vec2 cell = floor(vec2(s * 26.0, q * 26.0));
  float tick = floor(time * 10.0);
  float flareRnd = hash21(cell + tick * 3.7);
  float flare = step(0.82 - 0.01 * float(streaks), flareRnd) * along * core;
  c += vec3(1.0, 0.9, 0.6) * flare * brightness;
  // Ambient grain re-roll so the frame never sits perfectly still.
  float grain = hash21(floor(uv * vec2(ratio, 1.0) * 240.0) + tick * 5.3);
  c += (grain - 0.5) * 0.035;
  return vec4(clamp(c, 0.0, 1.0), 1.0);
}"""
    return assemble_effect(
        "LightStreak",
        "Bright light beams sweep across the picture like lens flares",
        "Light",
        "effect, light, streak, beam, sweep, flare, anamorphic",
        uniforms,
        "",
        body,
    )


def spec_cute_loading() -> String:
    # A row of pastel dots bouncing in a wave near the centre, each with a
    # soft glow - the classic cute loading animation, looping forever.
    var uniforms = param_line("dots", "int", "5", "3", "7", "How many dots are in the loader")
    uniforms += param_line("rate", "float", "4", "1", "8", "How fast the dots bounce")
    uniforms += param_line("hop", "float", "0.1", "0.02", "0.2", "How high the dots bounce")
    uniforms += param_line("size", "float", "0.05", "0.02", "0.09", "How big each dot is")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  vec2 p = centred(uv);
  vec3 add = vec3(0.0);
  for (int i = 0; i < 7; i++) {
    float alive = step(float(i) + 0.5, float(dots));
    float fi = float(i) - (float(dots) - 1.0) / 2.0;
    float x = fi * 0.14;
    float bounce = abs(sin(time * rate - fi * 0.7));
    float y = -0.06 + bounce * hop;
    vec2 d = p - vec2(x, y);
    float dist = length(d);
    float disc = smoothstep(size, size * 0.65, dist);
    float glow = exp(-dist * dist * 120.0);
    vec3 pastel = 0.72 + 0.28 * vec3(sin(time * 1.3 + fi * 1.9), sin(time * 1.1 + fi * 2.6 + 2.1), sin(time * 1.7 + fi * 1.3 + 4.2));
    add += alive * (disc * pastel * 1.1 + glow * pastel * 0.45);
  }
  c += add;
  return vec4(clamp(c, 0.0, 1.0), 1.0);
}"""
    return assemble_effect(
        "CuteLoading",
        "Pastel dots bounce in a cute loading wave across the centre",
        "Stylize",
        "effect, cute, loading, dots, bounce, kawaii, pastel",
        uniforms,
        "",
        body,
    )


# -----------------------------------------------------------------------------
# Write everything out
# -----------------------------------------------------------------------------

def write_transition(out_dir: String, id: String, source: String) raises -> Int:
    var path = out_dir + "/" + id + ".glsl"
    with open(path, "w") as f:
        f.write_string(source)
    print("wrote " + path + " (" + String(source.byte_length()) + " bytes)")
    return 1


def spec_faulty_cassette() -> String:
    # A worn cassette tape, clean-roomed from CapCut's own pack: a 3-second
    # damage loop (their speed/filter settings), bands of the picture tearing
    # sideways and washing out with noise, a punched-in zoom for the last
    # beat of the loop, radial colour split, soft worn picture, flicker and
    # dark tape corners.
    var uniforms = param_line("glitch", "float", "0.8", "0.0", "1.0", "How damaged the tape picture is")
    uniforms += param_line("speed", "float", "0.35", "0.05", "2.0", "How fast the tape damage re-rolls")
    uniforms += param_line("aberration", "float", "0.5", "0.0", "1.0", "How much the colours split at the edges")
    uniforms += param_line("vignette", "float", "0.55", "0.0", "1.0", "How dark the tape corners are")
    var body = """vec4 effect(vec2 uv) {
  float t = mod(time * speed, 3.0);
  float cTime = t / 3.0;
  float tick = floor(t * 9.0);
  // Frame-hold stutter window between cTime 0.3125 and 0.75: the damage
  // clock steps in held frames and leaves a ghost trail of grabbed frames.
  float stutter = smoothstep(0.30, 0.32, cTime) * (1.0 - smoothstep(0.74, 0.76, cTime));
  float holdTick = mix(tick, floor(t * 3.0), stutter);
  // Swell -> peak -> decay-to-near-black brightness arc over the loop.
  float arc = smoothstep(0.0, 0.45, cTime) * (1.0 - smoothstep(0.55, 0.95, cTime));
  // The picture punches in to 1.5x for the last beat of every loop.
  float zoom = mix(1.0, 1.5, step(2.25, t));
  vec2 p = (uv - 0.5) / zoom + 0.5;
  // A loose head weaves the picture up and down a little.
  p.y += (hash21(vec2(holdTick, 5.0)) - 0.5) * 0.008 * glitch;
  // Radial colour split: red and blue slide apart towards the edges.
  vec2 dir = p - 0.5;
  vec2 off = dir / (length(dir) + 1e-4) * length(dir) * aberration * 0.028;
  vec3 c;
  c.r = getColor(fold(p + off)).r;
  c.g = getColor(p).g;
  c.b = getColor(fold(p - off)).b;
  // Tape damage bands, re-rolled on the held clock during the stutter window.
  float band = floor(uv.y * 18.0);
  float pick = hash21(vec2(band, holdTick + 3.0));
  float hit = step(1.0 - 0.3 * glitch * (1.0 + 0.5 * arc), pick) * smoothstep(0.1, 0.5, vnoise(vec2(uv.y * 22.0, holdTick * 3.0) + 11.0));
  float shift = (hash21(vec2(band + 7.0, holdTick)) - 0.5) * 0.09 * hit * glitch;
  vec3 torn = getColor(fold(p + vec2(shift, 0.0))).rgb;
  float grain = vnoise(uv * vec2(150.0, 55.0) + holdTick * 13.0) * 0.65 + vnoise(uv * vec2(340.0, 130.0) + holdTick * 29.0) * 0.35;
  vec3 washed = 1.0 - (1.0 - torn) * (1.0 - vec3(grain) * 0.6);
  // Screen-blend compositing of the tear layer.
  c = 1.0 - (1.0 - c) * (1.0 - washed * hit * 0.85);
  // Ghost trail of the held frames inside the stutter window.
  vec2 gOff = vec2((hash21(vec2(holdTick, 21.0)) - 0.5) * 0.02, 0.0);
  vec3 ghost = getColor(fold(p + gOff)).rgb;
  c = mix(c, mix(c, ghost, 0.5), stutter * 0.6);
  // Worn-tape softness, a flickering brightness and faint tape lines.
  vec3 soft = (getColor(fold(p + vec2(0.0, 2.0 / ratio))).rgb + c + getColor(fold(p - vec2(0.0, 2.0 / ratio))).rgb) / 3.0;
  c = mix(c, soft, 0.3 * glitch);
  c *= 0.94 + 0.06 * hash21(vec2(holdTick, 11.0));
  c *= 1.0 - 0.04 * glitch * (0.5 + 0.5 * sin(uv.y * 420.0));
  // Brightness arc: swells to the peak frame then decays to near-black.
  c *= 1.0 + 0.35 * arc;
  c *= 1.0 - 0.90 * smoothstep(0.75, 1.0, cTime);
  // Restart from the same near-black level the decay ends at, then ramp up,
  // so the loop seam is continuous instead of snapping to full brightness.
  c *= mix(0.10, 1.0, smoothstep(0.0, 0.04, cTime));
  // Dark tape corners.
  float vig = smoothstep(1.05, 0.35, length(centred(uv)));
  c *= mix(1.0, vig, vignette);
  return vec4(clamp(c, 0.0, 1.0), 1.0);
}"""
    return assemble_effect(
        "FaultyCassette",
        "A worn cassette tape: torn colour bands, a punched-in zoom and dark corners",
        "Retro",
        "effect, capcut, cassette, tape, vhs, glitch, retro",
        uniforms,
        "",
        body,
    )


def spec_petal_rain() -> String:
    # Cherry-blossom petals drifting down: each petal gets a hashed lane,
    # fall speed, sway and spin, with depth making far petals small, slow
    # and pale while near ones are big, fast and bold.
    var uniforms = param_line("petals", "int", "30", "4", "40", "How many petals fall")
    uniforms += param_line("fall", "float", "0.16", "0.05", "0.5", "How fast the petals fall")
    uniforms += param_line("sway", "float", "0.6", "0.0", "1.0", "How much the petals weave side to side")
    uniforms += param_line("size", "float", "0.03", "0.008", "0.05", "How big the petals are")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  vec2 p = centred(uv);
  for (int i = 0; i < 40; i++) {
    float alive = step(float(i) + 0.5, float(petals));
    float fi = float(i);
    float h1 = hash11(fi * 5.7 + 1.3);
    float h2 = hash11(fi * 9.1 + 4.7);
    float h3 = hash11(fi * 3.3 + 8.2);
    float h4 = hash11(fi * 7.7 + 2.9);
    float depth = h4;
    float phase = fract(h2 + time * fall * (0.5 + depth));
    float sway_x = sin(time * (0.6 + h3 * 1.4) + h4 * 20.0) * (0.04 + 0.1 * h2) * sway;
    float x = (h1 * 2.0 - 1.0) * 0.52 * ratio + sway_x;
    float y = 0.52 - phase * 1.04;
    float sz = size * (0.55 + 0.9 * depth);
    float spin = time * (1.0 + h3 * 3.0) + h4 * 6.28;
    vec2 q = rot2(p - vec2(x, y), spin);
    // A petal: an ellipse a little taller than wide, soft at the edges.
    float d = length(q / vec2(sz * 0.52, sz));
    float petal = smoothstep(1.05, 0.25, d);
    // A darker crease down the middle, shading towards the rim and a pale
    // translucent edge, so a petal reads as a flower petal and not a sticker.
    float crease = smoothstep(0.18, 0.0, abs(q.x)) * petal;
    float shade = 1.0 - 0.3 * smoothstep(0.1, 1.0, d);
    float rim = smoothstep(0.7, 0.95, d) * (1.0 - smoothstep(0.95, 1.05, d));
    vec3 pink = mix(vec3(1.0, 0.72, 0.8), vec3(1.0, 0.9, 0.94), 0.3 + 0.7 * h3);
    pink = mix(pink, pink * vec3(0.82, 0.6, 0.68), crease * 0.6);
    pink = pink * shade + vec3(1.0, 0.95, 0.97) * rim * 0.35;
    float alpha = petal * (0.55 + 0.45 * depth);
    c = mix(c, pink, clamp(alpha, 0.0, 1.0) * alive);
  }
  return vec4(c, 1.0);
}"""
    return assemble_effect(
        "PetalRain",
        "Cherry-blossom petals drift down the picture, swaying and spinning",
        "Decor",
        "effect, capcut, petals, sakura, rain, nature, spring",
        uniforms,
        "",
        body,
    )


def spec_thunderbolt() -> String:
    # A jagged lightning bolt strikes on a loop: one re-randomised bolt per
    # cycle with two flicking branches, a white-hot core over a blue halo,
    # and the whole sky flashing with the strike.
    var uniforms = param_line("rate", "float", "0.55", "0.2", "2.0", "How often the bolt strikes")
    uniforms += param_line("brightness", "float", "1.5", "0.0", "3.0", "How bright the bolt and flash are")
    uniforms += param_line("jagged", "float", "0.7", "0.0", "1.0", "How zigzag the bolt is")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  vec2 p = centred(uv);
  float seed = floor(time * rate);
  float cyc = fract(time * rate);
  // A strike decays fast, with a second flicker a beat later.
  float env = min(exp(-cyc * 5.5) + 0.6 * exp(-abs(cyc - 0.14) * 26.0), 1.6);

  float x0 = (hash11(seed * 3.7 + 1.0) * 2.0 - 1.0) * 0.4 * ratio;
  float x1 = x0 + (hash11(seed * 5.1 + 2.0) * 2.0 - 1.0) * 0.12 * ratio;
  float core = 0.0;
  float glow = 0.0;
  for (int i = 0; i < 15; i++) {
    float fi = float(i);
    float t0 = fi / 16.0;
    float t1 = (fi + 1.0) / 16.0;
    float j0 = (hash21(vec2(fi, seed)) * 2.0 - 1.0) * jagged * 0.09;
    float j1 = (hash21(vec2(fi + 1.0, seed)) * 2.0 - 1.0) * jagged * 0.09;
    vec2 a = vec2(mix(x0, x1, t0) + j0, mix(0.55, -0.55, t0));
    vec2 b = vec2(mix(x0, x1, t1) + j1, mix(0.55, -0.55, t1));
    vec2 pa = p - a;
    vec2 ba = b - a;
    float h = clamp(dot(pa, ba) / (dot(ba, ba) + 1e-6), 0.0, 1.0);
    float d = length(pa - ba * h);
    core += exp(-d * d * 9000.0);
    glow += exp(-d * d * 350.0);
  }
  // Two short branches flicking off the main bolt, one down-left, one down-right.
  for (int k = 0; k < 2; k++) {
    float fk = float(k);
    float at = 0.32 + 0.36 * fk;
    float jv = (hash21(vec2(floor(at * 16.0), seed)) * 2.0 - 1.0) * jagged * 0.09;
    vec2 a = vec2(mix(x0, x1, at) + jv, mix(0.55, -0.55, at));
    float ang = fk < 0.5 ? -(2.0 + hash11(seed * 4.7 + fk * 9.0) * 0.5) : -(0.7 + hash11(seed * 6.3 + fk * 5.0) * 0.35);
    vec2 dirv = vec2(cos(ang), sin(ang)) * 0.22;
    for (int j = 0; j < 4; j++) {
      float fj = float(j);
      vec2 b = a + dirv * (fj + 1.0) / 4.0 + vec2((hash21(vec2(fj + fk * 4.0, seed + 3.0)) * 2.0 - 1.0) * jagged * 0.03, 0.0);
      vec2 pa = p - a;
      vec2 ba = b - a;
      float h = clamp(dot(pa, ba) / (dot(ba, ba) + 1e-6), 0.0, 1.0);
      float d = length(pa - ba * h);
      core += 0.5 * exp(-d * d * 12000.0);
      glow += 0.5 * exp(-d * d * 500.0);
    }
  }

  // The sky flashes with the strike.
  float flash = env * env * 0.3 * brightness;
  c += vec3(0.75, 0.8, 1.0) * flash;
  c += (vec3(0.85, 0.9, 1.0) * core * 2.6 + vec3(0.45, 0.55, 1.0) * glow * 0.75) * env * brightness;
  return vec4(clamp(c, 0.0, 1.0), 1.0);
}"""
    return assemble_effect(
        "Thunderbolt",
        "A jagged lightning bolt strikes with a flickering sky flash",
        "Light",
        "effect, capcut, lightning, thunder, bolt, storm",
        uniforms,
        "",
        body,
    )


def spec_gold_confetti() -> String:
    # Gold confetti tumbling down: each piece gets a hashed lane, fall speed
    # and sway, flips over like a coin mid-fall (its width squeezes to an
    # edge), and glints when it faces the light.
    var uniforms = param_line("confetti", "int", "48", "20", "80", "How many pieces fall")
    uniforms += param_line("fall", "float", "0.18", "0.05", "0.5", "How fast the confetti falls")
    uniforms += param_line("tumble", "float", "2.5", "0.5", "6.0", "How fast the pieces flip over")
    uniforms += param_line("glitter", "float", "0.6", "0.0", "1.0", "How much the pieces glint")
    var body = """vec4 effect(vec2 uv) {
  vec3 c = getColor(uv).rgb;
  vec2 p = centred(uv);
  // Burst-and-dissipate cycle: pieces launch up and out from the bottom
  // centre, expand to a dense full-frame field, then scatter and fade back
  // to empty, and the loop restarts clean.
  float cyc = fract(time * (0.10 + fall * 2.0));
  float env = smoothstep(0.0, 0.12, cyc) * (1.0 - smoothstep(0.62, 1.0, cyc));
  for (int i = 0; i < 80; i++) {
    float alive = step(float(i) + 0.5, float(confetti));
    float fi = float(i);
    float h1 = hash11(fi * 6.1 + 2.3);
    float h2 = hash11(fi * 4.9 + 7.1);
    float h3 = hash11(fi * 8.3 + 1.7);
    float h4 = hash11(fi * 3.7 + 5.3);
    float depth = h4;
    float age = fract(cyc + h2);
    // Launch fan from the bottom centre, then gravity pulls the field down.
    float vx = (h1 * 2.0 - 1.0) * (0.55 + 0.5 * depth);
    float vy = 0.75 + 0.85 * h3;
    float x = vx * age * 1.15 + sin(age * 12.5664 + h3 * 25.0) * 0.03;
    float y = -0.52 + vy * age * 1.05 - 0.95 * age * age;
    float sz = 0.014 + 0.016 * depth;
    float spin = age * (4.0 + h3 * 6.0) * tumble + h2 * 6.28;
    float flip = abs(cos(spin));
    vec2 q = rot2(p - vec2(x, y), spin * 0.8);
    // The piece flips over like a coin: its width squeezes to an edge.
    float d = max(abs(q.x) / (sz * 0.7 * max(flip, 0.05)), abs(q.y) / (sz * 0.45));
    float piece = smoothstep(1.0, 0.75, d);
    // Gold foil, with the occasional silver fleck.
    vec3 gold = mix(vec3(1.0, 0.82, 0.25), vec3(1.0, 0.68, 0.18), h3);
    gold = mix(gold, vec3(0.92, 0.9, 0.82), step(0.86, h2));
    // A glint runs along the middle of a piece when it faces the light.
    float glint = pow(flip, 16.0) * glitter * step(0.5, h3) * smoothstep(0.9, 0.15, abs(q.y) / (sz * 0.45));
    vec3 col = gold * (0.75 + 0.5 * flip) + vec3(1.0, 0.98, 0.9) * glint;
    // Pieces fade as they scatter at the end of their flight.
    float fade = 1.0 - smoothstep(0.55, 0.95, age);
    float alpha = piece * (0.7 + 0.3 * depth) * fade * env;
    c = mix(c, col, clamp(alpha, 0.0, 1.0) * alive);
  }
  return vec4(c, 1.0);
}"""
    return assemble_effect(
        "GoldConfetti",
        "Gold confetti tumbles down the picture, flipping and glinting",
        "Celebrate",
        "effect, capcut, confetti, gold, celebrate, party",
        uniforms,
        "",
        body,
    )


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
    print("wrote " + String(count) + " transitions to " + out_dir)

    # CapCut-style effects live in looks/effects (auto-discovered looks).
    var fx_dir = "crates/h3-transitions/looks/effects"
    var fx_count = 0
    fx_count += write_transition(fx_dir, "BloodDrip", spec_blood_drip())
    fx_count += write_transition(fx_dir, "CelestialTwist", spec_celestial_twist())
    fx_count += write_transition(fx_dir, "LightStreak", spec_light_streak())
    fx_count += write_transition(fx_dir, "CuteLoading", spec_cute_loading())
    fx_count += write_transition(fx_dir, "FaultyCassette", spec_faulty_cassette())
    fx_count += write_transition(fx_dir, "PetalRain", spec_petal_rain())
    fx_count += write_transition(fx_dir, "Thunderbolt", spec_thunderbolt())
    fx_count += write_transition(fx_dir, "GoldConfetti", spec_gold_confetti())
    print("wrote " + String(fx_count) + " effects to " + fx_dir)
    print(String(count + fx_count) + " files generated")
