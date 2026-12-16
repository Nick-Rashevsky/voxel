// Canonical segment optics in millimetres. Keep the primary and future
// secondary integrators on the same Material and Segment contract.
const MAX_OPTICAL_DEPTH: f32 = 80.0;
const OPTICS_MAX_F32: f32 = 3.402823466e38;

struct Material {
    color_linear: vec3f,
    extinction_per_mm: f32,
}

struct Segment {
    opacity: f32,
    transmittance: f32,
}

fn extinction_from_reference(alpha: f32, reference_mm: f32) -> f32 {
    if !(alpha > 0.0 && alpha <= 1.0 && reference_mm > 0.0 && reference_mm <= OPTICS_MAX_F32) {
        return 0.0;
    }
    if alpha == 1.0 {
        return min(MAX_OPTICAL_DEPTH / reference_mm, OPTICS_MAX_F32);
    }
    var depth: f32;
    if alpha < 0.03125 {
        // Four terms of -log1p(-a), which WGSL does not provide.
        depth = alpha * (1.0 + alpha * (0.5 + alpha * (1.0/3.0 + alpha * 0.25)));
    } else {
        depth = -log(1.0 - alpha);
    }
    return min(depth / reference_mm, OPTICS_MAX_F32);
}

fn scaled_extinction(sigma: f32, weight: f32) -> f32 {
    if !(sigma > 0.0 && sigma <= OPTICS_MAX_F32 && weight > 0.0 && weight <= OPTICS_MAX_F32) {
        return 0.0;
    }
    return min(sigma * weight, OPTICS_MAX_F32);
}

fn segment_optics(sigma: f32, length_mm: f32) -> Segment {
    if !(sigma > 0.0 && sigma <= OPTICS_MAX_F32 && length_mm > 0.0 && length_mm <= OPTICS_MAX_F32) {
        return Segment(0.0, 1.0);
    }
    let depth = sigma * length_mm;
    if depth < 0.03125 {
        // -expm1(-depth) through order 4. In the rest of the domain
        // compute exp once and retain the transmitted fraction.
        let alpha = depth * (1.0 - depth * (0.5 - depth * (1.0/6.0 - depth/24.0)));
        return Segment(alpha, 1.0 - alpha);
    }
    if depth >= MAX_OPTICAL_DEPTH { return Segment(1.0, 0.0); }
    let transmitted = exp(-depth);
    return Segment(1.0 - transmitted, transmitted);
}

struct Accumulation {
    color_linear: vec3f,
    transmittance: f32,
    opacity: f32,
}

fn accumulate(ray: Accumulation, segment: Segment, color: vec3f) -> Accumulation {
    let visible = ray.transmittance * segment.opacity;
    let opacity = min(ray.opacity + visible, 1.0);
    // Complement of accumulated opacity preserves sums of individually
    // sub-ULP absorptions. The product retains precision near saturation.
    let transmitted = select(ray.transmittance * segment.transmittance, 1.0 - opacity, opacity < 0.5);
    return Accumulation(ray.color_linear + visible * color, transmitted, opacity);
}

fn display_color(color: vec4f, srgb_attachment: bool) -> vec4f {
    if srgb_attachment || color.a <= 0.0 { return color; }
    let linear = clamp(color.rgb / color.a, vec3f(0.0), vec3f(1.0));
    let encoded = select(
        linear * 12.92, 1.055 * pow(linear, vec3f(1.0/2.4)) - 0.055,
        linear > vec3f(0.0031308),
    );
    return vec4f(encoded * color.a, color.a);
}
