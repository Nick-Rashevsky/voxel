#ifdef GL_ES
precision highp sampler3D;
#endif
in vec2 uv;
uniform sampler3D tex;
uniform sampler3D support_mask;
uniform sampler2D transfer_lut;
uniform vec3 world_center, world_right, world_up, world_dir;
uniform vec3 clip_low, clip_high;
uniform vec3 tex_center, tex_right, tex_up, tex_dir, tex_step, tex_half;
uniform vec3 support_size;
uniform mat3 gradient_to_world;
uniform vec3 light_dir, window_data, transfer_domain;
uniform vec4 clinical_light;
uniform float tex_scale;
uniform float smoothing;
uniform float slab_mm, brightness, contrast;
uniform int mip, windowed, preview, voi, validity_channel, hide_support;
out vec4 color;

vec2 slab(vec3 start, vec3 direction, vec3 low, vec3 high) {
    vec3 safe_direction = vec3(
        abs(direction.x) < 1e-8 ? 1e-8 : direction.x,
        abs(direction.y) < 1e-8 ? 1e-8 : direction.y,
        abs(direction.z) < 1e-8 ? 1e-8 : direction.z
    );
    vec3 a = (low - start) / safe_direction;
    vec3 b = (high - start) / safe_direction;
    vec3 lo = min(a, b);
    vec3 hi = max(a, b);
    return vec2(max(lo.x, max(lo.y, lo.z)), min(hi.x, min(hi.y, hi.z)));
}

vec2 read_voxel(vec3 point) {
    if (hide_support != 0) {
        vec3 normalized = clamp((point - tex_half) / max(vec3(0.00001), 1.0 - 2.0 * tex_half), 0.0, 1.0);
        vec3 mask_point = (normalized * (support_size - 1.0) + 0.5) / support_size;
        if (texture(support_mask, mask_point).r > 0.5) return vec2(0.0);
    }
    vec2 value = texture(tex, point).rg;
    if (validity_channel == 0) return vec2(value.r * tex_scale, 1.0);
    return vec2(value.r * tex_scale / max(value.g, 0.001), step(0.85, value.g));
}

float smooth_voxel(vec3 p, float center) {
    vec3 step_size = tex_step * (1.15 * smoothing);
    vec2 sum = read_voxel(p + step_size);
    vec2 a = read_voxel(p + step_size * vec3(-1.0, -1.0, 1.0));
    vec2 b = read_voxel(p + step_size * vec3(-1.0, 1.0, -1.0));
    vec2 c = read_voxel(p + step_size * vec3(1.0, -1.0, -1.0));
    return (center * 3.0 + sum.x * sum.y + a.x * a.y + b.x * b.y + c.x * c.y)
        / (3.0 + sum.y + a.y + b.y + c.y);
}

vec4 tissue(float signal) {
    float t = clamp((signal - transfer_domain.x) * transfer_domain.y, 0.0, 1.0);
    float u = (t * 1023.0 + 0.5) / 1024.0;
    return texture(transfer_lut, vec2(u, 0.5));
}

float extinction(vec3 position) {
    vec2 voxel = read_voxel(position);
    return voxel.y * tissue(voxel.x).a;
}

float scalar_difference(vec2 a, vec2 b, float center) {
    if (a.y < 0.5) return b.y >= 0.5 ? 2.0 * (b.x - center) : 0.0;
    if (b.y < 0.5) return 2.0 * (center - a.x);
    return b.x - a.x;
}

float display_gray(float value) {
    float center = window_data.x;
    float width = window_data.y;
    if (voi == 1) return clamp((value - center) / max(0.001, width) + 0.5, 0.0, 1.0);
    if (voi == 2) return 1.0 / (1.0 + exp(-4.0 * (value - center) / max(0.001, width)));
    if (width <= 1.0) return float(value > center - 0.5);
    return clamp((value - center + 0.5) / (width - 1.0) + 0.5, 0.0, 1.0);
}

