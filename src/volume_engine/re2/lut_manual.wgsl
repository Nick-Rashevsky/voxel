fn sample_optical_lut(index: f32, entries: f32) -> vec4f {
    let lower = i32(floor(index));
    let upper = min(lower + 1, i32(entries) - 1);
    return mix(textureLoad(optical_lut, vec2i(lower, 0), 0),
        textureLoad(optical_lut, vec2i(upper, 0), 0), fract(index));
}
