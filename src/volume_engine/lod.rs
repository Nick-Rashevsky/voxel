use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::volume::Volume;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Native,
    Median1,
    Median2,
    Median3,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pool {
    #[default]
    Average,
    Maximum,
    Minimum,
    Hybrid,
}

impl Pool {
    pub fn label(self) -> &'static str {
        use crate::i18n::tr;
        match self {
            Self::Average => tr("Среднее", "Average"),
            Self::Maximum => tr("Максимум", "Maximum"),
            Self::Minimum => tr("Минимум", "Minimum"),
            Self::Hybrid => tr("Гибрид", "Hybrid"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub mode: Mode,
    pub custom_mm: f32,
    pub pool: Pool,
    pub hybrid: u8,
    pub jitter: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Native,
            custom_mm: 1.0,
            pool: Pool::Average,
            hybrid: 75,
            jitter: false,
        }
    }
}

impl Settings {
    pub fn sanitized(mut self) -> Self {
        if !self.custom_mm.is_finite() || !(0.05..=30.0).contains(&self.custom_mm) {
            self.custom_mm = Self::default().custom_mm;
            if self.mode == Mode::Custom {
                self.mode = Mode::Native;
            }
        }
        self.hybrid = self.hybrid.min(100);
        self
    }

    pub fn plan(self, volume: &Volume) -> Option<Plan> {
        Plan::new(volume.size[2], volume.spacing(), self.sanitized())
    }
}

/// All Z intervals use source voxel cells, with endpoints measured from the
/// leading cell boundary. The last boundary is always exactly source_layers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    pub source_layers: usize,
    pub layers: usize,
    pub requested_mm: f32,
    pub actual_mm: f32,
    pub pool: Pool,
    pub hybrid: u8,
}

impl Plan {
    pub fn new(source_layers: usize, spacing: Vec3, settings: Settings) -> Option<Self> {
        if !spacing.is_finite() || spacing.min_element() <= 0.0 || source_layers <= 1 {
            return None;
        }
        let mut ordered = spacing.to_array();
        ordered.sort_by(f32::total_cmp);
        let requested_mm = match settings.mode {
            Mode::Native => return None,
            Mode::Median1 => ordered[1],
            Mode::Median2 => ordered[1] * 2.0,
            Mode::Median3 => ordered[1] * 3.0,
            Mode::Custom => settings.custom_mm,
        }
        .max(spacing.z);
        let span = source_layers as f64 * f64::from(spacing.z);
        let layers = (span / f64::from(requested_mm)).round().clamp(1.0, source_layers as f64) as usize;
        (layers < source_layers).then_some(Self {
            source_layers,
            layers,
            requested_mm,
            actual_mm: (span / layers as f64) as f32,
            pool: settings.pool,
            hybrid: if settings.pool == Pool::Hybrid { settings.hybrid } else { 0 },
        })
    }

    pub fn ratio(self) -> f64 {
        self.source_layers as f64 / self.layers as f64
    }

    pub fn weights(self, layer: usize) -> impl Iterator<Item = (usize, f64)> {
        let start = layer as f64 * self.ratio();
        let end = if layer + 1 == self.layers {
            self.source_layers as f64
        } else {
            (layer + 1) as f64 * self.ratio()
        };
        (start.floor() as usize..end.ceil() as usize).filter_map(move |z| {
            let overlap = end.min((z + 1) as f64) - start.max(z as f64);
            (overlap > 0.0).then_some((z, overlap))
        })
    }

    /// The scalar is premultiplied by coverage for subsequent filtering.
    pub fn pooled(self, weights: &[(usize, f64)], sample: impl Fn(usize) -> Option<f32>) -> [f32; 2] {
        let mut sum = 0.0;
        let mut weight = 0.0;
        let mut minimum = f32::INFINITY;
        let mut maximum = f32::NEG_INFINITY;
        for &(z, overlap) in weights {
            if let Some(value) = sample(z).filter(|value| value.is_finite()) {
                sum += f64::from(value) * overlap;
                weight += overlap;
                minimum = minimum.min(value);
                maximum = maximum.max(value);
            }
        }
        if weight == 0.0 {
            return [0.0; 2];
        }
        let average = sum / weight;
        let value = match self.pool {
            Pool::Average => average,
            Pool::Maximum => f64::from(maximum),
            Pool::Minimum => f64::from(minimum),
            Pool::Hybrid => average + (f64::from(maximum) - average) * f64::from(self.hybrid) / 100.0,
        };
        let coverage = (weight / self.ratio()).min(1.0);
        [(value * coverage) as f32, coverage as f32]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_modes_cover_odd_volume_without_upscaling() {
        let spacing = Vec3::new(0.471, 0.471, 0.300);
        for (mode, layers) in [(Mode::Median1, 351), (Mode::Median2, 175), (Mode::Median3, 117)] {
            let plan = Plan::new(551, spacing, Settings { mode, ..Settings::default() }).unwrap();
            assert_eq!(plan.layers, layers);
            assert!((plan.layers as f32 * plan.actual_mm - 551.0 * spacing.z).abs() < 0.0001);
            let mut covered = vec![0.0; 551];
            for z in 0..plan.layers {
                for (i, weight) in plan.weights(z) { covered[i] += weight; }
            }
            assert!(covered.iter().all(|weight| (weight - 1.0).abs() < 1e-8));
        }
        assert!(Plan::new(551, spacing, Settings::default()).is_none());
        assert!(Plan::new(1, spacing, Settings { mode: Mode::Median3, ..Settings::default() }).is_none());
        assert!(Plan::new(5, Vec3::new(0.1, 0.1, 1.0), Settings { mode: Mode::Median3, ..Settings::default() }).is_none());
    }

    #[test]
    fn weights_padding_and_hybrid_endpoints_match_analytic_values() {
        let mut plan = Plan::new(5, Vec3::ONE, Settings { mode: Mode::Custom, custom_mm: 2.5, ..Settings::default() }).unwrap();
        let weights = plan.weights(1).collect::<Vec<_>>();
        assert_eq!(weights, [(2, 0.5), (3, 1.0), (4, 1.0)]);
        let sample = |z| [None, None, Some(-200.0), None, Some(1000.0)][z];
        let value = |p: Plan| p.pooled(&weights, sample);
        assert_eq!(value(plan), [360.0, 0.6]);
        plan.pool = Pool::Hybrid;
        assert_eq!(value(plan), [360.0, 0.6]);
        plan.hybrid = 100;
        assert_eq!(value(plan), [600.0, 0.6]);
        plan.hybrid = 75;
        assert_eq!(value(plan), [540.0, 0.6]);
        plan.pool = Pool::Minimum;
        assert_eq!(value(plan), [-120.0, 0.6]);
        assert_eq!(plan.pooled(&weights, |_| None), [0.0; 2]);
    }
}