void main() {
    vec2 position = uv - 0.5;
    vec3 world = world_center + world_right * position.x + world_up * position.y;
    vec3 start = tex_center + tex_right * position.x + tex_up * position.y;
    vec2 crop = slab(world, world_dir, clip_low, clip_high);
    vec3 margin = windowed != 0 ? vec3(0.0) : tex_half;
    vec2 data = slab(start, tex_dir, margin, 1.0 - margin);
    float t = max(crop.x, data.x);
    float exit = min(crop.y, data.y);
    if (mip != 0 && slab_mm > 0.0) {
        t = max(t, -0.5 * slab_mm);
        exit = min(exit, 0.5 * slab_mm);
    }
    color = vec4(0.0);
    if (t > exit || (mip == 0 && transfer_domain.y <= 0.0)) return;
    float entry = t;
    float step_mm = window_data.z;
    if (windowed != 0) {
        step_mm = max(step_mm, (exit - entry) / 1919.0);
    } else if (mip == 0 && preview == 0) {
        float phase = fract(dot(mod(gl_FragCoord.xy, 4.0), vec2(0.25, 0.625)));
        float jitter = mix(1.0, 0.20, smoothstep(0.0, 0.5, smoothing));
        t += min(exit - t, phase * jitter * step_mm);
    }
    float peak = -3.4e38;
    float valley = 3.4e38;
    float sum = 0.0;
    float samples = 0.0;
    vec3 total = vec3(0.0);
    float opacity = 0.0;
    vec3 x = vec3(tex_step.x, 0.0, 0.0);
    vec3 y = vec3(0.0, tex_step.y, 0.0);
    vec3 z = vec3(0.0, 0.0, tex_step.z);
    int budget = windowed != 0 ? 1920 : 660;
    for (int i = 0; i < budget; i++) {
        if (t > exit || opacity >= 0.987) break;
        vec3 p = start + tex_dir * t;
        float segment_mm = step_mm;
        if (windowed != 0) {
            float next = i == 1919 ? exit : min(exit, entry + float(i + 1) * step_mm);
            segment_mm = next - t;
            if (segment_mm <= 0.0) break;
            p += tex_dir * (0.5 * segment_mm);
            t = next;
        } else {
            t += step_mm;
        }
        vec2 voxel = read_voxel(p);
        if (voxel.y < 0.5) continue;
        if (mip != 0) {
            peak = max(peak, voxel.x);
            valley = min(valley, voxel.x);
            sum += voxel.x;
            samples += 1.0;
        } else {
            vec4 material = tissue(voxel.x);
            if (windowed != 0) {
                float depth = material.a * transfer_domain.z * segment_mm;
                if (depth <= 0.0) continue;
                float alpha = (depth < 0.03125 ? depth * (1.0 - depth * (0.5 -
                    depth * (1.0 / 6.0 - depth / 24.0))) : 1.0 - exp(-depth)) * (1.0 - opacity);
                vec3 gradient = gradient_to_world * vec3(
                    scalar_difference(read_voxel(p-x), read_voxel(p+x), voxel.x),
                    scalar_difference(read_voxel(p-y), read_voxel(p+y), voxel.x),
                    scalar_difference(read_voxel(p-z), read_voxel(p+z), voxel.x)
                );
                float facing = dot(gradient, gradient) > 1e-6 ?
                    max(dot(-normalize(gradient), light_dir), 0.0) : 0.0;
                vec3 shaded = material.rgb * (clinical_light.x + clinical_light.y * facing)
                    + clinical_light.z * pow(facing, clinical_light.w);
                total += clamp((shaded - 0.5) * contrast + 0.5 + brightness, 0.0, 1.0) * alpha;
                opacity += alpha;
                continue;
            }
            if (material.a < 0.0001) continue;
            if (preview == 0 && smoothing > 0.001) {
                material = tissue(smooth_voxel(p, voxel.x));
                if (material.a < 0.0001) continue;
            }
            float shade = 0.87;
            float shine = 0.0;
            if (preview == 0) {
                vec3 gradient = gradient_to_world * vec3(
                    extinction(p+x)-extinction(p-x),
                    extinction(p+y)-extinction(p-y),
                    extinction(p+z)-extinction(p-z)
                );
                float magnitude = length(gradient);
                if (magnitude > 0.001) {
                    vec3 normal = -gradient / magnitude;
                    shade = 0.42 + 0.65 * max(dot(normal, light_dir), 0.0);
                    vec3 half_angle = normalize(light_dir - world_dir);
                    shine = 0.14 * pow(max(dot(normal, half_angle), 0.0), 20.0);
                } else {
                    shade = 0.82;
                }
            }
            float alpha = (1.0 - exp(-material.a * transfer_domain.z * step_mm)) * (1.0 - opacity);
            total += clamp((material.rgb * shade + shine - 0.5) * contrast + 0.5 + brightness,
                0.0, 1.0) * alpha;
            opacity += alpha;
        }
    }
    if (mip != 0) {
        if (samples > 0.0) color = vec4(vec3(display_gray(
            mip == 2 ? valley : (mip == 3 ? sum / samples : peak))), 1.0);
    } else {
        if (windowed != 0 && opacity > 0.0) {
            vec3 linear = clamp(total / opacity, 0.0, 1.0);
            total = mix(12.92 * linear, 1.055 * pow(linear, vec3(1.0 / 2.4)) - 0.055,
                step(vec3(0.0031308), linear)) * opacity;
        }
        color = vec4(min(total, vec3(opacity)), opacity);
    }
}
