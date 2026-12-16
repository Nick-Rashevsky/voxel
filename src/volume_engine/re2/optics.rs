use half::f16;
use wgpu::*;

use crate::lut::{MaterialCurve, TABLE_SIZE, linear_channel};

pub(super) const TABLE_EXTENT: Extent3d = Extent3d {
    width: TABLE_SIZE as u32,
    height: 1,
    depth_or_array_layers: 1,
};
pub(super) const TABLE_FORMAT: TextureFormat = TextureFormat::Rgba16Float;
pub(crate) const TABLE_BYTES: usize = TABLE_SIZE * 8;

pub(super) fn encode_material([r, g, b, extinction]: [f32; 4]) -> [f16; 4] {
    // The historical A channel already entered the exponent multiplied
    // by distance in mm. Preserve its numerical extinction scale.
    let sigma = if extinction.is_finite() {
        extinction.max(0.0).min(f16::MAX.to_f32())
    } else {
        0.0
    };
    [
        linear_channel(r),
        linear_channel(g),
        linear_channel(b),
        sigma,
    ]
    .map(f16::from_f32)
}

pub(super) fn create_table(device: &Device) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: Some("Voxel RE2 linear material and extinction lookup"),
        size: TABLE_EXTENT,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TABLE_FORMAT,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub(super) fn write_table(queue: &Queue, texture: &Texture, transfer: MaterialCurve) {
    let entries: Vec<_> = transfer.table().into_iter().map(encode_material).collect();
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&entries),
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(TABLE_BYTES as u32),
            rows_per_image: Some(1),
        },
        TABLE_EXTENT,
    );
}
