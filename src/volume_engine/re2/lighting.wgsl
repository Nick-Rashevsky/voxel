// Inputs are patient-aligned world directions. This module has no texture
// dependencies. Only the local normal and the viewing direction contribute.
struct LocalLight {
    to_light: vec3f,
    to_eye: vec3f,
    half_vector: vec3f,
    strengths: vec4f,
}

fn light_unit(direction: vec3f) -> vec3f {
    let magnitude = abs(direction);
    let largest = max(magnitude.x, max(magnitude.y, magnitude.z));
    if !(all(magnitude <= vec3f(OPTICS_MAX_F32)) && largest >= 1e-20) { return vec3f(0.0); }
    let scaled = direction / largest;
    return scaled * inverseSqrt(dot(scaled, scaled));
}

fn light_strength(value: f32) -> f32 {
    if !(abs(value) <= OPTICS_MAX_F32) { return 0.0; }
    return clamp(value, 0.0, 1.0);
}

fn local_light(to_light: vec3f, to_eye: vec3f, parameters: vec4f, enabled: bool) -> LocalLight {
    if !enabled {
        return LocalLight(vec3f(0.0), vec3f(0.0), vec3f(0.0), vec4f(1.0, 0.0, 0.0, 0.0));
    }
    let l = light_unit(to_light);
    let v = light_unit(to_eye);
    let shininess_valid = parameters.w >= 1.0 && parameters.w <= 128.0;
    let specular = select(0.0, light_strength(parameters.z), shininess_valid && any(v != vec3f(0.0)));
    var half_vector = vec3f(0.0);
    if specular > 0.0 { half_vector = light_unit(l + v); }
    return LocalLight(l, v, half_vector, vec4f(light_strength(parameters.x),
        light_strength(parameters.y), specular, select(1.0, parameters.w, shininess_valid)));
}

fn needs_normal(light: LocalLight) -> bool {
    return any(light.to_light != vec3f(0.0)) &&
        (light.strengths.y > 0.0 || (light.strengths.z > 0.0 && any(light.half_vector != vec3f(0.0))));
}

fn local_terms(normal: vec3f, valid: bool, light: LocalLight) -> vec3f {
    let ambient = light.strengths.x;
    if !valid { return vec3f(ambient, 0.0, 0.0); }
    let n = light_unit(normal);
    let nl = clamp(dot(n, light.to_light), 0.0, 1.0);
    if nl <= 0.0 { return vec3f(ambient, 0.0, 0.0); }
    let diffuse = light.strengths.y * nl;
    var specular = 0.0;
    if light.strengths.z > 0.0 && dot(n, light.to_eye) > 0.0 {
        let nh = clamp(dot(n, light.half_vector), 0.0, 1.0);
        if nh > 0.0 { specular = light.strengths.z * pow(nh, light.strengths.w); }
    }
    return vec3f(ambient, diffuse, specular);
}
