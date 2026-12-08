#ifdef GL_ES
    precision mediump float;
#endif

uniform sampler2D u_sampler;

// RustCord: how to draw glyphs. 0: this isn't the font texture; 1: grayscale
// antialiasing; 2: LCD subpixel antialiasing, red on the left; 3: blue on the left.
uniform float u_font;
// RustCord: (the width of a font texel, the v where the glyph rows start).
uniform vec2 u_font_texel;

#if NEW_SHADER_INTERFACE
    in vec4 v_rgba_in_gamma;
    in vec2 v_tc;
    #if DUAL_SOURCE
        // The second output is how much of the background each colour
        // channel loses (dual-source blending), which LCD text needs.
        layout(location = 0, index = 0) out vec4 f_color;
        layout(location = 0, index = 1) out vec4 f_blend;
    #else
        out vec4 f_color;
    #endif
    // a dirty hack applied to support webGL2
    #define gl_FragColor f_color
    #define texture2D texture
#else
    varying vec4 v_rgba_in_gamma;
    varying vec2 v_tc;
#endif

// -----------------------------------------------
// Adapted from
// https://www.shadertoy.com/view/llVGzG
// Originally presented in:
// Jimenez 2014, "Next Generation Post-Processing in Call of Duty"
//
// A good overview can be found in
// https://blog.demofox.org/2022/01/01/interleaved-gradient-noise-a-different-kind-of-low-discrepancy-sequence/
// via https://github.com/rerun-io/rerun/
float interleaved_gradient_noise(vec2 n) {
    float f = 0.06711056 * n.x + 0.00583715 * n.y;
    return fract(52.9829189 * fract(f));
}

vec3 dither_interleaved(vec3 rgb, float levels) {
    float noise = interleaved_gradient_noise(gl_FragCoord.xy);
    // scale down the noise slightly to ensure flat colors aren't getting dithered
    noise = (noise - 0.5) * 0.95;
    return rgb + noise / (levels - 1.0);
}

// 0-1 sRGB gamma  from  0-1 linear
vec3 srgb_gamma_from_linear(vec3 rgb) {
    bvec3 cutoff = lessThan(rgb, vec3(0.0031308));
    vec3 lower = rgb * vec3(12.92);
    vec3 higher = vec3(1.055) * pow(rgb, vec3(1.0 / 2.4)) - vec3(0.055);
    return mix(higher, lower, vec3(cutoff));
}

// 0-1 sRGBA gamma  from  0-1 linear
vec4 srgba_gamma_from_linear(vec4 rgba) {
    return vec4(srgb_gamma_from_linear(rgba.rgb), rgba.a);
}

// RustCord: the coverage gamma of mask glyphs (see main). Chrome fills a
// background-clip: text mask with its plain coverage: a gradient name had
// the same ink per row as Discord's (2026-12-01) at 1.0, 15 % more at 0.40.
#define MASK_GAMMA 1.0

// RustCord: the font texture holds coverage ^ 0.45 (the weight Chrome gives
// Discord's text); this is the coverage itself.
float glyph_coverage(vec2 tc) {
    return pow(texture2D(u_sampler, tc).a, 1.0 / 0.45);
}

void main() {
    // A negative v marks a glyph that is never drawn with LCD antialiasing.
    // RustCord: a u moved up by 2 marks a glyph that is a mask for a fill
    // (Discord's gradient names, CSS background-clip: text), which Chrome
    // draws without the extra weight it gives ordinary text.
    bool mask = v_tc.x >= 2.0;
    vec2 tc = vec2(mask ? v_tc.x - 2.0 : v_tc.x, abs(v_tc.y));

#if SRGB_TEXTURES
    vec4 texture_in_gamma = srgba_gamma_from_linear(texture2D(u_sampler, tc));
#else
    vec4 texture_in_gamma = texture2D(u_sampler, tc);
#endif

    // We multiply the colors in gamma space, because that's the only way to get text to look right.
    vec4 frag_color_gamma = v_rgba_in_gamma * texture_in_gamma;
    vec3 blend = vec3(frag_color_gamma.a);

    // RustCord: glyph images have three texels per pixel, one per LCD
    // subpixel. `d` is one subpixel to the right on screen.
#if DUAL_SOURCE
    vec2 d = dFdx(tc) / 3.0;
#else
    vec2 d = vec2(u_font_texel.x, 0.0);
#endif
    if (u_font > 0.5 && tc.y >= u_font_texel.y) {
        float s1 = glyph_coverage(tc - 2.0 * d);
        float s2 = glyph_coverage(tc - d);
        float s3 = glyph_coverage(tc);
        float s4 = glyph_coverage(tc + d);
        float s5 = glyph_coverage(tc + 2.0 * d);
        vec3 coverage;
        if (u_font > 1.5 && v_tc.y >= 0.0) {
            // Each channel takes its own subpixel, with an eighth of each
            // neighbour: the colour fringes this leaves are as strong as
            // ClearType's in Discord's app (measured on its channel list).
            float left = 0.125 * (s1 + s3) + 0.75 * s2;
            float mid = 0.125 * (s2 + s4) + 0.75 * s3;
            float right = 0.125 * (s3 + s5) + 0.75 * s4;
            coverage = u_font > 2.5 ? vec3(right, mid, left) : vec3(left, mid, right);
        } else {
            coverage = vec3((s2 + s3 + s4) / 3.0);
        }
        // RustCord: the weight Chrome gives Discord's text. 0.40 since glyphs
        // are hinted like Chrome's (measured 2026-11-17 against the web
        // client: same ink per row of a line); 0.45 fitted the unhinted ones.
        coverage = pow(coverage, vec3(mask ? MASK_GAMMA : 0.40));
        blend = v_rgba_in_gamma.a * coverage;
        frag_color_gamma = vec4(v_rgba_in_gamma.rgb * coverage, (blend.r + blend.g + blend.b) / 3.0);
    }

    // Dither the float color down to eight bits to reduce banding.
    // This step is optional for egui backends.
#if DITHERING
    frag_color_gamma.rgb = dither_interleaved(frag_color_gamma.rgb, 256.);
#endif
    gl_FragColor = frag_color_gamma;
#if DUAL_SOURCE
    f_blend = vec4(blend, frag_color_gamma.a);
#endif
}
