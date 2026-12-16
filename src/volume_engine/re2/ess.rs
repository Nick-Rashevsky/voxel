use std::time::Instant;

use half::f16;
use serde::{Deserialize, Serialize};

use crate::i18n::tr;
#[cfg(test)]
use crate::lut::Transfer;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EssMode {
    #[default]
    Automatic,
    On,
    Off,
}

impl EssMode {
    pub const OPTIONS: [Self; 3] = [Self::Automatic, Self::On, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => tr("Авто", "Automatic"),
            Self::On => tr("Вкл.", "On"),
            Self::Off => tr("Выкл.", "Off"),
        }
    }
}

pub(crate) const DEFAULT_BRICK: usize = 8;

#[derive(Clone, Copy)]
struct Range {
    low: f32,
    high: f32,
    uncertain: bool,
}

impl Range {
    const EMPTY: Self = Self {
        low: f32::INFINITY,
        high: f32::NEG_INFINITY,
        uncertain: false,
    };

    fn add(&mut self, value: f32) {
        if value.is_finite() {
            self.low = self.low.min(value);
            self.high = self.high.max(value);
        } else {
            self.uncertain = true;
        }
    }

    fn extend(&mut self, rhs: Self) {
        self.low = self.low.min(rhs.low);
        self.high = self.high.max(rhs.high);
        self.uncertain |= rhs.uncertain;
    }
}

pub(crate) struct Builder {
    dimensions: [usize; 3],
    brick: usize,
    ranges: Vec<Range>,
    start: Instant,
    active_ms: f64,
}

pub(crate) struct Bounds {
    pub dimensions: [usize; 3],
    pub brick: usize,
    ranges: Vec<Range>,
    pub build_ms: f64,
    pub elapsed_ms: f64,
}

impl Builder {
    pub(crate) fn bytes(size: [usize; 3], brick: usize) -> Option<usize> {
        size.into_iter()
            .try_fold(1, |count: usize, n| count.checked_mul(n.div_ceil(brick)))
    }

    pub(crate) fn new(size: [usize; 3], brick: usize) -> Option<Self> {
        let start = Instant::now();
        let count = Self::bytes(size, brick)?;
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(count).ok()?;
        ranges.resize(count, Range::EMPTY);
        Some(Self {
            dimensions: size.map(|n| n.div_ceil(brick)),
            brick,
            ranges,
            start,
            active_ms: 0.0,
        })
    }

    pub(crate) fn add(
        &mut self,
        size: [usize; 3],
        z0: usize,
        channels: usize,
        scale: f32,
        values: &[f16],
    ) {
        let start = Instant::now();
        let [w, h, _] = size;
        let [bx, by, bz] = self.dimensions;
        // A sample in brick b spans [b*edge - 0.5, (b+1)*edge - 0.5).
        // Trilinear classification can touch exactly one extra voxel at
        // either face. Normal taps occur AFTER classification and cannot
        // change opacity. Expand on input, including across upload chunks.
        let edge = self.brick;
        let support = |i: usize, n: usize| {
            i.saturating_sub(1) / edge..=((i + 1) / edge).min(n - 1)
        };
        for (row, values) in values.chunks_exact(w * channels).enumerate() {
            let z = z0 + row / h;
            let y = row % h;
            for x in 0..bx {
                let left = (x * edge).saturating_sub(1);
                let right = ((x + 1) * edge + 1).min(w);
                let group = &values[left * channels..right * channels];
                let mut range = Range::EMPTY;
                for packed in group.chunks_exact(channels) {
                    let validity = if channels == 1 {
                        1.0
                    } else {
                        packed[1].to_f32()
                    };
                    if validity > 0.0 && validity <= 1.0 {
                        range.add(packed[0].to_f32() * scale / validity);
                    } else if validity != 0.0 || packed[0] != f16::ZERO {
                        range.uncertain = true;
                    }
                }
                for k in support(z, bz) {
                    for j in support(y, by) {
                        self.ranges[(k * by + j) * bx + x].extend(range);
                    }
                }
            }
        }
        self.active_ms += ms(start);
    }

    pub(crate) fn finish(self) -> Option<Bounds> {
        Some(Bounds {
            dimensions: self.dimensions,
            brick: self.brick,
            ranges: self.ranges,
            build_ms: self.active_ms,
            elapsed_ms: ms(self.start),
        })
    }
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct Occupancy {
    pub empty: usize,
    pub occupied: usize,
    pub update_ms: f64,
}

impl Bounds {
    pub(crate) fn count(&self) -> usize {
        self.ranges.len()
    }

