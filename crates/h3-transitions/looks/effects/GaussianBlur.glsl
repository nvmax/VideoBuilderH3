// Author: H3 Studio
// License: H3 Studio
// Description: Blur ramps sharp->heavy over the first third of a 3s loop, plateaus, snaps back sharp; slight downward drift (from CapCut's animated LumiGaussianBlur pass)
// Category: Blur
// Tags: effect, blur, blur, soft, animated

// @param How wide the blur is
uniform float radius; // = 0.02 (0.0 .. 0.08)

vec4 effect(vec2 uv) {
    float phase = fract(time / 3.0);
    float ramp = smoothstep(0.0, 0.333, phase);
    float hold = 1.0 - step(0.97, phase);
    float r = radius * (0.12 + 2.6 * ramp) * hold;
    vec2 duv = uv + vec2(0.0, 0.008 * phase);
    return blurDisc(duv, r);
}
