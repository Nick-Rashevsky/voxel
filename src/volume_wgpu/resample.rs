use crate::volume::{Volume, VoxelPlane};

#[derive(Clone, Copy)]
pub(super) struct AxisSample {
    pub(super) low: usize,
    high: usize,
    high_weight: f32,
}

impl AxisSample {
    pub(super) fn at(source: usize, stored: usize, i: usize) -> Self {
        // Sizes come from the validated GPU grid. Use the exact integer
        // numerator to preserve integral positions and both endpoint centres.
        let denominator = stored.saturating_sub(1).max(1) as u64;
        let numerator = i as u64 * (source - 1) as u64;
        let low = (numerator / denominator) as usize;
        let remainder = numerator % denominator;
        Self {
            low,
            high: if remainder == 0 { low } else { low + 1 },
            high_weight: remainder as f32 / denominator as f32,
        }
    }

    fn taps(self) -> [(usize, f32); 2] {
        [
            (self.low, 1.0 - self.high_weight),
            (self.high, self.high_weight),
        ]
    }
}

pub(super) fn density<const MASKED: bool>(volume: &Volume, [x, y, z]: [AxisSample; 3]) -> [f32; 2] {
    let planes: [&VoxelPlane; 2] = [&volume.slices[z.low], &volume.slices[z.high]];
    let mut density = 0.0;
    let mut validity = 0.0;
    for (plane, (_, wz)) in planes.into_iter().zip(z.taps()) {
        for (row, wy) in y.taps() {
            let start = row * volume.size[0];
            for (column, wx) in x.taps() {
                let weight = wx * wy * wz;
                if weight == 0.0 {
                    continue;
                }
                let value = plane.values[start + column];
                if !MASKED || plane.contains_signal(value) {
                    density += weight * value;
                    validity += weight;
                }
            }
        }
    }
    [density, validity]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Geometry;
    use glam::Vec3;

    #[test]
    fn affine_ramp_and_padding_are_sampled_at_fractional_positions() {
        let volume = Volume::from_slices(
            [4, 3],
            (0..3)
                .map(|z| {
                    let values = (0..12)
                        .map(|i| (i % 4 + 8 * (i / 4) + 32 * z) as f32)
                        .collect();
                    (
                        Geometry {
                            origin: Vec3::new(0.2 * z as f32, 0.0, z as f32),
                            column: Vec3::X,
                            row: Vec3::Y,
                            spacing: [1.0; 2],
                        },
                        VoxelPlane {
                            values,
                            hu: true,
                            padding: Some([1.0, 1.0]),
                        },
                    )
                })
                .collect(),
            -1024.0,
            100.0,
        )
        .unwrap();
        let axis = |x, y, z| {
            [
                AxisSample::at(4, 3, x),
                AxisSample::at(3, 3, y),
                AxisSample::at(3, 3, z),
            ]
        };
        assert_eq!(density::<false>(&volume, axis(1, 2, 1)), [49.5, 1.0]);
        assert_eq!(density::<true>(&volume, axis(1, 0, 0)), [1.0, 0.5]);
        assert_eq!(density::<true>(&volume, axis(2, 2, 2)), [83.0, 1.0]);
    }
}
