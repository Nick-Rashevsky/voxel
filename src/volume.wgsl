struct Projection {
    world_center: vec4f,
    world_right: vec4f,
    world_up: vec4f,
    world_dir: vec4f,
    clip_low: vec4f,
    clip_high: vec4f,
    tex_center: vec4f,
    tex_right: vec4f,
    tex_up: vec4f,
    tex_dir: vec4f,
    tex_step: vec4f,
    tex_half: vec4f,
    gradient_to_world: mat3x3f,
    light_dir: vec4f,
    window: vec4f,
    transfer: vec4f,
    density: vec4f,
    flags: vec4u,
    appearance: vec4f,
    lighting: vec4f,
}

@group(0) @binding(0) var<uniform> view: Projection;
@group(0) @binding(1) var volume: texture_3d<f32>;
@group(0) @binding(2) var lut: texture_2d<f32>;
@group(0) @binding(3) var mask: texture_3d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;

@group(0) @binding(5) var image: texture_2d<f32>;
// xy: sample origin, zw: sample size. Full-frame composite uses (0, 0, 1, 1).
@group(0) @binding(6) var<uniform> sample_bounds: vec4f;

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vertex(@builtin(vertex_index) id: u32) -> Vertex {
    let uv = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return Vertex(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}

fn slab(start: vec3f, direction: vec3f, low: vec3f, high: vec3f) -> vec2f {
    let parallel = abs(direction) < vec3f(1e-10);
    let safe = select(direction, vec3f(1.0), parallel);
    let a = (low - start) / safe;
    let b = (high - start) / safe;
    let inside = select(vec3<bool>(false), start <= high, start >= low);
    let enter = select(min(a, b), select(vec3f(1e20), vec3f(-1e20), inside), parallel);
    let leave = select(max(a, b), select(vec3f(-1e20), vec3f(1e20), inside), parallel);
    return vec2f(max(enter.x, max(enter.y, enter.z)), min(leave.x, min(leave.y, leave.z)));
}

fn voxel(point: vec3f) -> vec2f {
    if view.flags.w != 0u {
        let normalized = clamp(
            (point - view.tex_half.xyz) / max(vec3f(1e-5), 1.0 - 2.0 * view.tex_half.xyz),
            vec3f(0.0), vec3f(1.0)
        );
        let index = vec3i(round(normalized * vec3f(textureDimensions(mask) - vec3u(1u))));
        if textureLoad(mask, index, 0).r > 0.5 { return vec2f(0.0); }
    }
    let signal = textureSampleLevel(volume, linear_sampler, point, 0.0).rg;
    if view.flags.z == 0u { return vec2f(signal.r * view.density.x, 1.0); }
    return vec2f(signal.r * view.density.x / max(signal.g, 0.001), step(0.85, signal.g));
}

fn tissue(signal: f32) -> vec4f {
    let t = clamp((signal - view.transfer.x) * view.transfer.y, 0.0, 1.0);
    let entries = f32(textureDimensions(lut).x);
    return textureSampleLevel(lut, linear_sampler, vec2f((t * (entries - 1.0) + 0.5) / entries, 0.5), 0.0);
}

fn extinction(signal: vec2f) -> f32 {
    return signal.y * tissue(signal.x).a;
}

fn scalar_difference(a: vec2f, b: vec2f, center: f32) -> f32 {
    if a.y < 0.5 { return select(0.0, 2.0 * (b.x - center), b.y >= 0.5); }
    if b.y < 0.5 { return 2.0 * (center - a.x); }
    return b.x - a.x;
}

fn windowed_light(p: vec3f, center: f32, radius: vec3f, light: LocalLight) -> vec3f {
    let dx = vec3f(radius.x, 0.0, 0.0);
    let dy = vec3f(0.0, radius.y, 0.0);
    let dz = vec3f(0.0, 0.0, radius.z);
    let gradient = view.gradient_to_world * vec3f(
        scalar_difference(voxel(p-dx), voxel(p+dx), center),
        scalar_difference(voxel(p-dy), voxel(p+dy), center),
        scalar_difference(voxel(p-dz), voxel(p+dz), center),
    );
    return local_terms(-gradient, dot(gradient, gradient) > 1e-6, light);
}

fn gray(signal: f32) -> f32 {
    let center = view.window.x;
    let width = view.window.y;
    if view.flags.y == 1u { return clamp((signal - center) / max(0.001, width) + 0.5, 0.0, 1.0); }
    if view.flags.y == 2u { return 1.0 / (1.0 + exp(-4.0 * (signal - center) / max(0.001, width))); }
    if width <= 1.0 { return select(0.0, 1.0, signal > center - 0.5); }
    return clamp((signal - center + 0.5) / (width - 1.0) + 0.5, 0.0, 1.0);
}

override high_quality: bool = false;

fn lighting(point: vec3f, normal: vec3f, stride: f32) -> vec2f {
    let to_tex = transpose(view.gradient_to_world);
    let light_step = (to_tex * view.light_dir.xyz) * view.tex_step.xyz;
    let normal_step = (to_tex * normal) * view.tex_step.xyz;
    var optical_depth = 0.0;
    var ambient = 0.0;
    for (var i = 1u; i <= 4u; i++) {
        let dist = f32(i * i) * stride * 1.5;
        let sample_point = point + light_step * dist;
        if all(sample_point >= view.tex_half.xyz) && all(sample_point <= 1.0 - view.tex_half.xyz) {
            optical_depth += extinction(voxel(sample_point)) * stride * f32(i) * 3.0;
        }
        let ambient_point = point + normal_step * (f32(i) * stride * 2.5);
        if all(ambient_point >= view.tex_half.xyz) && all(ambient_point <= 1.0 - view.tex_half.xyz) {
            ambient += extinction(voxel(ambient_point)) / f32(i);
        }
    }
    return vec2f(exp(-min(optical_depth, 4.0)), exp(-min(ambient * 1.5, 2.0)));
}

@fragment
fn projection(input: Vertex) -> @location(0) vec4f {
    let uv = vec2f(input.uv.x - 0.5, 0.5 - input.uv.y);
    let world = view.world_center.xyz + view.world_right.xyz * uv.x + view.world_up.xyz * uv.y;
    let start = view.tex_center.xyz + view.tex_right.xyz * uv.x + view.tex_up.xyz * uv.y;
    let crop = slab(world, view.world_dir.xyz, view.clip_low.xyz, view.clip_high.xyz);
    let windowed = view.transfer.w > 0.0;
    let margin = select(view.tex_half.xyz, vec3f(0.0), windowed);
    let data = slab(start, view.tex_dir.xyz, margin, 1.0 - margin);
    var t = max(crop.x, data.x);
    var exit = min(crop.y, data.y);
    let mode = view.flags.x;
    if mode != 0u && view.window.w > 0.0 {
        t = max(t, -0.5 * view.window.w);
        exit = min(exit, 0.5 * view.window.w);
    }
    if t >= exit || (mode == 0u && view.transfer.y <= 0.0) { return vec4f(0.0); }

    let entry = t;
    // Keep one spare interval for f32 rounding. Never take a half-step
    // without reserving the budget for the rest of the ray.
    let stride = select(view.window.z, max(view.window.z, (exit-entry)/1919.0), mode == 0u);
    var peak = -3.4e38;
    var valley = 3.4e38;
    var sum = 0.0;
    var weight = 0.0;
    var radiance = vec3f(0.0);
    var opacity = 0.0;
    var ray = Accumulation(vec3f(0.0), 1.0, 0.0);
    let radius = view.tex_step.xyz * (0.70 + 2.1 * view.density.y);
    let a_dir = vec3f(1.0, 1.0, 1.0);
    let b_dir = vec3f(-1.0, -1.0, 1.0);
    let c_dir = vec3f(-1.0, 1.0, -1.0);
    let d_dir = vec3f(1.0, -1.0, -1.0);
    let half_angle = normalize(view.light_dir.xyz - view.world_dir.xyz);
    let local = local_light(view.light_dir.xyz, -view.world_dir.xyz, view.lighting, windowed);
    let clinical_radius = view.tex_step.xyz * (0.55 + view.density.y);
    for (var i = 0u; i < 1920u; i++) {
        if t >= exit || opacity >= 0.987 || ray.transmittance <= 0.013 { break; }
        var length_mm = min(stride, exit - t);
        var next = t + length_mm;
        if mode == 0u {
            next = select(min(exit, entry + f32(i + 1u)*stride), exit, i == 1919u);
            length_mm = next - t;
        }
        let p = start + view.tex_dir.xyz * (t + 0.5 * length_mm);
        t = next;
        let signal = voxel(p);
        if signal.y < 0.5 { continue; }
        if mode != 0u {
            peak = max(peak, signal.x);
            valley = min(valley, signal.x);
            sum += signal.x * length_mm;
            weight += length_mm;
            continue;
        }
        // Classification uses the interpolated sample. Neighbours affect
        // lighting only, never the material or its physical thickness.
        let material = tissue(signal.x);
        if material.a <= 0.0 { continue; }
        if windowed {
            let segment = segment_optics(scaled_extinction(material.a, view.transfer.z), length_mm);
            if segment.opacity <= 0.0 { continue; }
            let terms = windowed_light(p, signal.x, clinical_radius, local);
            let shaded = material.rgb * (terms.x + terms.y) + terms.z;
            let rgb = clamp((shaded - 0.5) * view.appearance.y + 0.5
                + view.appearance.x, vec3f(0.0), vec3f(1.0));
            ray = accumulate(ray, segment, rgb);
            continue;
        }
        var difference: vec3f;
        if high_quality {
            let dx = vec3f(radius.x, 0.0, 0.0);
            let dy = vec3f(0.0, radius.y, 0.0);
            let dz = vec3f(0.0, 0.0, radius.z);
            difference = vec3f(extinction(voxel(p+dx))-extinction(voxel(p-dx)),
                extinction(voxel(p+dy))-extinction(voxel(p-dy)),
                extinction(voxel(p+dz))-extinction(voxel(p-dz)));
        } else {
            difference = a_dir * extinction(voxel(p + a_dir * radius))
                + b_dir * extinction(voxel(p + b_dir * radius))
                + c_dir * extinction(voxel(p + c_dir * radius))
                + d_dir * extinction(voxel(p + d_dir * radius));
        }
        let gradient = view.gradient_to_world * difference;
        let magnitude = length(gradient);
        var shade = 0.82;
        var shine = 0.0;
        if magnitude > 0.001 {
            let normal = -gradient / magnitude;
            shade = 0.42 + 0.65 * max(dot(normal, view.light_dir.xyz), 0.0);
            shine = 0.14 * pow(max(dot(normal, half_angle), 0.0), 20.0);
            if high_quality {
                let light = lighting(p, normal, stride);
                shade = 0.34 * light.y + (shade - 0.30) * (0.28 + 0.72 * light.x);
                shine *= light.x;
            }
        }
        let alpha = (1.0 - exp(-material.a * view.transfer.z * length_mm)) * (1.0 - opacity);
        let rgb = clamp((material.rgb * shade + shine - 0.5) * view.appearance.y + 0.5
            + view.appearance.x, vec3f(0.0), vec3f(1.0));
        radiance += rgb * alpha;
        opacity += alpha;
    }
    if mode != 0u {
        if weight == 0.0 { return vec4f(0.0); }
        var measured = peak;
        if mode == 2u { measured = valley; }
        if mode == 3u { measured = sum / weight; }
        return vec4f(vec3f(gray(measured)), 1.0);
    }
    if windowed {
        return display_color(vec4f(min(ray.color_linear, vec3f(ray.opacity)), ray.opacity), false);
    }
    return vec4f(min(radiance, vec3f(opacity)), opacity);
}

override srgb_surface: bool = false;

@fragment
fn composite(input: Vertex) -> @location(0) vec4f {
    if all(sample_bounds.zw < vec2f(1.0)) && distance(input.uv, vec2f(0.5)) > 0.5 {
        discard;
    }
    let color = textureSample(image, linear_sampler, sample_bounds.xy + input.uv * sample_bounds.zw);
    if srgb_surface {
        let rgb = select(color.rgb / 12.92, pow((color.rgb + 0.055) / 1.055, vec3f(2.4)), color.rgb > vec3f(0.04045));
        return vec4f(rgb, color.a);
    }
    return color;
}


struct MeshVertex {
    @builtin(position) position: vec4f,
    @location(0) patient: vec3f,
    @location(1) normal: vec3f,
    @location(2) color: vec3f,
}

@vertex
fn mesh_vertex(@location(0) patient: vec3f, @location(1) normal: vec3f, @location(2) color: vec3f) -> MeshVertex {
    let delta = patient - view.world_center.xyz;
    let right = view.world_right.xyz;
    let up = view.world_up.xyz;
    return MeshVertex(
        vec4f(2.0 * dot(delta, right) / dot(right, right),
              2.0 * dot(delta, up) / dot(up, up),
              0.5 + 0.42 * dot(delta, view.world_dir.xyz) / max(view.appearance.z, 0.001), 1.0),
        patient, normal, color);
}

@fragment
fn mesh_fragment(input: MeshVertex) -> @location(0) vec4f {
    let epsilon = vec3f(0.001);
    if any(input.patient < view.clip_low.xyz - epsilon) ||
        any(input.patient > view.clip_high.xyz + epsilon) { discard; }
    let n = normalize(input.normal);
    let diffuse = max(dot(n, view.light_dir.xyz), 0.0);
    let specular = pow(max(dot(n, normalize(view.light_dir.xyz - view.world_dir.xyz)), 0.0), 32.0);
    let rgb = input.color * (0.32 + 0.68 * diffuse) + 0.18 * specular;
    return vec4f(rgb, 1.0);
}