    pub(crate) fn occupancy(&self, domain: [f32; 2], sigma: &[f16]) -> (Vec<u8>, Occupancy) {
        let start = Instant::now();
        let [low, high] = domain;
        let span = high - low;
        let width = sigma.len() - 1;
        let mut prefix = vec![0_u32; sigma.len() + 1];
        for (i, &sample) in sigma.iter().enumerate() {
            prefix[i + 1] = prefix[i] + u32::from(sample != f16::ZERO);
        }
        let grid: Vec<u8> = self
            .ranges
            .iter()
            .map(|range| {
                if range.uncertain || !span.is_finite() || span <= 0.0 {
                    return 1;
                }
                if range.low > range.high {
                    return 0;
                }
                // Bound f32 arithmetic, implementation precision in linear
                // sampling and the normalized-coverage divide. Cover neighboring
                // knots on both sides even at exact texel centers.
                let tolerance = 0.02 + range.low.abs().max(range.high.abs()) * 0.001;
                // The shader explicitly loads the endpoint when its saturated
                // transfer index is exactly 0 or the last knot. Only consider
                // this case when the whole guarded scalar interval saturates.
                if range.high + tolerance < low {
                    return u8::from(sigma[0] != f16::ZERO);
                }
                if range.low - tolerance > high {
                    return u8::from(sigma[width] != f16::ZERO);
                }
                let at = |s: f32| ((s - low) / span).clamp(0.0, 1.0) * width as f32;
                let a = (at(range.low - tolerance).floor() as usize).saturating_sub(1);
                let b = (at(range.high + tolerance).ceil() as usize + 1).min(width);
                u8::from(prefix[a] != prefix[b + 1])
            })
            .collect();
        let empty = grid.iter().filter(|&&b| b == 0).count();
        let stats = Occupancy {
            empty,
            occupied: grid.len() - empty,
            update_ms: ms(start),
        };
        (grid, stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lut::{Curve, Preset},
        volume::Window,
    };

    fn transfer() -> Transfer {
        Transfer {
            preset: Preset::Gray,
            opacity: 1.0,
            shift: 0.0,
            window: Window::linear(50.0, 100.0),
            curve: Curve::default(),
        }
    }

    #[test]
    fn halo_and_entire_interval_cover_narrow_peaks_and_partial_bricks() {
        for brick in [4, 8, 16, 32] {
            let dims = [3 * brick + 1, 1, 1];
            let mut values = vec![f16::ZERO; dims[0]];
            values[brick] = f16::from_f32(100.0);
            let mut b = Builder::new(dims, brick).unwrap();
            b.add(dims, 0, 1, 1.0, &values);
            let bounds = b.finish().unwrap();
            let mut sigma = [f16::ZERO; 9];
            sigma[4] = f16::ONE;
            let (occupied, stats) = bounds.occupancy(transfer().domain(), &sigma);
            assert_eq!(occupied, [1, 1, 0, 0]);
            assert_eq!(stats.empty, 2);
            let (empty, _) = bounds.occupancy(transfer().domain(), &[f16::ZERO; 5]);
            assert_eq!(empty, [0; 4]);
        }
    }

    #[test]
    fn corner_halo_crosses_chunks_without_expanding_a_whole_brick() {
        let size = [17; 3];
        let mut b = Builder::new(size, 8).unwrap();
        for z in 0..17 {
            let mut plane = vec![f16::ZERO; 17 * 17 * 2];
            if z == 8 {
                let i = (8 * 17 + 8) * 2;
                plane[i] = f16::from_f32(25.);
                plane[i + 1] = f16::from_f32(0.5);
            }
            b.add(size, z, 2, 1., &plane);
        }
        let bounds = b.finish().unwrap();
        for (i, range) in bounds.ranges.iter().enumerate() {
            let touches = i % 3 < 2 && i / 3 % 3 < 2 && i / 9 < 2;
            assert_eq!(range.high == 50., touches);
        }
    }

    #[test]
    fn moving_wbvr_window_reveals_occupied_neighbor_across_brick_face() {
        use crate::lut::{MaterialCurve, Windowed, window_domain};
        let size = [32, 1, 1];
        let mut b = Builder::new(size, 8).unwrap();
        let mut values = vec![f16::from_f32(-1000.0); 32];
        values[8] = f16::from_f32(180.0);
        b.add(size, 0, 1, 1.0, &values);
        let bounds = b.finish().unwrap();
        let sigma: Vec<_> = MaterialCurve::Windowed(Windowed::HighestDensity).table().iter()
            .map(|rgba| f16::from_f32(rgba[3])).collect();
        let grid = |center| bounds.occupancy(window_domain(Window::linear(center, 400.0)), &sigma).0;
        assert_eq!(grid(500.0), [0, 0, 0, 0]);
        assert_eq!(grid(40.0), [1, 1, 0, 0]);
    }

    #[test]
    fn saturated_domain_uses_only_the_exact_endpoint() {
        let dims = [1, 1, 1];
        let mut b = Builder::new(dims, 8).unwrap();
        b.add(dims, 0, 1, 1.0, &[f16::from_f32(-1024.0)]);
        let bounds = b.finish().unwrap();
        let sigma = [f16::ZERO, f16::ONE, f16::ONE];
        assert_eq!(bounds.occupancy(transfer().domain(), &sigma).0, [0]);
        assert_eq!(bounds.occupancy(transfer().domain(), &[f16::ONE; 3]).0, [1]);
    }

    #[test]
    fn validity_bounds_divide_by_coverage_and_fail_closed_on_invalid_encoding() {
        let dims = [1, 1, 1];
        let mut b = Builder::new(dims, 4).unwrap();
        b.add(dims, 0, 2, 1.0, &[f16::from_f32(25.0), f16::from_f32(0.5)]);
        let bounds = b.finish().unwrap();
        assert_eq!(bounds.ranges[0].low, 50.0);
        let mut b = Builder::new(dims, 4).unwrap();
        b.add(dims, 0, 2, 1.0, &[f16::ONE, f16::ZERO]);
        assert_eq!(
            b.finish().unwrap().occupancy(transfer().domain(), &[f16::ZERO; 2]).0,
            [1]
        );
    }
}
