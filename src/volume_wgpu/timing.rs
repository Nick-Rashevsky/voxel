use std::{collections::VecDeque, time::Instant};

use super::*;

pub(super) struct Flight {
    done: Arc<Mutex<Option<Instant>>>,
    started: Instant,
    timestamp: bool,
    tier: u8,
    interactive: bool,
    restore: bool,
    interactive_profile: bool,
    quality_revision: u64,
    base: u32,
    side: u32,
}

impl Desktop {
    pub(super) fn collect_timing(&mut self, timer: Option<&Timer>) -> bool {
        let Some(flight) = self.flight.as_ref() else {
            return true;
        };
        let Some(ended) = *flight
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        else {
            return false;
        };
        if flight.timestamp && timer.is_some_and(|t| t.pending.load(Ordering::Acquire)) {
            return false;
        }
        let flight = self.flight.take().expect("finished render");
        self.completed_frames += 1;
        let wall = ended
            .saturating_duration_since(flight.started)
            .as_secs_f64()
            * 1000.0;
        let gpu_ms = flight
            .timestamp
            .then(|| timer.and_then(Timer::ms))
            .flatten()
            .map(f64::from);
        if flight.interactive_profile {
            self.motion.complete(
                ended,
                flight.side,
                flight.base,
                if self.warmup == 0 { gpu_ms } else { None },
            );
        } else if !flight.interactive {
            self.motion.finish(
                ended,
                self.dropped_frames,
                self.render_quality.boost_fps,
            );
        }
        let (ms, gpu) = if flight.timestamp {
            let Some(ms) = gpu_ms else { return true };
            (ms, true)
        } else {
            (wall, false)
        };
        if flight.restore {
            self.boost.restore_ms = Some(wall);
        }
        if self.warmup != 0 {
            self.warmup -= 1;
            return true;
        }
        if !ms.is_finite() || ms <= 0.0 {
            return true;
        }
        self.history.record(
            ms,
            gpu,
            ended,
            (
                flight.side,
                flight.interactive_profile,
                flight.quality_revision,
            ),
        );
        if flight.interactive {
            self.boost
                .sample(ended, ms, flight.tier, self.render_quality);
        } else if !flight.interactive_profile {
            self.adaptive
                .record(ms, flight.quality_revision, flight.base);
        }
        true
    }

    pub(super) fn track_render(
        &mut self,
        encoder: &CommandEncoder,
        repaint: &eframe::egui::Context,
        timestamp: bool,
        restore: bool,
        interactive_profile: bool,
    ) {
        let done = Arc::new(Mutex::new(None));
        let report = done.clone();
        let repaint = repaint.clone();
        let started = Instant::now();
        encoder.on_submitted_work_done(move || {
            *report
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
            repaint.request_repaint();
        });
        self.flight = Some(Flight {
            done,
            started,
            timestamp,
            interactive: self.boost.active,
            tier: self.boost.tier,
            restore,
            interactive_profile,
            quality_revision: self.adaptive.revision,
            base: self.output_base,
            side: self.output_current,
        });
        self.rendered_frames += 1;
        self.last_deferred = None;
    }
}

#[derive(Default)]
pub(super) struct History {
    pub(super) values: VecDeque<(f64, Instant)>,
    pub(super) gpu: bool,
    context: Option<(u32, bool, u64)>,
}

impl History {
    fn record(&mut self, ms: f64, gpu: bool, at: Instant, context: (u32, bool, u64)) {
        if self.gpu != gpu || self.context != Some(context) {
            self.values.clear();
            self.gpu = gpu;
            self.context = Some(context);
        }
        if self.values.len() >= 32 {
            self.values.pop_front();
        }
        self.values.push_back((ms, at));
    }

    pub(super) fn percentile(&self, percent: usize) -> Option<f64> {
        if self.values.is_empty() {
            return None;
        }
        let mut values: Vec<_> = self.values.iter().map(|(ms, _)| *ms).collect();
        values.sort_by(f64::total_cmp);
        Some(values[(percent * values.len()).div_ceil(100) - 1])
    }
}

