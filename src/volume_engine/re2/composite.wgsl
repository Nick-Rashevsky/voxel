@group(0) @binding(5) var linear_image: texture_2d<f32>;
@group(0) @binding(6) var<uniform> sample_bounds: vec4f;
@group(0) @binding(8) var<uniform> render_extent: vec4f;
override srgb_attachment: bool = false;

@fragment
fn composite_optical(input: Vertex) -> @location(0) vec4f {
    if all(sample_bounds.zw < vec2f(1.0)) && distance(input.uv, vec2f(0.5)) > 0.5 {
        discard;
    }
    // Clamp to the viewport's outermost texel centres before filtering.
    let extent = max(vec2f(1.0), render_extent.xy);
    let at = (sample_bounds.xy + input.uv * sample_bounds.zw) * extent;
    let pixel = clamp(at, vec2f(0.5), extent - 0.5);
    let color = textureSampleLevel(linear_image, linear_sampler,
        pixel / vec2f(textureDimensions(linear_image)), 0.0);
    if render_extent.z != 0.0 {
        return display_color(color, srgb_attachment);
    }
    if srgb_attachment {
        let rgb = select(color.rgb / 12.92, pow((color.rgb + 0.055) / 1.055, vec3f(2.4)),
            color.rgb > vec3f(0.04045));
        return vec4f(rgb, color.a);
    }
    return color;
}
