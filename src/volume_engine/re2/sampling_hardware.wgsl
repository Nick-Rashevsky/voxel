fn linear_density(index: vec3f, dims: vec3i) -> vec2f {
    return textureSampleLevel(
        density_texture, linear_sampler, index_to_texture(index, vec3f(dims)), 0.0,
    ).rg;
}
