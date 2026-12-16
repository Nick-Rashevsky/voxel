fn sample_optical_lut(index: f32, entries: f32) -> vec4f {
    return textureSampleLevel(optical_lut, linear_sampler, vec2f((index + 0.5) / entries, 0.5), 0.0);
}
