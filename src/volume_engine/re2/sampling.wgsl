// The texture contains (calibrated value / scale, validity) in RG16Float,
// with zeroed channels for padding. In R16Float only the first channel is used.
fn load_density(at: vec3i, dims: vec3i) -> vec2f {
    return textureLoad(density_texture, clamp(at, vec3i(0), dims - 1), 0).rg;
}

fn nearest_density(index: vec3f, dims: vec3i) -> vec2f {
    return load_density(vec3i(floor(index + 0.5)), dims);
}

fn manual_density(index: vec3f, dims: vec3i) -> vec2f {
    let base = vec3i(floor(index));
    let t = index - vec3f(base);
    let z0y0 = mix(load_density(base, dims), load_density(base + vec3i(1, 0, 0), dims), t.x);
    let z0y1 = mix(load_density(base + vec3i(0, 1, 0), dims), load_density(base + vec3i(1, 1, 0), dims), t.x);
    let z1y0 = mix(load_density(base + vec3i(0, 0, 1), dims), load_density(base + vec3i(1, 0, 1), dims), t.x);
    let z1y1 = mix(load_density(base + vec3i(0, 1, 1), dims), load_density(base + vec3i(1, 1, 1), dims), t.x);
    return mix(mix(z0y0, z0y1, t.y), mix(z1y0, z1y1, t.y), t.z);
}

fn decode_density(packed: vec2f, scale: f32, masked: bool) -> vec2f {
    if !masked {
        return vec2f(packed.x * scale, 1.0);
    }
    // Preserve RE1's coverage rule, with normalized weights among valid taps.
    if packed.y < 0.85 {
        return vec2f(0.0);
    }
    return vec2f(packed.x * scale / packed.y, 1.0);
}

fn sample_density(index: vec3f, dims: vec3i, nearest: bool) -> vec2f {
    if nearest {
        return nearest_density(index, dims);
    }
    return linear_density(index, dims);
}

fn support_removal(index: vec3f, dims: vec3f) -> f32 {
    let last = vec3f(textureDimensions(support_texture) - vec3u(1));
    let position = clamp(index / max(dims - 1.0, vec3f(1.0)), vec3f(0.0), vec3f(1.0));
    return textureLoad(support_texture, vec3i(floor(position * last + 0.5)), 0).r;
}

fn masked_out(index: vec3f, dims: vec3f) -> bool {
    return support_removal(index, dims) > 0.5;
}
