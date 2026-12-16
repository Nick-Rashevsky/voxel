// Matches Rust GradientMethod in the RE2 density.w ABI slot.
const GRADIENT_ONE_SIDED: f32 = 1.0;
const GRADIENT_LEGACY: f32 = 2.0;
const MIN_TAP_DISTANCE: f32 = 0.5;
const DIFFERENCE_NOISE: f32 = 4.76837158e-7; // 4 * binary32 epsilon
const MIN_NORMAL_F32: f32 = 1.17549435e-38;
const MAX_F32: f32 = 3.402823466e38;

struct Gradient {
    patient: vec3f,
    magnitude: f32,
    toward_density: vec3f,
    normal_valid: bool,
}

fn linear_scalar(p: vec3f, dims: vec3i) -> vec2f {
    return decode_density(linear_density(p, dims), view.density.x, view.flags.z != 0u);
}

fn difference(low: f32, high: f32, distance: f32) -> vec2f {
    let delta = high - low;
    let noise = max(abs(low), abs(high)) * DIFFERENCE_NOISE;
    return vec2f(select(delta / distance, 0.0, abs(delta) <= noise), 1.0);
}

// Derivatives use the center domain. At a fractional edge the available
// distances can differ. The secant uses the actual span of the two taps.
// Only normal estimation changes with the smoothing slider. One voxel at
// the default 0.45, with a unit stencil for standalone gradient probes.
fn normal_radius() -> f32 {
    return select(1.0, view.optimization.w, view.optimization.w > 0.0);
}

fn gradient_axis(
    p: vec3f, dims: vec3i, axis: u32, center: f32, one_sided: bool,
) -> vec2f {
    let last = f32(dims[axis] - 1);
    if last == 0.0 { return vec2f(0.0, 1.0); }
    let before = min(p[axis], normal_radius());
    let after = min(last - p[axis], normal_radius());
    var direction = vec3f(0.0);
    direction[axis] = 1.0;

    if one_sided {
        let sign = select(-1.0, 1.0, after >= before);
        let distance = max(before, after);
        let primary = linear_scalar(p + direction * (sign * distance), dims);
        if primary.y > 0.5 {
            return difference(center, primary.x, distance) * vec2f(sign, 1.0);
        }
        let opposite = min(before, after);
        if opposite >= MIN_TAP_DISTANCE {
            let secondary = linear_scalar(p - direction * (sign * opposite), dims);
            if secondary.y > 0.5 {
                return difference(secondary.x, center, opposite) * vec2f(sign, 1.0);
            }
        }
        return vec2f(0.0);
    }

    var lower = vec2f(0.0);
    var upper = vec2f(0.0);
    if before >= MIN_TAP_DISTANCE { lower = linear_scalar(p - direction * before, dims); }
    if after >= MIN_TAP_DISTANCE { upper = linear_scalar(p + direction * after, dims); }
    if lower.y > 0.5 && upper.y > 0.5 {
        return difference(lower.x, upper.x, before + after);
    }
    if upper.y > 0.5 { return difference(center, upper.x, after); }
    if lower.y > 0.5 { return difference(lower.x, center, before); }
    return vec2f(0.0);
}

fn physical_gradient(
    index: vec3f, dims: vec3i, visible_center: vec2f, one_sided: bool,
) -> Gradient {
    let empty = Gradient(vec3f(0.0), 0.0, vec3f(0.0), false);
    if visible_center.y < 0.5 || !inside_cells(index, view.cell_low.xyz, view.cell_high.xyz) {
        return empty;
    }
    let p = clamp(index, vec3f(0.0), vec3f(dims - 1));
    var center = visible_center;
    // The nearest display diagnostic uses the load-only linear reconstruction
    // for derivatives, including its center sample.
    if view.density.z != 0.0 { center = linear_scalar(p, dims); }
    if center.y < 0.5 { return empty; }

    var index_gradient: vec3f;
    var complete = true;
    let radius = normal_radius();
    if !one_sided && view.flags.z == 0u && all(p >= vec3f(radius))
        && all(p <= vec3f(dims - 1) - vec3f(radius)) {
        // Unmasked central stencil wholly within texel centers. All distances
        // use the actual tap separation, with the same noise rule as the edges.
        let dx = radius * vec3f(1.0, 0.0, 0.0);
        let dy = radius * vec3f(0.0, 1.0, 0.0);
        let dz = radius * vec3f(0.0, 0.0, 1.0);
        index_gradient = vec3f(
            difference(linear_scalar(p - dx, dims).x, linear_scalar(p + dx, dims).x, 2.0 * radius).x,
            difference(linear_scalar(p - dy, dims).x, linear_scalar(p + dy, dims).x, 2.0 * radius).x,
            difference(linear_scalar(p - dz, dims).x, linear_scalar(p + dz, dims).x, 2.0 * radius).x);
    } else {
        let x = gradient_axis(p, dims, 0u, center.x, one_sided);
        let y = gradient_axis(p, dims, 1u, center.x, one_sided);
        let z = gradient_axis(p, dims, 2u, center.x, one_sided);
        index_gradient = vec3f(x.x, y.x, z.x);
        complete = min(min(x.y, y.y), z.y) > 0.5;
    }
    let patient = view.gradient_to_world * index_gradient;
    if !all(abs(patient) <= vec3f(MAX_F32)) { return empty; }
    let maximum = max(max(abs(patient.x), abs(patient.y)), abs(patient.z));
    if maximum < MIN_NORMAL_F32 { return Gradient(patient, 0.0, vec3f(0.0), false); }
    // Scale before length so its squared components cannot over/underflow.
    let scaled = patient / maximum;
    let size = length(scaled);
    let magnitude = maximum * size;
    if !(magnitude <= MAX_F32) { return empty; }
    return Gradient(patient, magnitude, select(vec3f(0.0), scaled / size, complete), complete);
}
