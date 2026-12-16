// Occupancy is conservative in the exact encoded grid. The consumer keeps
// the original sample lattice and leaves the final partial segment untouched.
fn brick_at(p: vec3f, edge: f32) -> vec3i {
    let count = vec3i(textureDimensions(ess_grid));
    return clamp(vec3i(floor((p + 0.5) / edge)), vec3i(0), count - 1);
}

fn brick_exit_delta(p: vec3f, direction: vec3f, cell: vec3i, edge: f32) -> f32 {
    let low = vec3f(cell) * edge - 0.5;
    let face = select(low, low + edge, direction > vec3f(0.0));
    var distance = 1e30;
    for (var axis = 0u; axis < 3u; axis++) {
        if abs(direction[axis]) > 1e-12 {
            distance = min(distance, (face[axis]-p[axis])/direction[axis]);
        }
    }
    return max(0.0, distance);
}