#[derive(Default)]
pub(super) struct Motion {
    previous: Option<Projection>,
    current: Option<MotionWindow>,
    pub(super) last: Option<MotionReport>,
}

struct MotionWindow {
    began: Instant,
    last_input: Instant,
    first_completion: Option<Instant>,
    last_completion: Option<Instant>,
    initial_dropped: u64,
    completed: u64,
    min_side: u32,
    min_scale: f64,
    gpu: VecDeque<f64>,
}

#[derive(serde::Serialize)]
pub(super) struct MotionReport {
    duration_ms: f64,
    completion_interval_ms: Option<f64>,
    completed_unique_render_updates: u64,
    actual_render_update_rate: Option<f64>,
    gpu_pass_median_ms: Option<f64>,
    gpu_pass_p95_ms: Option<f64>,
    timing_sample_count: usize,
    minimum_render_side: Option<u32>,
    minimum_scale: Option<f64>,
    target_fps: u8,
    target_reached: Option<bool>,
    quality_restoration_latency_ms: f64,
    dropped_requests: u64,
}

impl Motion {
    pub(super) fn input(&mut self, view: Projection, at: Instant, dropped: u64) {
        let key = Projection {
            interactive: false,
            ..view
        };
        let changed = self.previous.replace(key) != Some(key);
        if view.interactive && changed {
            let window = self.current.get_or_insert_with(|| MotionWindow {
                began: at,
                last_input: at,
                first_completion: None,
                last_completion: None,
                initial_dropped: dropped,
                completed: 0,
                min_side: u32::MAX,
                min_scale: 1.0,
                gpu: VecDeque::new(),
            });
            window.last_input = at;
        }
    }

    pub(super) fn reset_current(&mut self) {
        self.current = None;
        self.previous = None;
    }

    fn complete(
        &mut self,
        at: Instant,
        side: u32,
        base: u32,
        gpu_ms: Option<f64>,
    ) {
        let Some(window) = &mut self.current else {
            return;
        };
        window.first_completion.get_or_insert(at);
        window.last_completion = Some(at);
        window.completed += 1;
        window.min_side = window.min_side.min(side);
        window.min_scale = window
            .min_scale
            .min(f64::from(side) / f64::from(base.max(1)));
        if let Some(ms) = gpu_ms.filter(|ms| ms.is_finite() && *ms > 0.0) {
            if window.gpu.len() == 64 {
                window.gpu.pop_front();
            }
            window.gpu.push_back(ms);
        }
    }

