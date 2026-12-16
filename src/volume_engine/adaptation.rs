use std::time::{Duration, Instant};

use super::{resolution::FLOOR, settings::RenderQuality};
use crate::volume::Projection;

pub(crate) const RESTORE_DELAY: Duration = Duration::from_millis(200);
pub(crate) const LAST_TIER: u8 = 4;
pub(crate) const fn numerator(tier: u8) -> u32 {
    8 - tier as u32
}

pub(crate) fn scaled(base: u32, tier: u8) -> u32 {
    (((u64::from(base) * u64::from(numerator(tier)) + 4) / 8) as u32).max(FLOOR.min(base))
}

#[derive(Default)]
pub(crate) struct Boost {
    pub(crate) tier: u8,
    pub(crate) active: bool,
    pub(crate) transitions: u64,
    pub(crate) restore_ms: Option<f64>,
    last_input: Option<Instant>,
    previous: Option<Projection>,
    transition: Option<Instant>,
    average: Option<f64>,
    slow: u8,
    fast: u8,
}

impl Boost {
    pub(crate) fn update(
        &mut self,
        now: Instant,
        projection: Projection,
        enabled: bool,
    ) -> Option<Duration> {
        let view = Projection {
            interactive: false,
            ..projection
        };
        let changed = self.previous.replace(view) != Some(view);
        if enabled && projection.interactive && changed {
            self.last_input = Some(now);
        }
        let remaining = enabled
            .then(|| {
                RESTORE_DELAY
                    .checked_sub(now.saturating_duration_since(self.last_input?))
                    .filter(|delay| !delay.is_zero())
            })
            .flatten();
        self.active = remaining.is_some();
        if !self.active {
            if self.tier != 0 {
                self.transitions += 1;
            }
            self.tier = 0;
            self.clear_samples();
        }
        remaining
    }

    pub(crate) fn sample(&mut self, now: Instant, ms: f64, tier: u8, settings: RenderQuality) {
        if !settings.boost || !self.active || tier != self.tier || !ms.is_finite() || ms <= 0.0 {
            return;
        }
        let mean = self.average.map_or(ms, |mean| mean * 0.75 + ms * 0.25);
        self.average = Some(mean);
        let target = 1000.0 / f64::from(settings.boost_fps.clamp(15, 60));
        self.slow = if ms > target * 1.12 && mean > target * 1.12 {
            self.slow.saturating_add(1)
        } else {
            0
        };
        self.fast = if ms < target * 0.66 && mean < target * 0.66 {
            self.fast.saturating_add(1)
        } else {
            0
        };
        let since = self
            .transition
            .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let next = if self.slow >= 3 && since >= Duration::from_millis(100) {
            (tier + 1).min(LAST_TIER)
        } else if self.fast >= 6 && since >= Duration::from_millis(350) {
            tier.saturating_sub(1)
        } else {
            tier
        };
        if next != tier {
            self.tier = next;
            self.transitions += 1;
            self.transition = Some(now);
            self.clear_samples();
        }
    }

