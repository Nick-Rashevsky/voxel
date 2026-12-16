// RE2 volume projection ABI. All world vectors are patient-aligned mm
// relative to IPP. Index vectors are derived using a CPU-validated inverse.
struct Projection {
    world_center: vec4f,
    world_right: vec4f,
    world_up: vec4f,
    world_dir: vec4f,
    clip_low: vec4f,
    clip_high: vec4f,
    cell_low: vec4f,
    cell_high: vec4f,
    // CPU inverse(index-to-patient) transposed, in padded columns
    gradient_to_world: mat3x3f,
    light_dir: vec4f,
    window: vec4f,
    transfer: vec4f,
    density: vec4f, // scalar scale, normal smoothing, nearest, gradient method
    flags: vec4u,
    appearance: vec4f,
    lighting: vec4f, // ambient, diffuse, specular, shininess
    ess: vec4u,
    optimization: vec4f, // reserved, stable jitter, source Z for pooled masks, normal radius
}

@group(0) @binding(0) var<uniform> view: Projection;
@group(0) @binding(1) var density_texture: texture_3d<f32>;
@group(0) @binding(2) var legacy_lut: texture_2d<f32>;
@group(0) @binding(3) var support_texture: texture_3d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;
@group(0) @binding(7) var optical_lut: texture_2d<f32>;
@group(0) @binding(9) var ess_grid: texture_3d<u32>;
// BENCHMARK_DECLARATIONS

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vertex(@builtin(vertex_index) id: u32) -> Vertex {
    let uv = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return Vertex(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}

fn render_sample(point: vec3f, dims: vec3i) -> vec2f {
    if view.density.z == 2.0 {
        // At an exact Z centre the hardware and manual linear helpers reduce
        // to the same bilinear interpolation in XY.
        return linear_density(vec3f(point.xy, floor(point.z + 0.5)), dims);
    }
    return sample_density(point, dims, view.density.z == 1.0);
}

fn render_support(point: vec3f, dims: vec3f) -> f32 {
    if view.optimization.z > 0.0 {
        let source_depth = view.optimization.z;
        let z = (point.z + 0.5) * source_depth / dims.z - 0.5;
        return support_removal(vec3f(point.xy, z), vec3f(dims.xy, source_depth));
    }
    return support_removal(point, dims);
}

fn voxel(point: vec3f) -> vec2f {
    let dims = vec3i(textureDimensions(density_texture));
    if view.flags.w != 0u && render_support(point, vec3f(dims)) > 0.5 {
        return vec2f(0.0);
    }
    let raw = render_sample(point, dims);
    return decode_density(raw, view.density.x, view.flags.z != 0u);
}

fn transfer_index(signal: f32, entries: f32) -> f32 {
    return clamp((signal - view.transfer.x) * view.transfer.y, 0.0, 1.0) * (entries - 1.0);
}

fn optical_material(signal: f32) -> Material {
    if view.transfer.y <= 0.0 || !(abs(signal) <= OPTICS_MAX_F32) {
        return Material(vec3f(0.0), 0.0);
    }
    let entries = f32(textureDimensions(optical_lut).x);
    let index = transfer_index(signal, entries);
    var material: vec4f;
    if index == 0.0 || index == entries - 1.0 {
        material = textureLoad(optical_lut, vec2i(i32(index), 0), 0);
    } else {
        material = sample_optical_lut(index, entries);
    }
    return Material(material.rgb, material.a);
}

fn legacy_extinction(signal: vec2f) -> f32 {
    if signal.y < 0.5 || view.transfer.y <= 0.0 { return 0.0; }
    let entries = f32(textureDimensions(legacy_lut).x);
    let u = (transfer_index(signal.x, entries) + 0.5) / entries;
    return textureSampleLevel(legacy_lut, linear_sampler, vec2f(u, 0.5), 0.0).a;
}

fn gray(signal: f32) -> f32 {
    let center = view.window.x;
    let width = view.window.y;
    if view.flags.y == 1u { return clamp((signal - center) / max(0.001, width) + 0.5, 0.0, 1.0); }
    if view.flags.y == 2u { return 1.0 / (1.0 + exp(-4.0 * (signal - center) / max(0.001, width))); }
    if width <= 1.0 { return select(0.0, 1.0, signal > center - 0.5); }
    return clamp((signal - center + 0.5) / (width - 1.0) + 0.5, 0.0, 1.0);
}


const TETRA_A = vec3f(1.0, 1.0, 1.0);
const TETRA_B = vec3f(-1.0, -1.0, 1.0);
const TETRA_C = vec3f(-1.0, 1.0, -1.0);
const TETRA_D = vec3f(1.0, -1.0, -1.0);

fn legacy_normal(point: vec3f, radius: f32) -> vec3f {
    var difference: vec3f;
    if view.ess.z != 0u {
        let dx = vec3f(radius, 0.0, 0.0);
        let dy = vec3f(0.0, radius, 0.0);
        let dz = vec3f(0.0, 0.0, radius);
        difference = vec3f(legacy_extinction(voxel(point+dx))-legacy_extinction(voxel(point-dx)),
            legacy_extinction(voxel(point+dy))-legacy_extinction(voxel(point-dy)),
            legacy_extinction(voxel(point+dz))-legacy_extinction(voxel(point-dz)));
    } else {
        difference = TETRA_A * legacy_extinction(voxel(point + TETRA_A * radius)) + TETRA_B * legacy_extinction(voxel(point + TETRA_B * radius))
            + TETRA_C * legacy_extinction(voxel(point + TETRA_C * radius)) + TETRA_D * legacy_extinction(voxel(point + TETRA_D * radius));
    }
    let gradient = view.gradient_to_world * difference;
    if !(length(gradient) > 0.001) { return vec3f(0.0); }
    return -light_unit(gradient);
}

fn stable_phase(pixel: vec2u) -> f32 {
    var hash = (pixel.x * 1597334677u) ^ (pixel.y * 3812015801u);
    hash = (hash ^ (hash >> 16u)) * 0x7feb352du;
    hash = (hash ^ (hash >> 15u)) * 0x846ca68bu;
    hash = hash ^ (hash >> 16u);
    return 0.125 + 0.75 * f32(hash & 0x00ffffffu) / 16777216.0;
}

@fragment
fn projection(input: Vertex) -> @location(0) vec4f {
    let uv = vec2f(input.uv.x - 0.5, 0.5 - input.uv.y);
    let world = view.world_center.xyz + view.world_right.xyz * uv.x + view.world_up.xyz * uv.y;
    let patient_to_index = transpose(view.gradient_to_world);
    let start = patient_to_index * world;
    let direction = patient_to_index * view.world_dir.xyz;
    let range = ray_interval(
        world, view.world_dir.xyz, view.clip_low.xyz, view.clip_high.xyz, vec2f(-1e30, 1e30),
    );
    let data = ray_interval(start, direction, view.cell_low.xyz, view.cell_high.xyz, range);
    var t = data.x;
    var exit = data.y;
    let mode = view.flags.x;
    if mode != 0u && view.window.w > 0.0 {
        t = max(t, -0.5 * view.window.w);
        exit = min(exit, 0.5 * view.window.w);
    }
    if t >= exit { return vec4f(0.0); }

    let entry = t;
    let stride = select(view.window.z, max(view.window.z, (exit-entry) / 1919.0),
        mode == 0u);
    var phase = 0.5;
    if view.optimization.y != 0.0 {
        phase = stable_phase(vec2u(input.position.xy));
    }
    if mode == 0u && (view.transfer.z <= 0.0 || view.transfer.y <= 0.0) {
        return vec4f(0.0);
    }
    var peak = -3.4e38;
    var valley = 3.4e38;
    var sum = 0.0;
    var weight = 0.0;
    var ray = Accumulation(vec3f(0.0), 1.0, 0.0);
    let radius = 0.70 + 2.1 * view.density.y;
    let legacy = view.density.w == GRADIENT_LEGACY;
    let light = local_light(view.light_dir.xyz, -view.world_dir.xyz, view.lighting,
        mode == 0u && view.light_dir.w > 0.0);
    let with_normal = needs_normal(light);
    let dims = vec3i(textureDimensions(density_texture));
    let skipping = mode == 0u && view.ess.x != 0u;
    let brick_edge = f32(view.ess.x);
    let whole_steps = u32(clamp(floor((exit-entry)/stride), 0.0, 1920.0));
    var occupied_until = entry;
    // BENCHMARK_LOCALS
    for (var i = 0u; i < 1920u; i++) {
        if t >= exit || (mode == 0u && view.transfer.w == 0.0 && ray.transmittance <= 0.013) { break; }
        let next = ray_boundary(entry, exit, stride, i + 1u);
        if !(next > t) { break; }
        let length_mm = next - t;
        let midpoint = t + phase * length_mm;
        let p = start + direction * midpoint;
        t = next;
        // BENCHMARK_BEGIN_STEP
        if skipping && midpoint >= occupied_until {
            let cell = brick_at(p, brick_edge);
            let remaining = brick_exit_delta(p, direction, cell, brick_edge);
            if textureLoad(ess_grid, cell, 0).r == 0u {
                // Step on the original lattice. Round down and retain a
                // sample of margin before a face, including tied faces.
                let advance = u32(clamp(floor(remaining / stride), 1.0, 1920.0));
                if whole_steps > i {
                    i += min(advance, whole_steps - i) - 1u;
                    t = ray_boundary(entry, exit, stride, i + 1u);
                }
                // BENCHMARK_EMPTY_BRICK
                continue;
            }
            occupied_until = midpoint + max(0.0, remaining-stride);
        }
        // BENCHMARK_DENSITY_SAMPLE
        let signal = voxel(p);
        if signal.y < 0.5 { continue; }
        if mode != 0u {
            peak = max(peak, signal.x);
            valley = min(valley, signal.x);
            sum += signal.x * length_mm;
            weight += length_mm;
            continue;
        }
        // Opacity is determined before any lighting taps. The ESS interval
        // covers the full support of interpolation, including partial cells.
        let material = optical_material(signal.x);
        let segment = segment_optics(scaled_extinction(material.extinction_per_mm, view.transfer.z), length_mm);
        if segment.opacity <= 0.0 || ray.transmittance <= 0.0 { continue; }

        var terms = vec3f(light.strengths.x, 0.0, 0.0);
        if with_normal {
            if legacy {
                let normal = legacy_normal(p, radius);
                terms = local_terms(normal, any(normal != vec3f(0.0)), light);
            } else {
                let gradient = physical_gradient(
                    p, dims, signal, view.density.w == GRADIENT_ONE_SIDED,
                );
                // The physical gradient points toward increasing density.
                terms = local_terms(-gradient.toward_density, gradient.normal_valid, light);
            }
        }
        let shaded = material.color_linear * (terms.x + terms.y) + terms.z;
        let rgb = clamp((shaded - 0.5) * view.appearance.y + 0.5
            + view.appearance.x, vec3f(0.0), vec3f(1.0));
        ray = accumulate(ray, segment, rgb);
    }
    // BENCHMARK_PUBLISH
    if mode != 0u {
        if weight == 0.0 { return vec4f(0.0); }
        var measured = peak;
        if mode == 2u { measured = valley; }
        if mode == 3u { measured = sum / weight; }
        return vec4f(vec3f(gray(measured)), 1.0);
    }
    return vec4f(min(ray.color_linear, vec3f(ray.opacity)), ray.opacity);
}