    fn finish(
        &mut self,
        at: Instant,
        dropped: u64,
        target: u8,
    ) {
        let Some(window) = self.current.take() else {
            return;
        };
        let span = window
            .first_completion
            .zip(window.last_completion)
            .map(|(first, last)| last.saturating_duration_since(first).as_secs_f64());
        let rate = span
            .filter(|&seconds| seconds > 0.0 && window.completed > 1)
            .map(|seconds| (window.completed - 1) as f64 / seconds);
        let mut gpu: Vec<_> = window.gpu.into_iter().collect();
        gpu.sort_by(f64::total_cmp);
        let percentile =
            |p: usize| (!gpu.is_empty()).then(|| gpu[(p * gpu.len()).div_ceil(100) - 1]);
        self.last = Some(MotionReport {
            duration_ms: window
                .last_input
                .saturating_duration_since(window.began)
                .as_secs_f64()
                * 1000.0,
            completion_interval_ms: span.map(|seconds| seconds * 1000.0),
            completed_unique_render_updates: window.completed,
            actual_render_update_rate: rate,
            gpu_pass_median_ms: percentile(50),
            gpu_pass_p95_ms: percentile(95),
            timing_sample_count: gpu.len(),
            minimum_render_side: (window.min_side != u32::MAX).then_some(window.min_side),
            minimum_scale: (window.completed > 0).then_some(window.min_scale),
            target_fps: target,
            target_reached: rate.map(|rate| rate >= f64::from(target)),
            quality_restoration_latency_ms: at
                .saturating_duration_since(window.last_input)
                .as_secs_f64()
                * 1000.0,
            dropped_requests: dropped.saturating_sub(window.initial_dropped),
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub(super) struct PassQuality {
    pub(super) interactive: bool,
    pub(super) step_factor: f32,
    pub(super) smoothing: f32,
    pub(super) gradient: GradientMethod,
}

impl PassQuality {
    pub(super) fn resolve(view: Projection, gradient: GradientMethod, boost: Option<u8>) -> Self {
        let detail = boost.is_some();
        let tier = boost.unwrap_or_default();
        Self {
            interactive: view.interactive || detail,
            step_factor: if detail {
                view.step_factor * if tier >= 2 { 1.3 } else { 1.1 }
            } else {
                view.step_factor
            },
            smoothing: if tier == 0 { view.smoothing } else { 0.0 },
            gradient: if tier >= 2 && gradient == GradientMethod::Central {
                GradientMethod::OneSided
            } else {
                gradient
            },
        }
    }

    pub(super) fn apply(self, view: Projection) -> Projection {
        Projection {
            interactive: self.interactive,
            step_factor: self.step_factor,
            smoothing: self.smoothing,
            ..view
        }
    }
}

#[derive(Default)]
pub(super) struct Presentations {
    frames: VecDeque<(u64, Instant)>,
}

impl Presentations {
    pub(super) fn record(&mut self, serial: u64) {
        let now = Instant::now();
        if self.frames.len() == 64 {
            self.frames.pop_front();
        }
        self.frames.push_back((serial, now));
    }

    pub(super) fn rates(&self) -> [Option<f64>; 2] {
        let Some((_, tail)) = self.frames.back() else {
            return [None; 2];
        };
        let latest = tail.elapsed();
        if latest > Duration::from_secs(2) {
            return [None; 2];
        }
        let mut recent = self
            .frames
            .iter()
            .filter(|(_, now)| tail.saturating_duration_since(*now) <= Duration::from_secs(2));
        let Some(&(first_id, first)) = recent.next() else {
            return [None; 2];
        };
        let elapsed = tail.saturating_duration_since(first).as_secs_f64();
        if elapsed <= 0.0 {
            return [None; 2];
        }
        let mut updates = 0u32;
        let mut frames = 0u32;
        let mut previous = first_id;
        for &(serial, _) in recent {
            updates += u32::from(serial != previous);
            frames += 1;
            previous = serial;
        }
        [
            Some(f64::from(frames) / elapsed),
            Some(f64::from(updates) / elapsed),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lut::{Curve, Preset, Transfer},
        volume::{Camera, Crop, Window},
    };

    #[test]
    fn interaction_derives_work_without_modifying_static_parameters() {
        let window = Window::linear(40., 400.);
        let view = Projection {
            camera: Camera::default(),
            style: RenderStyle::Vr,
            window,
            transfer: Transfer {
                preset: Preset::Bone,
                window,
                curve: Curve::default(),
                opacity: 1.0,
                shift: 0.0,
            },
            crop: Crop::default(),
            interactive: false,
            hide_support: false,
            smoothing: 0.5,
            profile: Profile::Basic,
            step_factor: 1.25,
            slab_mm: 0.,
            brightness: 0.0,
            contrast: 1.0,
        };
        let motion = PassQuality::resolve(view, GradientMethod::Central, Some(2));
        assert!(motion.interactive && motion.step_factor > view.step_factor);
        assert_eq!(motion.smoothing, 0.0);
        assert_eq!(motion.gradient, GradientMethod::OneSided);
        let restored = PassQuality::resolve(view, GradientMethod::Central, None).apply(view);
        assert!(restored == view);
    }
}
