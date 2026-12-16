fn index_to_texture(index: vec3f, dims: vec3f) -> vec3f {
    return (index + 0.5) / dims;
}

fn texture_to_index(uvw: vec3f, dims: vec3f) -> vec3f {
    return uvw * dims - 0.5;
}

fn inside_cells(index: vec3f, low: vec3f, high: vec3f) -> bool {
    return all(index >= low) && all(index <= high);
}

// The caller supplies millimetre bounds along the ray. The index direction
// has units of voxels/mm and must retain the scale of the inverse affine.
fn ray_interval(
    origin: vec3f, direction: vec3f, low: vec3f, high: vec3f, initial: vec2f,
) -> vec2f {
    var interval = initial;
    for (var axis = 0u; axis < 3u; axis++) {
        if direction[axis] == 0.0 {
            if origin[axis] < low[axis] || origin[axis] > high[axis] {
                return vec2f(0.0);
            }
        } else {
            let a = (low[axis] - origin[axis]) / direction[axis];
            let b = (high[axis] - origin[axis]) / direction[axis];
            interval = vec2f(max(interval.x, min(a, b)), min(interval.y, max(a, b)));
            if interval.x >= interval.y {
                return vec2f(0.0);
            }
        }
    }
    return interval;
}

// Midpoint and length of a possibly partial step in physical millimetres.
fn ray_step(enter: f32, exit: f32, stride: f32) -> vec2f {
    let count = min(stride, exit - enter);
    return vec2f(enter + 0.5 * count, count);
}

// Use entry-relative multiplication rather than repeatedly rounding t+ds.
// A clipped ray reserves interval 1920 for floating-point roundoff.
fn ray_boundary(entry: f32, exit: f32, stride: f32, boundary: u32) -> f32 {
    return select(min(exit, entry + f32(boundary) * stride), exit, boundary >= 1920u);
}
