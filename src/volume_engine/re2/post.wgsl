// EASU kernel adapted from AMD FidelityFX FSR 1, ffx_fsr1.h (MIT).
// Copyright (c) 2021 Advanced Micro Devices, Inc. All rights reserved.
// The full license is in docs/licenses/FidelityFX-FSR-MIT.txt.
// This pass only receives the resolved premultiplied-linear DVR image.
struct PostParameters {
    size: vec4f, // drawn source width / height, output width / height
    flags: vec4u, // 1 FXAA, 2 EASU
}

@group(0) @binding(0) var<uniform> post: PostParameters;
@group(0) @binding(1) var post_image: texture_2d<f32>;
@group(0) @binding(2) var post_sampler: sampler;

fn post_load(point: vec2i) -> vec4f {
    return textureLoad(post_image, clamp(point, vec2i(0), vec2i(post.size.xy) - 1), 0);
}

fn post_linear(point: vec2f) -> vec4f {
    let edge = clamp(point + 0.5, vec2f(0.5), post.size.xy - 0.5);
    return textureSampleLevel(post_image, post_sampler, edge / vec2f(textureDimensions(post_image)), 0.0);
}

fn post_luma(color: vec4f) -> f32 {
    // Approximate perceived luma from the premultiplied linear channels.
    // Include a small alpha term to detect even a dark silhouette.
    return sqrt(max(0.0, dot(color, vec4f(0.25, 0.50, 0.25, 0.06))));
}

fn post_fxaa(p: vec2f) -> vec4f {
    let q = vec2i(floor(p + 0.5));
    let center = post_load(q);
    let nw = post_luma(post_load(q + vec2i(-1, -1)));
    let ne = post_luma(post_load(q + vec2i( 1, -1)));
    let sw = post_luma(post_load(q + vec2i(-1,  1)));
    let se = post_luma(post_load(q + vec2i( 1,  1)));
    let c = post_luma(center);
    let lo = min(c, min(min(nw, ne), min(sw, se)));
    let hi = max(c, max(max(nw, ne), max(sw, se)));
    if hi - lo <= max(0.018, hi * 0.12) { return center; }
    var direction = vec2f(-(nw + ne - sw - se), nw + sw - ne - se);
    let reduction = max((nw + ne + sw + se) * 0.03125, 0.0078125);
    direction = clamp(direction / (min(abs(direction.x), abs(direction.y)) + reduction),
        vec2f(-8.0), vec2f(8.0));
    let a = 0.5 * (post_linear(p - direction / 6.0) + post_linear(p + direction / 6.0));
    let b = a * 0.5 + 0.25 * (post_linear(p - direction * 0.5) + post_linear(p + direction * 0.5));
    let lb = post_luma(b);
    return select(b, a, lb < lo || lb > hi);
}

// FsrEasuSetF and FsrEasuTapF expressed with safe exact WGSL
// reciprocal/rsqrt. The stencil operates on RGBA in premultiplied space.
fn easu_shape(n: f32, w: f32, c: f32, e: f32, s: f32, weight: f32) -> vec3f {
    let d = vec2f(e - w, s - n);
    let peak = max(abs(vec2f(e, s) - c), abs(c - vec2f(w, n)));
    let strength = clamp(abs(d) / max(peak, vec2f(1e-10)), vec2f(0.0), vec2f(1.0));
    return vec3f(d, dot(strength, strength)) * weight;
}

const EASU_OFFSETS = array<vec2i, 12>(
    vec2i(0, -1), vec2i(1, -1), vec2i(-1, 0), vec2i(0, 0),
    vec2i(1, 0), vec2i(2, 0), vec2i(-1, 1), vec2i(0, 1),
    vec2i(1, 1), vec2i(2, 1), vec2i(0, 2), vec2i(1, 2));

fn post_easu(p: vec2f) -> vec4f {
    let base = floor(p);
    let f = p - base;
    var c: array<vec4f, 12>;
    var l: array<f32, 12>;
    for (var i = 0u; i < 12u; i++) {
        c[i] = post_load(vec2i(base) + EASU_OFFSETS[i]);
        l[i] = post_luma(c[i]);
    }
    let shape = easu_shape(l[0], l[2], l[3], l[4], l[7], (1.0 - f.x) * (1.0 - f.y))
        + easu_shape(l[1], l[3], l[4], l[5], l[8], f.x * (1.0 - f.y))
        + easu_shape(l[3], l[6], l[7], l[8], l[10], (1.0 - f.x) * f.y)
        + easu_shape(l[4], l[7], l[8], l[9], l[11], f.x * f.y);
    let norm = dot(shape.xy, shape.xy);
    var dir = vec2f(1.0, 0.0);
    if norm >= 1.0 / 32768.0 { dir = shape.xy * inverseSqrt(norm); }
    let stretch = 1.0 / max(abs(dir.x), abs(dir.y));
    let edge = shape.z * shape.z * 0.25;
    let axis = vec2f(1.0 + (stretch - 1.0) * edge, 1.0 - 0.5 * edge);
    let lobe = mix(0.5, 0.21, edge);
    var total = vec4f(0.0);
    var weights = 0.0;
    for (var i = 0u; i < 12u; i++) {
        let o = vec2f(EASU_OFFSETS[i]) - f;
        let v = axis * vec2f(dot(o, dir), dot(o, vec2f(-dir.y, dir.x)));
        let r = min(dot(v, v), 1.0 / lobe);
        let b = 0.4 * r - 1.0;
        let a = lobe * r - 1.0;
        let w = (1.5625 * b * b - 0.5625) * a * a;
        total += c[i] * w;
        weights += w;
    }
    let low = min(min(c[3], c[4]), min(c[7], c[8]));
    let high = max(max(c[3], c[4]), max(c[7], c[8]));
    if abs(weights) <= 1e-6 { return post_linear(p); }
    return clamp(total / weights, low, high);
}

@fragment
fn reconstruct_image(input: Vertex) -> @location(0) vec4f {
    let p = input.uv * post.size.xy - 0.5;
    var color = vec4f(0.0);
    if post.flags.x == 2u {
        color = post_easu(p);
    } else {
        color = post_fxaa(p);
    }
    return vec4f(clamp(color.rgb, vec3f(0.0), vec3f(color.a)), color.a);
}