    fn clear_samples(&mut self) {
        self.average = None;
        self.slow = 0;
        self.fast = 0;
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct QualityContext {
    pub(crate) projection: Projection,
    pub(crate) requested_side: u32,
    pub(crate) fps: u8,
    pub(crate) enabled: bool,
    pub(crate) allow_volume: bool,
    pub(crate) ess: super::re2::ess::EssMode,
}

impl QualityContext {
    pub(crate) fn new(view: Projection, requested_side: u32, settings: RenderQuality) -> Self {
        Self {
            projection: Projection {
                camera: Default::default(),
                interactive: false,
                ..view
            },
            requested_side,
            fps: if matches!(settings.adaptive_fps, 15 | 20 | 30) {
                settings.adaptive_fps
            } else {
                20
            },
            enabled: settings.adaptive,
            allow_volume: settings.performance_volume,
            ess: settings.ess,
        }
    }
}

#[derive(Default)]
pub(crate) struct Adaptive {
    context: Option<QualityContext>,
    pub(crate) revision: u64,
    pub(crate) tier: u8,
    pub(crate) volume_tier: u8,
    pub(crate) pending_volume: Option<u8>,
    pub(crate) transitions: u64,
    pub(crate) observations: u32,
    pub(crate) reached: Option<bool>,
    pub(crate) reason: Option<&'static str>,
    limiting_side: u32,
    active_ms: f64,
    slow: u32,
    mean: f64,
}

impl Adaptive {
    pub(crate) fn update(&mut self, context: QualityContext) {
        if self.context != Some(context) {
            self.context = Some(context);
            self.revision += 1;
            self.pending_volume = None;
            self.tier = 0;
            self.reason = None;
            self.clear_observations();
        }
        if (!context.enabled || !context.allow_volume) && self.volume_tier != 0 {
            self.pending_volume = Some(0);
        }
    }

    pub(crate) fn base_side(&mut self, feasible: u32, requested: u32) -> u32 {
        self.limiting_side = scaled(requested, LAST_TIER).min(feasible);
        scaled(feasible, self.tier).max(self.limiting_side)
    }

    pub(crate) fn interactive_side(&self, base: u32, tier: u8) -> u32 {
        scaled(base, tier).max(self.limiting_side.min(base))
    }

    pub(crate) fn record(&mut self, ms: f64, revision: u64, base: u32) {
        let Some(context) = self.context else { return };
        if !ms.is_finite() || ms <= 0.0 || !context.enabled
            || revision != self.revision || self.pending_volume.is_some()
        {
            return;
        }
        let target = 1000.0 / f64::from(context.fps);
        self.active_ms += ms;
        self.observations = self.observations.saturating_add(1);
        self.slow += u32::from(ms > 1.15 * target);
        self.mean += (ms - self.mean) / f64::from(self.observations);
        // Accumulate completed work, not time spent looking at a cached image.
        if self.observations < 12 || self.active_ms < 5000.0 {
            return;
        }
        self.reached = Some(self.mean <= target);
        if u64::from(self.slow) * 4 >= u64::from(self.observations) * 3 && self.mean > 1.15 * target
        {
            if base > self.limiting_side && self.tier < LAST_TIER {
                self.tier += 1;
                self.revision += 1;
                self.transitions += 1;
                self.reason = Some("sustained_slow_passes");
                self.clear_observations();
            } else if context.allow_volume
                && self.volume_tier < LAST_TIER
                && self.reason != Some("volume_already_memory_limited")
            {
                self.pending_volume = Some(self.volume_tier + 1);
                self.reason = Some("performance_volume_requested");
                self.clear_observations();
            } else {
                if self.reason != Some("volume_already_memory_limited") {
                    self.reason = Some("quality_floor_reached");
                }
                self.clear_observations();
                self.reached = Some(false);
            }
        } else {
            let reached = self.reached;
            self.clear_observations();
            self.reached = reached;
        }
    }

    pub(crate) fn restore(&mut self) {
        self.revision += 1;
        self.tier = 0;
        self.pending_volume = (self.volume_tier != 0).then_some(0);
        self.reason = None;
        self.clear_observations();
    }

    pub(crate) fn clear_observations(&mut self) {
        self.observations = 0;
        self.active_ms = 0.0;
        self.slow = 0;
        self.mean = 0.0;
        self.reached = None;
    }
}

pub(crate) fn performance_dimensions(source: [usize; 3], tier: u8) -> [usize; 3] {
    source.map(|size| {
        if size <= 1 {
            return size;
        }
        let intervals = (size as u128 - 1) * u128::from(numerator(tier));
        (intervals.div_ceil(8) as usize + 1).min(size)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn projection() -> Projection {
        use crate::{
            lut::{Curve, Preset, Transfer},
            volume::{Camera, Crop, RenderStyle, Window},
        };
        let window = Window::linear(40.0, 400.0);
        Projection {
            camera: Camera::default(),
            style: RenderStyle::Vr,
            window,
            transfer: Transfer {
                preset: Preset::Gray,
                opacity: 1.0,
                shift: 0.0,
                window,
                curve: Curve::default(),
            },
            crop: Crop::default(),
            interactive: false,
            hide_support: false,
            smoothing: 0.75,
            profile: Default::default(),
            step_factor: 1.0,
            slab_mm: 0.0,
            brightness: 0.0,
            contrast: 1.0,
        }
    }

    #[test]
    fn adaptive_ignores_stale_work_and_stops_before_automatic_volume_changes() {
        let view = projection();
        let mut a = Adaptive::default();
        let context = QualityContext::new(view, 512, RenderQuality::default());
        a.update(context);
        let revision = a.revision;
        for _ in 0..15 {
            a.record(500.0, revision + 1, 512);
        }
        assert_eq!(a.observations, 0);
        let mut base = a.base_side(512, 512);
        for _ in 0..65 {
            a.record(500.0, a.revision, base);
            base = a.base_side(512, 512);
        }
        assert_eq!(base, 256);
        assert!(a.pending_volume.is_none());
        assert_eq!(a.reached, Some(false));
        a.update(QualityContext {
            allow_volume: true,
            ..context
        });
        let mut base = a.base_side(512, 512);
        for _ in 0..70 {
            a.record(500.0, a.revision, base);
            base = a.base_side(512, 512);
        }
        assert_eq!(a.pending_volume, Some(1));
        assert_eq!(
            performance_dimensions([512, 512, 551], LAST_TIER),
            [257, 257, 276]
        );
        assert_eq!(performance_dimensions([512, 1, 1], 0), [512, 1, 1]);
    }

    #[test]
    fn boost_rejects_spikes_and_restores_after_navigation() {
        let t = Instant::now();
        let mut b = Boost::default();
        let config = RenderQuality::default();
        let mut p = projection();
        assert_eq!(b.update(t, p, true), None);
        p.interactive = true;
        p.camera.yaw += 0.1;
        assert_eq!(b.update(t, p, true), Some(RESTORE_DELAY));
        b.sample(t, 800.0, 0, config);
        b.sample(t, 20.0, 0, config);
        assert_eq!(b.tier, 0);
        for _ in 0..3 {
            b.sample(t, 120.0, 0, config);
        }
        assert_eq!(b.tier, 1);
        assert_eq!(scaled(512, b.tier), 448);
        assert_eq!(scaled(256, LAST_TIER), 256);
        assert_eq!(scaled(128, LAST_TIER), 128);
        assert_eq!(
            b.update(t + Duration::from_millis(199), p, true),
            Some(Duration::from_millis(1))
        );
        assert_eq!(b.update(t + RESTORE_DELAY, p, true), None);
        assert_eq!(b.tier, 0);
        assert_eq!(b.transitions, 2);
    }
}
