#[cfg(not(target_os = "android"))]
pub(crate) mod benchmark;
#[cfg(not(target_os = "android"))]
mod inspector;

#[cfg(not(target_os = "android"))]
mod memory;
#[cfg(not(target_os = "android"))]
mod output;
#[cfg(not(target_os = "android"))]
mod post;
#[cfg(not(target_os = "android"))]
mod resample;
#[cfg(not(target_os = "android"))]
mod timing;

use crate::lut::{MaterialCurve, TABLE_SIZE, linear_channel};
#[cfg(test)]
use crate::lut::{Curve, Preset};
use crate::volume::{Projection, RenderStyle, Volume};
use crate::volume_engine::{
    Capabilities, Profile,
    surface::{Surface, Vertex},
};
#[cfg(not(target_os = "android"))]
use crate::volume_engine::{
    adaptation::{self, Adaptive, Boost, QualityContext},
    lod,
    re2::{self, Experimental, GradientMethod, Lighting, Sampling},
    resolution,
    settings::RenderQuality,
    switching::{Controller, Failure, Prepare, SceneKey, Status},
};
use anyhow::{Context as _, Result, bail, ensure};
use dicom_pixeldata::VoiLutFunction;
use eframe::{
    egui::{PaintCallback, PaintCallbackInfo, Rect},
    egui_wgpu::{Callback, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor},
};
use glam::Vec3;
use half::f16;
use rayon::prelude::*;
use std::{
    mem::size_of,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
use wgpu::*;

const TARGET_FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const UPLOAD_CHUNK_BYTES: usize = 8 * 1024 * 1024;

pub struct Renderer {
    projection: RenderPipeline,
    advanced: Option<RenderPipeline>,
    composite: RenderPipeline,
    mesh_pipeline: RenderPipeline,
    mesh_binding: BindGroup,
    mesh: Option<(Arc<Surface>, Buffer)>,
    volume_layout: BindGroupLayout,
    caps: Capabilities,
    sampler: Sampler,
    lut: Texture,
    empty_mask: Texture,
    params: Buffer,
    display_params: [Buffer; 2],
    targets: [Target; 3],
    scene: Option<Scene>,
    upload: Option<Upload>,
    preset: Option<MaterialCurve>,
    rendered: Option<Projection>,
    profile: Option<Metrics>,
    timer: Option<Timer>,
    #[cfg(not(target_os = "android"))]
    desktop: Desktop,
}

#[cfg(not(target_os = "android"))]
struct Desktop {
    device: Device,
    adapter: Adapter,
    lost: Arc<AtomicBool>,
    draw_generation: Option<u64>,
    controller: Controller<Experimental>,
    gradient: GradientMethod,
    lighting: Lighting,
    surface_format: TextureFormat,
    prepare_ms: Option<f64>,
    pipeline_cache: Option<re2::PipelineSet>,
    pipeline_compilations: u64,
    benchmark_memory_limit: Option<usize>,
    render_quality: RenderQuality,
    output: Option<output::Output>,
    output_params: Buffer,
    output_base: u32,
    output_current: u32,
    output_display: u32,
    effect: post::Effect,
    post_accounted: usize,
    post_failure: Option<&'static str>,
    post_allocations: u64,
    boost: Boost,
    adaptive: Adaptive,
    performance_generation: Option<u64>,
    flight: Option<timing::Flight>,
    warmup: u8,
    history: timing::History,
    motion: timing::Motion,
    completed_frames: u64,
    rendered_frames: u64,
    pass_id: u64,
    pass_engine: Option<bool>,
    measure_all_passes: bool,
    applied_quality: Option<timing::PassQuality>,
    presentations: Mutex<timing::Presentations>,
    last_presented: std::sync::atomic::AtomicU64,
    cached_presentations: std::sync::atomic::AtomicU64,
    ray_step: Option<[f32; 2]>,
    last_target_transition_peak: Option<usize>,
    deferred_frames: u64,
    dropped_frames: u64,
    last_deferred: Option<Projection>,
    output_accounted: usize,
    output_limit: Option<&'static str>,
    output_allocations: u64,
    viewport_side: u32,
    viewport_scale: f32,
    initial_driver_memory: memory::DriverMemory,
    legacy_scalar_limit: Option<usize>,
    volume_plan: Option<VolumePlan>,
    warm_scene: Option<(Scene, VolumePlan)>,
    governor: crate::volume_engine::governor::Governor,
    brick_edge: usize,
    measure_ess: bool,
    recovery_generation: Option<u64>,
    lod_rejected: Option<(u64, lod::Plan)>,
    retry_scalar_limit: Option<usize>,
    retry_count: u8,
    allocation_failures: u64,
    scene_failed: bool,
    retire_upload: bool,
    retirement: Option<Arc<AtomicBool>>,
    #[cfg(test)]
    fault: Option<Failure>,
}

#[cfg(not(target_os = "android"))]
struct VolumePlan {
    bytes: memory::Allocation,
    source_size: [usize; 3],
    output_reserve: usize,
    ess_reserve: usize,
    gpu_size: Option<[usize; 3]>,
    lod: Option<lod::Plan>,
    source_basis: glam::Mat3,
    grid: Option<std::result::Result<re2::Grid, re2::GridError>>,
}

struct Target {
    view: TextureView,
    display: [BindGroup; 2],
    depth: TextureView,
}

struct Scene {
    generation: u64,
    #[cfg(not(target_os = "android"))]
    upload_id: u64,
    #[cfg(not(target_os = "android"))]
    volume: std::sync::Weak<Volume>,
    #[cfg(not(target_os = "android"))]
    bricks: Option<Arc<re2::ess::Bounds>>,
    voxels: TextureView,
    support: Option<TextureView>,
    size: [usize; 3],
    masked: bool,
    scale: f32,
    binding: BindGroup,
    bytes: usize,
    loaded_ms: f32,
}

#[derive(Clone, Copy)]
pub struct Metrics {
    pub encode_ms: f32,
    pub gpu_ms: Option<f32>,
    pub load_ms: f32,
    pub texture: [usize; 3],
    pub bytes: usize,
}

impl Renderer {
    pub fn attach(
        state: &RenderState,
        software: bool,
        #[cfg(not(target_os = "android"))] lost: Arc<AtomicBool>,
    ) -> Result<Capabilities> {
        let caps = if cfg!(target_os = "android") {
            Self::mobile_capabilities(state)?
        } else {
            Capabilities::detect(&state.adapter, &state.device)
        };
        let renderer = checked(&state.device, || Self::new(state, software, caps))?;
        let caps = renderer.caps;
        #[cfg(not(target_os = "android"))]
        let mut renderer = Self {
            desktop: Desktop {
                lost,
                render_quality: RenderQuality::load(),
                ..renderer.desktop
            },
            ..renderer
        };
        #[cfg(not(target_os = "android"))]
        {
            renderer.desktop.apply_detail();
            renderer.desktop.log();
        }
        state.renderer.write().callback_resources.insert(renderer);
        Ok(caps)
    }

    fn mobile_capabilities(state: &RenderState) -> Result<Capabilities> {
        let mut caps = Capabilities::detect(&state.adapter, &state.device);
        // An integrated mobile GPU shares RAM with the decoded DICOM volume.
        caps.disable_advanced();
        caps.texture_limit = caps.texture_limit.min(512);
        caps.budget = caps.budget.min(64 * 1024 * 1024);
        for format in [
            TextureFormat::R16Float,
            TextureFormat::Rg16Float,
            TextureFormat::Rgba16Float,
        ] {
            let support = state.adapter.get_texture_format_features(format);
            ensure!(
                support
                    .flags
                    .contains(TextureFormatFeatureFlags::FILTERABLE)
                    && support
                        .allowed_usages
                        .contains(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST),
                "Unsupported Android GPU texture format: {format:?}"
            );
        }
        Ok(caps)
    }

    pub fn release(state: &RenderState) {
        if let Some(renderer) = state.renderer.write().callback_resources.get_mut::<Self>() {
            #[cfg(not(target_os = "android"))]
            renderer.evict_warm_scene("graphics_released");
            renderer.release_scene();
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn park(state: &RenderState) {
        if let Some(renderer) = state.renderer.write().callback_resources.get_mut::<Self>() {
            renderer.park_scene();
        }
    }

    fn release_scene(&mut self) {
        #[cfg(not(target_os = "android"))]
        {
            self.desktop.retire_upload |=
                self.scene.is_some() || self.upload.is_some() || self.mesh.is_some();
            self.desktop.volume_plan = None;
            self.desktop.scene_failed = false;
            self.desktop.output = None;
            self.desktop.post_accounted = 0;
            self.desktop.post_failure = None;
            self.desktop.output_base = 0;
            self.desktop.output_current = 0;
            self.desktop.boost = Boost::default();
            self.desktop.adaptive = Adaptive::default();
            self.desktop.performance_generation = None;
            self.desktop.flight = None;
            self.desktop.pass_engine = None;
            self.desktop.applied_quality = None;
            self.desktop.history = Default::default();
            self.desktop.motion.reset_current();
            self.desktop.warmup = 2;
            self.desktop.output_limit = None;
            self.desktop.ray_step = None;
            self.desktop.last_target_transition_peak = None;
            self.desktop.recovery_generation = None;
            self.desktop.governor.forget(u64::MAX);
            self.desktop.governor.forget(u64::MAX - 1);
            self.desktop.retry_scalar_limit = None;
            self.desktop.retry_count = 0;
        }
        self.scene = None;
        self.upload = None;
        self.mesh = None;
        self.rendered = None;
        self.profile = None;
        if let Some(timer) = &self.timer {
            timer.value.store(f32::NAN.to_bits(), Ordering::Relaxed);
        }
        #[cfg(not(target_os = "android"))]
        self.desktop.set_request(None);
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn active_lod(state: &RenderState) -> Option<lod::Plan> {
        let renderer = state.renderer.read();
        let renderer = renderer.callback_resources.get::<Self>()?;
        renderer.desktop.controller.active()?;
        renderer.rendered?;
        renderer.desktop.volume_plan.as_ref()?.lod
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn picking_ready(state: &RenderState, view: Projection) -> bool {
        state
            .renderer
            .read()
            .callback_resources
            .get::<Self>()
            .is_none_or(|renderer| {
                renderer.desktop.volume_plan.as_ref().is_none_or(|plan| plan.lod.is_none())
                    && (renderer.desktop.controller.active().is_none() || renderer.rendered == Some(view))
            })
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn set_render_quality(state: &RenderState, settings: RenderQuality) {
        if let Some(renderer) = state.renderer.write().callback_resources.get_mut::<Self>() {
            let previous = renderer.desktop.render_quality;
            if previous != settings {
                renderer.rendered = None;
            }
            if previous.post != settings.post {
                renderer.desktop.post_failure = None;
            }
            let old = previous.detail.unwrap_or_default();
            let detail = settings.detail.unwrap_or_default();
            renderer.desktop.render_quality = settings;
            if previous.lod != settings.lod {
                renderer.desktop.lod_rejected = None;
            }
            renderer.desktop.apply_detail();
            if old.interpolation != detail.interpolation && renderer.desktop.controller.requested().is_some() {
                let generation = renderer.desktop.controller.requested();
                renderer.desktop.set_request(None);
                renderer.desktop.set_request(generation);
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn restore_render_quality(state: &RenderState) {
        if let Some(renderer) = state.renderer.write().callback_resources.get_mut::<Self>() {
            renderer.desktop.adaptive.restore();
            renderer.desktop.post_failure = None;
            renderer.rendered = None;
            renderer.desktop.boost = Boost::default();
        }
    }

    #[cfg(not(target_os = "android"))]
    fn apply_performance_volume(&mut self, frame: &View) {
        if self.desktop.performance_generation != Some(frame.generation) {
            self.desktop.adaptive = Adaptive::default();
            self.desktop.performance_generation = Some(frame.generation);
            return;
        }
        if frame.projection.interactive
            || frame.sample.is_some()
            || self.desktop.flight.is_some()
            || self.desktop.boost.active
            || frame.projection.style == RenderStyle::Surface
            || self.desktop.volume_plan.as_ref().is_some_and(|plan| plan.lod.is_some())
        {
            return;
        }
        let enabled =
            self.desktop.render_quality.adaptive && self.desktop.render_quality.performance_volume;
        let requested = if enabled {
            self.desktop.adaptive.pending_volume
        } else {
            (self.desktop.adaptive.volume_tier != 0).then_some(0)
        };
        let (Some(tier), Some(scene)) = (requested, self.scene.as_ref()) else {
            return;
        };
        if tier != 0 && self.desktop.controller.active().is_none() {
            return;
        }
        let target = adaptation::performance_dimensions(frame.volume.size, tier);
        self.desktop.adaptive.pending_volume = None;
        if tier != 0 && !target.iter().zip(scene.size).all(|(&new, old)| new <= old)
            || target == scene.size
        {
            self.desktop.adaptive.reason = Some("volume_already_memory_limited");
            self.desktop.adaptive.reached = Some(false);
            return;
        }
        let requested_re2 = self.desktop.controller.active().is_some();
        let mut adaptive = std::mem::take(&mut self.desktop.adaptive);
        adaptive.volume_tier = tier;
        adaptive.transitions += 1;
        adaptive.revision += 1;
        adaptive.clear_observations();
        adaptive.reason = Some(if tier == 0 {
            "user_volume_restored"
        } else {
            "performance_volume_applied"
        });
        self.release_scene();
        self.desktop.performance_generation = Some(frame.generation);
        self.desktop.adaptive = adaptive;
        if requested_re2 {
            self.desktop.set_request(Some(frame.generation));
        }
    }

    #[cfg(not(target_os = "android"))]
    fn fixed_resource_bytes(&self) -> usize {
        let target_bytes = self
            .targets
            .iter()
            .map(|target| {
                let size = target.view.texture().size();
                // The actual representation of Depth24Plus is backend dependent.
                size.width as usize * size.height as usize * 8
            })
            .sum::<usize>();
        target_bytes
            + TABLE_SIZE * 8
            + re2::TABLE_BYTES
            + re2::UNIFORM_BYTES
            + self.params.size() as usize
            + self
                .display_params
                .iter()
                .map(|b| b.size() as usize)
                .sum::<usize>()
            + 1
            + self.timer.as_ref().map_or(0, |timer| {
                timer.resolve.size() as usize + timer.readback.size() as usize
            })
    }

    #[cfg(not(target_os = "android"))]
    fn park_scene(&mut self) {
        use crate::volume_engine::governor::{Level, Priority, Resource};
        self.evict_warm_scene("replaced_gpu_cache_entry");
        if !self.desktop.lost.load(Ordering::Acquire)
            && let (Some(scene), Some(plan)) = (self.scene.as_ref(), self.desktop.volume_plan.as_ref())
            && (scene.size == plan.source_size || plan.lod.is_some())
        {
            let bytes = scene.bytes + scene.support.as_ref().map_or(0, |mask| {
                let size = mask.texture().size();
                size.width as usize * size.height as usize * size.depth_or_array_layers as usize
            });
            self.desktop.governor.put(Resource {
                id: scene.upload_id, generation: self.desktop.controller.device_generation(),
                dependencies: [scene.upload_id, 0],
                level: Level::Gpu, priority: Priority::Warm, bytes,
                restore_ms: scene.loaded_ms as u32, migration_ms: 0,
                pinned: false, recoverable: true,
            });
            if let Some(plan) = &mut self.desktop.volume_plan {
                plan.output_reserve = self.desktop.output_accounted;
            }
            self.desktop.warm_scene = self.scene.take().zip(self.desktop.volume_plan.take());
        }
        self.release_scene();
    }

    #[cfg(not(target_os = "android"))]
    fn evict_warm_scene(&mut self, reason: &'static str) -> bool {
        if let Some((scene, _)) = self.desktop.warm_scene.take() {
            self.desktop.governor.evict(scene.upload_id, reason);
            self.desktop.retire_upload = true;
            return true;
        }
        false
    }

    #[cfg(not(target_os = "android"))]
    fn restore_warm_scene(&mut self, frame: &View, lod: Option<lod::Plan>) {
        let desktop = &mut self.desktop;
        let wanted = Arc::downgrade(&frame.volume);
        let hit = desktop.warm_scene.as_ref().is_some_and(|(scene, plan)| {
            desktop.adaptive.volume_tier == 0
                && plan.lod == lod
                && scene.volume.ptr_eq(&wanted)
                && desktop.governor.access(scene.upload_id, desktop.controller.device_generation(),
                    [scene.upload_id, 0])
        });
        if hit && let Some((mut scene, plan)) = desktop.warm_scene.take() {
            desktop.governor.forget(scene.upload_id);
            desktop.governor.activity.restores += 1;
            scene.generation = frame.generation;
            self.scene = Some(scene);
            // Old output was freed by release_scene. The target reservation
            // will be reconciled with the current viewport before painting.
            desktop.output_accounted = plan.output_reserve;
            desktop.volume_plan = Some(plan);
        }
    }

    #[cfg(not(target_os = "android"))]
    fn plan_upload(
        &mut self,
        device: &Device,
        frame: &View,
        bytes_per_voxel: usize,
        lod: Option<lod::Plan>,
    ) -> Result<[usize; 3]> {
        let size = frame.volume.size;
        let target = lod.map_or_else(
            || adaptation::performance_dimensions(size, self.desktop.adaptive.volume_tier),
            |plan| [size[0], size[1], plan.layers],
        );
        let info = self.desktop.adapter.get_info();
        let extent_limit = target.map(|n| n.min(self.caps.texture_limit));
        let driver = memory::DriverMemory::query_volume(
            &self.desktop.adapter, device, extent_limit, bytes_per_voxel,
        );
        let architecture = driver.architecture(info.device_type, info.backend);
        let requested = self.desktop.render_quality.resolution.pixels(frame.viewport.0)
            .min(device.limits().max_texture_dimension_2d);
        let output = resolution::bytes(requested).context("GPU target size")?.saturating_add(16);
        let retained = self.desktop.warm_scene.as_ref().map_or(0, |(scene, _)| {
            scene.bytes.saturating_add(scene.support.as_ref().map_or(0, |mask| {
                let size = mask.texture().size();
                size.width as usize * size.height as usize * size.depth_or_array_layers as usize
            }))
        });
        let mut fixed = self.fixed_resource_bytes().saturating_add(output).saturating_add(retained);
        self.desktop.output_accounted = output;
        let support = size.map(|n| n.min(120)).iter().product();
        let mesh = frame.surface.as_ref().map_or(0, |surface| {
            std::mem::size_of_val(surface.vertices.as_slice())
        });
        let staging = aligned_upload_plane(extent_limit, bytes_per_voxel)
            .unwrap_or(UPLOAD_CHUNK_BYTES)
            .max(UPLOAD_CHUNK_BYTES)
            .min(usize::try_from(device.limits().max_buffer_size).unwrap_or(usize::MAX));
        let source_cpu = size
            .into_iter()
            .try_fold(size_of::<f32>(), usize::checked_mul);
        let (ram_total, ram_free) = crate::dicom::memory::system_memory();
        let working = target.into_iter().try_fold(bytes_per_voxel, usize::checked_mul)
            .unwrap_or(usize::MAX).saturating_add(fixed).saturating_add(staging);
        self.desktop.governor.observe(ram_free, working, Instant::now());

        let benchmark_limit = self.desktop.legacy_scalar_limit
            .map(|scalar| scalar.saturating_add(fixed).saturating_add(support).saturating_add(staging))
            .or(self.desktop.benchmark_memory_limit);
        let budget = memory::Budget::resolve(memory::BudgetInputs {
            architecture,
            ram: (ram_total, ram_free),
            driver,
            cpu_staging: staging.saturating_mul(4),
            resident: self.fixed_resource_bytes().saturating_sub(re2::TABLE_BYTES + re2::UNIFORM_BYTES)
                .saturating_sub(16),
            benchmark_limit,
        });
        // A selected target is reserved before sizing the scalar upload. If
        // even the target itself cannot fit, keep room for the minimum path.
        if fixed.saturating_add(support).saturating_add(mesh).saturating_add(staging) >= budget.effective {
            let minimum = resolution::bytes(requested.min(resolution::FLOOR)).unwrap_or_default() + 16;
            fixed = fixed.saturating_sub(output).saturating_add(minimum);
            self.desktop.output_accounted = minimum;
        }
        let mut bytes = memory::Allocation {
            budget,
            fixed,
            support,
            mesh,
            staging,
            source_cpu,
        };
        let mut caps = self.caps;
        caps.budget = bytes.scalar().unwrap_or_default()
            .min(self.desktop.retry_scalar_limit.unwrap_or(usize::MAX));
        let gpu_size = caps.texture_size(target, bytes_per_voxel).filter(|&size| {
            (lod.is_none() || size == target)
                && upload_layout(size, bytes_per_voxel, device.limits().max_buffer_size).is_some()
        });
        let ess_reserve = gpu_size.filter(|_| self.desktop.retry_count == 0).and_then(|grid| {
            let count = re2::ess::Builder::bytes(grid, self.desktop.brick_edge)?;
            let scalar = grid.into_iter().try_fold(bytes_per_voxel, usize::checked_mul)?;
            let peak = bytes.peak(scalar)?.checked_add(count.checked_mul(2)?)?;
            let cpu = count.checked_mul(32)?;
            (peak <= budget.effective && budget.ram_available.is_none_or(|free| cpu < free.saturating_sub(staging * 4)))
                .then_some(count)
        }).unwrap_or(0);
        bytes.fixed = bytes.fixed.saturating_add(ess_reserve.saturating_mul(2));
        let (source_basis, _) = frame.volume.voxel_affine();
        self.desktop.scene_failed = false;
        self.desktop.volume_plan = Some(VolumePlan {
            bytes,
            source_size: size,
            output_reserve: self.desktop.output_accounted,
            ess_reserve,
            gpu_size,
            lod,
            source_basis,
            grid: gpu_size.map(|size| match lod {
                Some(plan) => re2::Grid::pooled(&frame.volume, plan),
                None => re2::Grid::from_volume(&frame.volume, size),
            }),
        });
        gpu_size.context("GPU volume budget or upload limits")
    }

    #[cfg(not(target_os = "android"))]
    fn finish_retirement(&mut self, encoder: &CommandEncoder, frame: &View) -> bool {
        if self.desktop.retire_upload {
            self.desktop.retire_upload = false;
            self.desktop.retirement = Some(submission_fence(encoder, &frame.repaint));
        }
        if let Some(fence) = &self.desktop.retirement {
            if !fence.load(Ordering::Acquire) {
                frame
                    .repaint
                    .request_repaint_after(Duration::from_millis(12));
                return false;
            }
            self.desktop.retirement = None;
        }
        true
    }

    #[cfg(not(target_os = "android"))]
    pub fn sync_desktop(
        state: &RenderState,
        draw_generation: Option<u64>,
        experimental: Option<u64>,
    ) {
        let mut egui_renderer = state.renderer.write();
        let resources = &mut egui_renderer.callback_resources;
        if let Some(renderer) = resources.get_mut::<Self>() {
            if renderer.desktop.lost.load(Ordering::Acquire) {
                renderer.desktop.controller.lose_device();
                renderer.desktop.log();
                // Drop both paths, including pipelines and targets. wgpu retains
                // the handles referenced by commands it has already accepted.
                resources.remove::<Self>();
                return;
            }
            renderer.desktop.draw_generation = draw_generation;
            if renderer.desktop.set_request(experimental) {
                renderer.rendered = None;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn experimental_status(state: &RenderState) -> Status {
        let guard = state.renderer.read();
        guard
            .callback_resources
            .get::<Self>()
            .map_or(Status::DeviceLost, |renderer| {
                if renderer.desktop.lost.load(Ordering::Acquire) {
                    Status::DeviceLost
                } else {
                    renderer.desktop.controller.status()
                }
            })
    }

    #[cfg(not(target_os = "android"))]
    pub fn retry_experimental(state: &RenderState) {
        if let Some(renderer) = state.renderer.write().callback_resources.get_mut::<Self>() {
            renderer.desktop.controller.retry();
        }
    }

    pub fn metrics(state: &RenderState) -> Option<Metrics> {
        let resources = state.renderer.read();
        let renderer = resources.callback_resources.get::<Self>()?;
        let mut profile = renderer.profile?;
        #[cfg(not(target_os = "android"))]
        { profile.gpu_ms = renderer.pass_gpu_ms(); }
        #[cfg(target_os = "android")]
        { profile.gpu_ms = renderer.timer.as_ref().and_then(Timer::ms); }
        Some(profile)
    }

    fn new(state: &RenderState, software: bool, mut caps: Capabilities) -> Self {
        let device = &state.device;
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("Voxel volume shader"),
            source: ShaderSource::Wgsl(concat!(
                include_str!("volume_engine/re2/optics.wgsl"),
                include_str!("volume_engine/re2/lighting.wgsl"),
                include_str!("volume.wgsl"),
            ).into()),
        });
        let pipeline = |entry, format, blend, constants: &[(&str, f64)], layout| {
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some(entry),
                layout,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: PipelineCompilationOptions {
                        constants,
                        ..Default::default()
                    },
                    targets: &[Some(ColorTargetState {
                        format,
                        blend,
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let texture_entry = |binding, view_dimension| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                multisampled: false,
                view_dimension,
                sample_type: TextureSampleType::Float { filterable: true },
            },
            count: None,
        };
        let volume_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Voxel volume resources"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1, TextureViewDimension::D3),
                texture_entry(2, TextureViewDimension::D2),
                texture_entry(3, TextureViewDimension::D3),
                BindGroupLayoutEntry {
                    binding: 4,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("Voxel volume pipeline layout"),
            bind_group_layouts: &[&volume_layout],
            push_constant_ranges: &[],
        });
        let projection = pipeline(
            "projection",
            TARGET_FORMAT,
            None,
            &[("high_quality", 0.0)],
            Some(&layout),
        );
        let advanced = if caps.supports_advanced() {
            match checked(device, || {
                pipeline(
                    "projection",
                    TARGET_FORMAT,
                    None,
                    &[("high_quality", 1.0)],
                    Some(&layout),
                )
            }) {
                Ok(pipeline) => Some(pipeline),
                Err(error) => {
                    eprintln!("Voxel Advanced 3D unavailable: {error:#}");
                    caps.disable_advanced();
                    None
                }
            }
        } else {
            None
        };
        let composite = pipeline(
            "composite",
            state.target_format,
            Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            &[(
                "srgb_surface",
                f64::from(u8::from(state.target_format.is_srgb())),
            )],
            None,
        );
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let display_params = std::array::from_fn(|_| uniform(device, size_of::<[f32; 4]>()));
        state.queue.write_buffer(
            &display_params[0],
            0,
            bytemuck::bytes_of(&[0.0_f32, 0.0, 1.0, 1.0]),
        );
        let layout = composite.get_bind_group_layout(0);
        let sides = if software {
            [176, 352, 352]
        } else {
            [320, 600, 896]
        };
        let targets = sides.map(|side| {
            let color = texture(
                device,
                "Voxel volume projection",
                [side, side, 1],
                TextureDimension::D2,
                TARGET_FORMAT,
                TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            );
            let view = color.create_view(&Default::default());
            let display = display_params.each_ref().map(|params| {
                bind(
                    device,
                    &layout,
                    &[
                        resource(4, BindingResource::Sampler(&sampler)),
                        resource(5, BindingResource::TextureView(&view)),
                        resource(6, params.as_entire_binding()),
                    ],
                )
            });
            let depth = device
                .create_texture(&TextureDescriptor {
                    label: Some("Voxel mesh depth"),
                    size: extent([side, side, 1]),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Depth24Plus,
                    usage: TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            Target {
                view,
                display,
                depth,
            }
        });
        let params = uniform(device, size_of::<Uniforms>());
        let mesh_pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Voxel segmentation surface"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("mesh_vertex"),
                compilation_options: Default::default(),
                buffers: &[VertexBufferLayout {
                    array_stride: size_of::<Vertex>() as u64,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x3],
                }],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("mesh_fragment"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format: TARGET_FORMAT,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth24Plus,
                depth_write_enabled: true,
                depth_compare: CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let mesh_binding = bind(
            device,
            &mesh_pipeline.get_bind_group_layout(0),
            &[resource(0, params.as_entire_binding())],
        );
        Self {
            projection,
            advanced,
            composite,
            mesh_pipeline,
            mesh_binding,
            mesh: None,
            volume_layout,
            caps,
            targets,
            params,
            display_params,
            sampler,
            lut: texture(
                device,
                "Voxel transfer lookup",
                [TABLE_SIZE, 1, 1],
                TextureDimension::D2,
                TextureFormat::Rgba16Float,
                TextureUsages::COPY_DST,
            ),
            empty_mask: texture(
                device,
                "Voxel empty support mask",
                [1; 3],
                TextureDimension::D3,
                TextureFormat::R8Unorm,
                TextureUsages::COPY_DST,
            ),
            scene: None,
            upload: None,
            preset: None,
            rendered: None,
            profile: None,
            timer: device
                .features()
                .contains(Features::TIMESTAMP_QUERY)
                .then(|| Timer::new(device)),
            #[cfg(not(target_os = "android"))]
            desktop: Desktop {
                device: device.clone(),
                adapter: state.adapter.clone(),
                lost: Arc::default(),
                draw_generation: None,
                controller: Controller::default(),
                surface_format: state.target_format,
                prepare_ms: None,
                pipeline_cache: None,
                pipeline_compilations: 0,
                benchmark_memory_limit: None,
                render_quality: RenderQuality::default(),
                output: None,
                output_params: uniform(device, 16),
                output_base: 0,
                output_current: 0,
                output_display: 0,
                effect: Default::default(),
                post_accounted: 0,
                post_failure: None,
                post_allocations: 0,
                boost: Boost::default(),
                adaptive: Adaptive::default(),
                performance_generation: None,
                flight: None,
                warmup: 2,
                history: Default::default(),
                motion: Default::default(),
                completed_frames: 0,
                rendered_frames: 0,
                pass_id: 0,
                pass_engine: None,
                measure_all_passes: false,
                applied_quality: None,
                presentations: Mutex::default(),
                last_presented: std::sync::atomic::AtomicU64::new(0),
                cached_presentations: std::sync::atomic::AtomicU64::new(0),
                ray_step: None,
                last_target_transition_peak: None,
                deferred_frames: 0,
                dropped_frames: 0,
                last_deferred: None,
                output_accounted: 0,
                output_limit: None,
                output_allocations: 0,
                viewport_side: 0,
                viewport_scale: 1.0,
                initial_driver_memory: memory::DriverMemory::query(&state.adapter, device),
                legacy_scalar_limit: None,
                volume_plan: None,
                warm_scene: None,
                governor: Default::default(),
                brick_edge: re2::ess::DEFAULT_BRICK,
                measure_ess: false,
                recovery_generation: None,
                lod_rejected: None,
                retry_scalar_limit: None,
                retry_count: 0,
                allocation_failures: 0,
                scene_failed: false,
                retire_upload: false,
                retirement: None,
                lighting: Lighting::from_environment(),
                gradient: GradientMethod::select(
                    std::env::var("VOXEL_RE2_GRADIENT").ok().as_deref(),
                ),
                #[cfg(test)]
                fault: None,
            },
        }
    }

    #[cfg(not(target_os = "android"))]
    fn requested_lod(&self, frame: &View) -> Option<lod::Plan> {
        if frame.projection.style != RenderStyle::Vr
            || self.desktop.controller.requested() != Some(frame.generation)
        {
            return None;
        }
        self.desktop.render_quality.lod.plan(&frame.volume)
            .filter(|&plan| self.desktop.lod_rejected != Some((frame.generation, plan)))
            .filter(|&plan| re2::Grid::pooled(&frame.volume, plan).is_ok())
    }

    #[cfg(not(target_os = "android"))]
    fn reject_lod(&mut self, frame: &View, plan: lod::Plan, reason: &'static str) {
        self.desktop.lod_rejected = Some((frame.generation, plan));
        crate::app_log::event("graphics.re2.lod", format_args!("fallback=native reason={reason}"));
        frame.repaint.request_repaint();
    }

    fn prepare(
        &mut self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        frame: &View,
    ) -> Result<()> {
        if let Some(uv) = frame.sample {
            queue.write_buffer(
                &self.display_params[1],
                0,
                bytemuck::bytes_of(&[uv.left(), uv.top(), uv.width(), uv.height()]),
            );
        }
        let begin = Instant::now();
        #[cfg(not(target_os = "android"))]
        let lod = {
            let wanted = self.requested_lod(frame);
            if self.desktop.volume_plan.as_ref().is_some_and(|plan| plan.lod != wanted) {
                let request = self.desktop.controller.requested();
                if self.desktop.warm_scene.is_none() && self.scene.is_some() {
                    self.park_scene();
                } else {
                    self.release_scene();
                }
                self.desktop.set_request(request);
            }
            if wanted.is_none() {
                self.apply_performance_volume(frame);
            }
            wanted
        };
        if self.scene.as_ref().map(|scene| scene.generation) != Some(frame.generation) {
            #[cfg(not(target_os = "android"))]
            {
                self.desktop.retire_upload |= self.scene.is_some();
            }
            self.scene = None;
            self.rendered = None;
            #[cfg(not(target_os = "android"))]
            {
                self.desktop.output = None;
                self.desktop.post_accounted = 0;
                self.desktop.post_failure = None;
                if !self.finish_retirement(encoder, frame) {
                    return Ok(());
                }
                self.restore_warm_scene(frame, lod);
            }
        }
        if self.scene.as_ref().map(|scene| scene.generation) != Some(frame.generation) {
            if self.upload.as_ref().map(|job| job.generation) != Some(frame.generation) {
                #[cfg(not(target_os = "android"))]
                {
                    self.desktop.retire_upload |= self.upload.is_some();
                    self.desktop.volume_plan = None;
                }
                self.upload = None;
                #[cfg(not(target_os = "android"))]
                if !self.finish_retirement(encoder, frame) {
                    return Ok(());
                }
                let bytes_per_voxel = scalar_channels(&frame.volume) * 2;
                #[cfg(not(target_os = "android"))]
                let size = {
                    if self.desktop.recovery_generation != Some(frame.generation) {
                        self.desktop.recovery_generation = Some(frame.generation);
                        self.desktop.retry_scalar_limit = None;
                        self.desktop.retry_count = 0;
                    }
                    let planned = self.plan_upload(device, frame, bytes_per_voxel, lod);
                    let desired = lod.map_or(frame.volume.size, |plan| [
                        frame.volume.size[0], frame.volume.size[1], plan.layers,
                    ]);
                    if planned.as_ref().ok() != Some(&desired)
                        && self.evict_warm_scene("admit_full_active_volume")
                    {
                        self.finish_retirement(encoder, frame);
                        return Ok(());
                    }
                    match (planned, lod) {
                        (Err(_), Some(plan)) => {
                            self.reject_lod(frame, plan, "allocation_limits");
                            return Ok(());
                        }
                        (result, _) => result?,
                    }
                };
                #[cfg(target_os = "android")]
                let size = self
                    .caps
                    .texture_size(frame.volume.size, bytes_per_voxel)
                    .context("GPU volume budget")?;
                #[cfg(not(target_os = "android"))]
                let brick_edge = self.desktop.volume_plan.as_ref().and_then(|plan| {
                    (plan.ess_reserve != 0).then_some(self.desktop.brick_edge)
                });
                let attempt = Upload::start(device, frame, size, bytes_per_voxel,
                    #[cfg(not(target_os = "android"))]
                    brick_edge,
                    #[cfg(not(target_os = "android"))]
                    lod,
                );
                #[cfg(not(target_os = "android"))]
                if let Err(error) = &attempt
                    && matches!(error.downcast_ref::<wgpu::Error>(), Some(wgpu::Error::OutOfMemory { .. }))
                {
                    self.desktop.allocation_failures += 1;
                    if !self.desktop.lost.load(Ordering::Acquire) {
                        if self.evict_warm_scene("upload_allocation_failed") {
                            self.finish_retirement(encoder, frame);
                            return Ok(());
                        }
                        if let Some(plan) = lod {
                            self.reject_lod(frame, plan, "gpu_out_of_memory");
                            return Ok(());
                        }
                        if let Some(cap) = smaller_scalar(size, bytes_per_voxel, self.desktop.retry_count) {
                            self.desktop.retry_count += 1;
                            self.desktop.retry_scalar_limit = Some(cap);
                            frame.repaint.request_repaint_after(std::time::Duration::from_millis(12));
                            return Ok(());
                        }
                    }
                }
                #[cfg(not(target_os = "android"))]
                if let (Err(_), Some(plan)) = (&attempt, lod) {
                    self.reject_lod(frame, plan, "gpu_texture_creation");
                    return Ok(());
                }
                self.upload = Some(attempt?);
                #[cfg(not(target_os = "android"))]
                {
                    if let Some(plan) = lod {
                        crate::app_log::event("graphics.re2.lod", format_args!(
                            "mode=z_pool source={:?} texture={size:?} requested_mm={:.4} actual_mm={:.4} method={:?} hybrid={}",
                            frame.volume.size, plan.requested_mm, plan.actual_mm, plan.pool, plan.hybrid,
                        ));
                    }
                    self.desktop.controller.record_upload();
                    self.desktop.log();
                }
            }
            let job = self.upload.as_mut().expect("upload started");
            #[cfg(not(target_os = "android"))]
            let uploaded = match job.advance(queue, encoder, &frame.repaint) {
                Ok(done) => done,
                Err(_) if lod.is_some() => {
                    self.reject_lod(frame, lod.expect("pooled upload"), "gpu_upload");
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            #[cfg(target_os = "android")]
            let uploaded = job.advance(queue)?;
            if !uploaded {
                frame
                    .repaint
                    .request_repaint_after(std::time::Duration::from_millis(12));
                return Ok(());
            }
            let job = self.upload.take().expect("upload finished");
            #[cfg(not(target_os = "android"))]
            let mut job = job;
            let voxels = job.texture.create_view(&Default::default());
            self.scene = Some(Scene {
                binding: self.bind_volume(device, &voxels, None),
                generation: frame.generation,
                #[cfg(not(target_os = "android"))]
                upload_id: self.desktop.controller.counters().uploads,
                #[cfg(not(target_os = "android"))]
                volume: Arc::downgrade(&frame.volume),
                #[cfg(not(target_os = "android"))]
                bricks: job.bricks.take(),
                voxels,
                support: None,
                size: job.size,
                masked: job.bytes_per_voxel == 4,
                scale: job.scale,
                bytes: job.size.iter().product::<usize>() * job.bytes_per_voxel,
                loaded_ms: job.started.elapsed().as_secs_f32() * 1000.0,
            });
        }
        let view = frame.projection;
        let mesh_changed = match (&self.mesh, &frame.surface) {
            (Some((current, _)), Some(incoming)) => !Arc::ptr_eq(current, incoming),
            (None, None) => false,
            _ => true,
        };
        if mesh_changed {
            self.rendered = None;
            #[cfg(not(target_os = "android"))]
            if let Some(plan) = &mut self.desktop.volume_plan {
                let mesh = frame.surface.as_ref().map_or(0, |surface| {
                    std::mem::size_of_val(surface.vertices.as_slice())
                });
                let intermediate = memory::Allocation {
                    mesh: mesh
                        .saturating_add(self.mesh.as_ref().map_or(0, |(_, b)| b.size() as usize)),
                    ..plan.bytes
                };
                let scalar = self.scene.as_ref().expect("loaded scene").bytes;
                ensure!(
                    intermediate
                        .peak(scalar)
                        .is_some_and(|peak| peak <= plan.bytes.budget.effective),
                    "GPU surface and volume exceed the resource budget"
                );
                plan.bytes.mesh = mesh;
            }
            self.mesh = None;
            if let Some(mesh) = &frame.surface {
                use wgpu::util::DeviceExt;
                let contents = bytemuck::cast_slice(&mesh.vertices);
                ensure!(
                    contents.len() as u64 <= device.limits().max_buffer_size,
                    "Segmentation mesh exceeds GPU buffer capacity"
                );
                let buffer = checked(device, || {
                    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Voxel surface triangles"),
                        contents,
                        usage: BufferUsages::VERTEX,
                    })
                })?;
                self.mesh = Some((Arc::clone(mesh), buffer));
            }
        }
        #[cfg(target_os = "android")]
        if self.rendered == Some(view) {
            return Ok(());
        }
        let mut scene = self.scene.take().expect("loaded scene");
        if view.hide_support
            && scene.support.is_none()
            && let Some(mask) = frame.volume.support_mask()
        {
            let tex = checked(device, || {
                texture(
                    device,
                    "Voxel support mask",
                    mask.size,
                    TextureDimension::D3,
                    TextureFormat::R8Unorm,
                    TextureUsages::COPY_DST,
                )
            })?;
            write_texture(queue, &tex, mask.size, 0, 1, &mask.removed);
            let support = tex.create_view(&Default::default());
            scene.binding = self.bind_volume(device, &scene.voxels, Some(&support));
            scene.support = Some(support);
        }
        #[cfg(not(target_os = "android"))]
        let restore = self.desktop.boost.active;
        #[cfg(not(target_os = "android"))]
        let mut applied = None;
        #[cfg(not(target_os = "android"))]
        let mut lighting = self.desktop.lighting;
        #[cfg(not(target_os = "android"))]
        {
            let ready = self.desktop.collect_timing(self.timer.as_ref());
            if frame.sample.is_none() && self.desktop.controller.active().is_some() {
                self.desktop.motion.input(view, Instant::now(), self.desktop.dropped_frames);
            }
            self.prepare_experimental(device, frame, &scene);
            if self.desktop.lost.load(Ordering::Acquire) {
                return Ok(());
            }
            let experimental =
                self.desktop.controller.active().is_some() && view.style != RenderStyle::Surface;
            if !experimental && let Some(plan) = lod {
                if matches!(self.desktop.controller.status(), Status::Fallback(_)) {
                    self.reject_lod(frame, plan, "re2_pipeline");
                }
                self.scene = Some(scene);
                return Ok(());
            }
            if experimental && !ready && frame.sample.is_none() {
                if self.rendered != Some(view) && self.desktop.last_deferred != Some(view) {
                    self.desktop.deferred_frames += 1;
                    self.desktop.dropped_frames += u64::from(self.desktop.last_deferred.is_some());
                    self.desktop.last_deferred = Some(view);
                }
                self.scene = Some(scene);
                return Ok(());
            }
            if experimental && frame.sample.is_none() {
                let quality = self.desktop.render_quality;
                if !view.interactive {
                    self.desktop.adaptive.update(QualityContext::new(
                        view,
                        quality.resolution.pixels(frame.viewport.0),
                        quality,
                    ));
                }
                if let Some(delay) = self.desktop.boost.update(
                    Instant::now(),
                    view,
                    self.desktop.render_quality.boost,
                ) {
                    frame.repaint.request_repaint_after(delay);
                }
                self.desktop.viewport_side = frame.viewport.0;
                self.desktop.viewport_scale = frame.viewport.1;
                self.set_output(device, frame.viewport.0, scene.bytes);
                self.set_post(device, view, scene.bytes);
            }
            if experimental {
                let boost = self.desktop.boost.active.then_some(self.desktop.boost.tier);
                if boost.is_some_and(|tier| tier >= 1) && lighting.mode == re2::LightingMode::Local {
                    lighting.mode = re2::LightingMode::Diffuse;
                }
                let effective = timing::PassQuality::resolve(view, self.desktop.gradient, boost);
                applied = Some(effective);
                if self.desktop.applied_quality != applied { self.rendered = None; }
            }
            if self.desktop.adaptive.pending_volume.is_some()
                && self.desktop.controller.active().is_some()
            {
                frame
                    .repaint
                    .request_repaint_after(Duration::from_millis(12));
            }
            if self.rendered == Some(view) || frame.sample.is_some() {
                self.scene = Some(scene);
                return Ok(());
            }
        }
        let transfer_key = view.transfer.material();
        if view.style == RenderStyle::Vr && self.preset != Some(transfer_key) {
            let entries: Vec<_> = transfer_key
                .table()
                .into_iter()
                .map(|mut entry| {
                    if view.windowed().is_some() {
                        entry[..3].iter_mut().for_each(|c| *c = linear_channel(*c));
                    }
                    entry.map(f16::from_f32)
                })
                .collect();
            write_texture(
                queue,
                &self.lut,
                [TABLE_SIZE, 1, 1],
                0,
                8,
                bytemuck::cast_slice(&entries),
            );
            self.preset = Some(transfer_key);
        }
        let target = &self.targets[target_index(view)];
        let surface = view.style == RenderStyle::Surface;
        #[cfg(not(target_os = "android"))]
        let experimental = self.desktop.controller.active().filter(|_| !surface);
        #[cfg(not(target_os = "android"))]
        let write_standard = experimental.is_none();
        #[cfg(not(target_os = "android"))]
        let experimental_output = experimental.and(self.desktop.output.as_mut());
        #[cfg(not(target_os = "android"))]
        let color_target = experimental_output
            .as_ref()
            .map_or(&target.view, |out| &out.view);
        #[cfg(target_os = "android")]
        let color_target = &target.view;
        #[cfg(not(target_os = "android"))]
        let output_side = self.desktop.output_current;
        #[cfg(not(target_os = "android"))]
        let display_side = self.desktop.output_display;
        #[cfg(not(target_os = "android"))]
        let has_post = experimental_output.as_ref().is_some_and(|o| o.post.is_some())
            && self.desktop.effect != post::Effect::Native;
        #[cfg(target_os = "android")]
        let has_post = false;
        #[cfg(not(target_os = "android"))]
        if experimental_output.is_some() {
            let size = display_side as f32;
            queue.write_buffer(
                &self.desktop.output_params,
                0,
                bytemuck::bytes_of(&[
                    size,
                    size,
                    f32::from(u8::from(view.style == RenderStyle::Vr)),
                    0.0,
                ]),
            );
        }
        #[cfg(target_os = "android")]
        let write_standard = true;
        if write_standard {
            let uniforms = Uniforms::new(&frame.volume, &scene, view);
            #[cfg(not(target_os = "android"))]
            {
                self.desktop.ray_step = (!surface).then_some([
                    view.requested_step(&frame.volume), uniforms.window[2]
                ]);
            }
            queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&uniforms));
        }
        #[cfg(not(target_os = "android"))]
        if let Some(experimental) = experimental {
            self.desktop.ray_step = Some(experimental.update(
                queue,
                &frame.volume,
                applied.expect("RE2 effective quality").apply(view),
                scene.support.is_some(),
                applied.expect("RE2 effective gradient").gradient,
                lighting,
                self.desktop.render_quality.ess,
                self.desktop.render_quality.lod,
            ));
        }
        let timer = self.timer.as_mut().filter(|timer| {
            #[cfg(not(target_os = "android"))]
            if !write_standard || self.desktop.measure_all_passes {
                return !timer.pending.load(Ordering::Acquire);
            }
            timer.available()
        });
        #[cfg(not(target_os = "android"))]
        let timestamped = timer.is_some();
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("Voxel volume ray casting"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: color_target,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            timestamp_writes: timer.as_ref().map(|timer| RenderPassTimestampWrites {
                query_set: &timer.query,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: (!has_post).then_some(1),
            }),
            depth_stencil_attachment: surface.then_some(RenderPassDepthStencilAttachment {
                view: &target.depth,
                depth_ops: Some(Operations {
                    load: LoadOp::Clear(1.0),
                    store: StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        if surface {
            if let Some((mesh, buffer)) = &self.mesh {
                pass.set_pipeline(&self.mesh_pipeline);
                pass.set_bind_group(0, &self.mesh_binding, &[]);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..mesh.vertices.len() as u32, 0..1);
            }
        } else {
            let detailed = view.profile == Profile::Advanced && !view.interactive;
            let draw_standard = |pass: &mut RenderPass<'_>| {
                pass.set_pipeline(
                    self.advanced
                        .as_ref()
                        .filter(|_| detailed)
                        .unwrap_or(&self.projection),
                );
                pass.set_bind_group(0, &scene.binding, &[]);
                pass.draw(0..3, 0..1);
            };
            #[cfg(not(target_os = "android"))]
            if let Some(experimental) = experimental {
                let side = output_side as f32;
                pass.set_viewport(0.0, 0.0, side, side, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, output_side, output_side);
                pass.execute_bundles(std::iter::once(experimental.bundle()));
            } else {
                draw_standard(&mut pass);
            }
            #[cfg(target_os = "android")]
            draw_standard(&mut pass);
        }
        drop(pass);
        #[cfg(not(target_os = "android"))]
        if let Some(output) = experimental_output {
            if has_post {
                output.post.as_ref().expect("prepared postprocess target").draw(
                    queue, encoder, self.desktop.effect, output_side, display_side,
                    timer.as_ref().map(|timer| &timer.query),
                );
            }
            output.drawn = display_side;
            output.shading_drawn = output_side;
            output.drawn_effect = self.desktop.effect;
        }
        #[cfg(not(target_os = "android"))]
        {
            self.desktop.pass_id += 1;
            self.desktop.pass_engine = (!surface).then_some(!write_standard);
        }
        if let Some(timer) = timer {
            #[cfg(not(target_os = "android"))]
            { timer.pass_id = self.desktop.pass_id; }
            timer.record(encoder, queue, &frame.repaint);
        }
        #[cfg(not(target_os = "android"))]
        {
            self.desktop.applied_quality = applied;
        }
        #[cfg(not(target_os = "android"))]
        if !write_standard {
            self.desktop.track_render(
                encoder,
                &frame.repaint,
                timestamped,
                restore && !self.desktop.boost.active,
                view.interactive,
            );
        }
        self.profile = Some(Metrics {
            encode_ms: begin.elapsed().as_secs_f32() * 1000.0,
            gpu_ms: None,
            load_ms: scene.loaded_ms,
            texture: scene.size,
            bytes: scene.bytes,
        });
        #[cfg(not(target_os = "android"))]
        {
            use crate::volume_engine::governor::{Level, Priority, Resource};
            let generation = self.desktop.controller.device_generation();
            self.desktop.governor.put(Resource { id: u64::MAX, generation,
                dependencies: [scene.upload_id, frame.generation], level: Level::Gpu,
                priority: Priority::Hot, bytes: scene.bytes, restore_ms: scene.loaded_ms as u32,
                migration_ms: 0, pinned: true, recoverable: true });
            if let Some(output) = &self.desktop.output {
                self.desktop.governor.put(Resource { id: u64::MAX - 1, generation,
                    dependencies: [scene.upload_id, output.pipeline], level: Level::Gpu,
                    priority: if self.desktop.flight.is_some() { Priority::Critical } else { Priority::Disposable },
                    bytes: self.desktop.output_accounted,
                    restore_ms: 0, migration_ms: 0, pinned: self.desktop.flight.is_some(), recoverable: true });
            }
        }
        self.scene = Some(scene);
        self.rendered = Some(view);
        Ok(())
    }

    #[cfg(not(target_os = "android"))]
    fn pass_gpu_ms(&self) -> Option<f32> {
        let experimental = self.desktop.controller.active().is_some();
        let timer = self.timer.as_ref()?;
        (self.rendered.is_some() && self.desktop.pass_engine == Some(experimental)
            && !self.desktop.lost.load(Ordering::Acquire) && timer.pass_id == self.desktop.pass_id
            && !timer.pending.load(Ordering::Acquire)).then(|| timer.ms()).flatten()
    }

    #[cfg(any(test, not(target_os = "android")))]
    fn rendered_target(&self, view: Projection) -> (&Texture, u32) {
        #[cfg(not(target_os = "android"))]
        if view.style != RenderStyle::Surface
            && self.desktop.controller.active().is_some()
            && let Some(output) = self.desktop.output.as_ref().filter(|o| o.drawn != 0)
        {
            return (output.final_view().texture(), output.drawn);
        }
        let target = self.targets[target_index(view)].view.texture();
        (target, target.width())
    }

    #[cfg(not(target_os = "android"))]
    fn prepare_experimental(&mut self, device: &Device, frame: &View, scene: &Scene) {
        let key = SceneKey {
            volume: scene.generation,
            scalar: scene.upload_id,
            // The support texture is immutable once installed for this upload.
            mask: u64::from(scene.support.is_some()),
        };
        let before = self.desktop.controller.status();
        let frame_number = frame.repaint.cumulative_frame_nr();
        match self.desktop.controller.advance(key, frame_number) {
            Prepare::Begin(ticket) => {
                self.desktop.log();
                let start = Instant::now();
                let result = self.build_experimental(device, &frame.volume, scene);
                self.desktop.prepare_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
                if self.desktop.lost.load(Ordering::Acquire) {
                    self.desktop.controller.lose_device();
                } else {
                    self.desktop
                        .controller
                        .complete(ticket, frame_number, result);
                }
                frame.repaint.request_repaint();
            }
            Prepare::Activated => frame.repaint.request_repaint(),
            Prepare::None => {}
        }
        let after = self.desktop.controller.status();
        if (before == Status::Re2) != (after == Status::Re2) {
            self.rendered = None;
            self.desktop.boost = Boost::default();
            self.desktop.history = Default::default();
            self.desktop.warmup = 2;
        }
        if after != before && after != Status::Preparing {
            self.desktop.log();
        }
    }

    #[cfg(not(target_os = "android"))]
    fn build_experimental(
        &mut self,
        device: &Device,
        volume: &Volume,
        scene: &Scene,
    ) -> std::result::Result<Experimental, Failure> {
        #[cfg(test)]
        let invalid_shader = match self.desktop.fault.take() {
            Some(Failure::Validation) => true,
            Some(fault) => return Err(fault),
            None => false,
        };

        let plan = self
            .desktop
            .volume_plan
            .as_ref()
            .ok_or(Failure::Preparation)?;
        check_experimental_budget(scene.bytes, plan.bytes)?;
        let scalar = scene.voxels.texture();
        let mask_view = scene
            .support
            .clone()
            .unwrap_or_else(|| self.empty_mask.create_view(&Default::default()));
        let mask = mask_view.texture();
        let expected = if scene.masked {
            TextureFormat::Rg16Float
        } else {
            TextureFormat::R16Float
        };
        let actual = [
            (scalar, expected, TextureDimension::D3),
            (mask, TextureFormat::R8Unorm, TextureDimension::D3),
            (&self.lut, TextureFormat::Rgba16Float, TextureDimension::D2),
        ];
        if scalar.size() != extent(scene.size)
            || !scene.scale.is_finite()
            || scene.scale <= 0.0
            || actual.iter().any(|(texture, format, dimension)| {
                texture.format() != *format
                    || texture.dimension() != *dimension
                    || !texture
                        .usage()
                        .contains(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST)
                    || texture.mip_level_count() != 1
                    || texture.sample_count() != 1
            })
            || self.lut.size() != extent([TABLE_SIZE, 1, 1])
        {
            return Err(Failure::UnsupportedTextureLayout);
        }
        let limits = device.limits();
        let format = |texture: &Texture| {
            self.desktop
                .adapter
                .get_texture_format_features(texture.format())
        };
        let filterable = format(scalar)
            .flags
            .contains(TextureFormatFeatureFlags::FILTERABLE)
            && scalar.format().sample_type(None, Some(device.features()))
                == Some(TextureSampleType::Float { filterable: true });
        if limits.max_bindings_per_bind_group < 10
            || limits.max_sampled_textures_per_shader_stage < 5
            || !format(&self.lut)
                .flags
                .contains(TextureFormatFeatureFlags::FILTERABLE)
            || actual.iter().any(|(texture, _, _)| {
                !format(texture)
                    .allowed_usages
                    .contains(TextureUsages::TEXTURE_BINDING)
            })
        {
            return Err(Failure::Capabilities);
        }
        let preference = std::env::var("VOXEL_RE2_SAMPLING").ok();
        let setting = self.desktop.render_quality.detail.unwrap_or_default().interpolation;
        let sampling = Sampling::select(preference.as_deref().or(setting.preference()), filterable);
        let lut = self.lut.create_view(&Default::default());
        let filter_lut = format(&self.lut)
            .flags
            .contains(TextureFormatFeatureFlags::FILTERABLE)
            && self.lut.format().sample_type(None, Some(device.features()))
                == Some(TextureSampleType::Float { filterable: true })
            && std::env::var("VOXEL_RE2_LUT").as_deref() != Ok("manual");
        let experimental = Experimental::new(
            device,
            re2::Inputs {
                volume,
                scalar: &scene.voxels,
                mask: &mask_view,
                lut: &lut,
                sampler: &self.sampler,
                masked: scene.masked,
                scale: scene.scale,
                size: scene.size,
                lod: plan.lod,
                sampling,
                advanced: self.advanced.is_some(),
                target: TARGET_FORMAT,
                surface: self.desktop.surface_format,
                filter_lut,
                full_ray: std::env::var("VOXEL_RE2_FULL_RAY").as_deref() == Ok("1"),
                bricks: scene.bricks.clone(),
                measure_ess: self.desktop.measure_ess,
                #[cfg(test)]
                invalid_shader,
            },
            &mut self.desktop.pipeline_cache,
            &mut self.desktop.pipeline_compilations,
        )?;
        let spacing = experimental.spacing().to_array();
        let encoding = if scene.masked {
            "calibrated_f16_div_scale_with_validity"
        } else {
            "calibrated_f16_div_scale"
        };
        crate::app_log::event(
            "graphics.re2.sampling",
            format_args!(
                "method={:?} gradient={:?} light={:?} scalar={expected:?} encoding={encoding} scale={:.6} filterable={filterable} dimensions={:?} spacing_mm={spacing:?} scalar_uploads={}",
                experimental.sampling(),
                self.desktop.gradient,
                self.desktop.lighting,
                scene.scale,
                scene.size,
                self.desktop.controller.counters().uploads,
            ),
        );
        Ok(experimental)
    }

    fn bind_volume(
        &self,
        device: &Device,
        voxels: &TextureView,
        support: Option<&TextureView>,
    ) -> BindGroup {
        let empty = self.empty_mask.create_view(&Default::default());
        let lut = self.lut.create_view(&Default::default());
        bind(
            device,
            &self.volume_layout,
            &[
                resource(0, self.params.as_entire_binding()),
                resource(1, BindingResource::TextureView(voxels)),
                resource(2, BindingResource::TextureView(&lut)),
                resource(3, BindingResource::TextureView(support.unwrap_or(&empty))),
                resource(4, BindingResource::Sampler(&self.sampler)),
            ],
        )
    }
}

#[cfg(not(target_os = "android"))]
impl Desktop {
    fn set_request(&mut self, generation: Option<u64>) -> bool {
        let before = self.controller.status();
        let cancelled = self.controller.counters().cancelled;
        let switched = self.controller.request(generation);
        if self.controller.status() != before || self.controller.counters().cancelled != cancelled {
            self.ray_step = None;
            self.pass_engine = None;
            self.applied_quality = None;
            self.log();
        }
        switched
    }

    fn log(&self) {
        let counts = self.controller.counters();
        let status = self.controller.status();
        let active = match status {
            Status::Re2 => "RE2",
            Status::DeviceLost => "unavailable",
            _ => "RE1",
        };
        crate::app_log::event(
            "graphics.standard.state",
            format_args!(
                "backend={:?} active={active} status={status:?} re2_initializations={} scalar_uploads={} switches={} cancelled={}",
                self.adapter.get_info().backend,
                counts.initializations,
                counts.uploads,
                counts.switches,
                counts.cancelled
            ),
        );
    }

    fn apply_detail(&mut self) {
        let detail = self.render_quality.detail.unwrap_or_default();
        self.gradient = std::env::var("VOXEL_RE2_GRADIENT").ok().map_or(detail.gradient,
            |value| GradientMethod::select(Some(&value)));
        self.lighting = detail.light.resolve();
    }

    fn accepts(&self, generation: u64) -> bool {
        !self.lost.load(Ordering::Acquire) && self.draw_generation == Some(generation)
    }
}

#[cfg(not(target_os = "android"))]
fn check_experimental_budget(
    bytes: usize,
    plan: memory::Allocation,
) -> std::result::Result<(), Failure> {
    if plan
        .peak(bytes)
        .is_none_or(|peak| peak > plan.budget.effective)
    {
        return Err(Failure::Budget);
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn submission_fence(encoder: &CommandEncoder, repaint: &eframe::egui::Context) -> Arc<AtomicBool> {
    let complete = Arc::new(AtomicBool::new(false));
    let state = complete.clone();
    let repaint = repaint.clone();
    encoder.on_submitted_work_done(move || {
        state.store(true, Ordering::Release);
        repaint.request_repaint();
    });
    complete
}

pub fn paint(
    rect: Rect,
    #[cfg(not(target_os = "android"))] viewport: Rect,
    generation: u64,
    volume: Arc<Volume>,
    projection: Projection,
    sample: Option<Rect>,
    surface: Option<Arc<Surface>>,
    repaint: eframe::egui::Context,
    fallback: impl Fn() + Send + Sync + 'static,
) -> PaintCallback {
    #[cfg(not(target_os = "android"))]
    let viewport = {
        let dpi = repaint.pixels_per_point();
        ((viewport.width() * dpi).round().max(1.0) as u32, dpi)
    };
    Callback::new_paint_callback(
        rect,
        View {
            #[cfg(not(target_os = "android"))]
            viewport,
            generation,
            volume,
            projection,
            sample,
            surface,
            repaint,
            fallback: Box::new(fallback),
        },
    )
}

struct View {
    #[cfg(not(target_os = "android"))]
    viewport: (u32, f32),
    generation: u64,
    volume: Arc<Volume>,
    projection: Projection,
    sample: Option<Rect>,
    surface: Option<Arc<Surface>>,
    repaint: eframe::egui::Context,
    fallback: Box<dyn Fn() + Send + Sync>,
}

impl CallbackTrait for View {
    fn prepare(
        &self,
        device: &Device,
        queue: &Queue,
        _screen: &ScreenDescriptor,
        encoder: &mut CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<CommandBuffer> {
        if let Some(renderer) = resources.get_mut::<Renderer>() {
            #[cfg(not(target_os = "android"))]
            if !renderer.desktop.accepts(self.generation) || renderer.desktop.device != *device {
                return Vec::new();
            }
            if let Err(error) = renderer.prepare(device, queue, encoder, self) {
                eprintln!("wgpu volume renderer: {error:#}");
                #[cfg(not(target_os = "android"))]
                {
                    renderer.desktop.scene_failed = true;
                    renderer.desktop.retire_upload |= renderer.scene.is_some()
                        || renderer.upload.is_some()
                        || renderer.mesh.is_some();
                }
                renderer.scene = None;
                renderer.upload = None;
                renderer.mesh = None;
                renderer.rendered = None;
                #[cfg(not(target_os = "android"))]
                renderer.desktop.set_request(None);
                (self.fallback)();
            }
        }
        Vec::new()
    }

    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        if let Some(renderer) = resources.get::<Renderer>()
            && renderer.scene.as_ref().map(|scene| scene.generation) == Some(self.generation)
        {
            #[cfg(not(target_os = "android"))]
            if !renderer.desktop.accepts(self.generation) {
                return;
            }
            #[cfg(not(target_os = "android"))]
            if self.sample.is_none() && renderer.rendered.is_some() {
                if let Ok(mut presentation) = renderer.desktop.presentations.try_lock() {
                    presentation.record(renderer.desktop.pass_id);
                }
            }
            #[cfg(not(target_os = "android"))]
            if self.projection.style != RenderStyle::Surface
                && let Some(engine) = renderer.desktop.controller.active()
                && let Some(output) = renderer.desktop.output.as_ref().filter(|out| out.drawn > 0)
            {
                if self.sample.is_none()
                    && renderer
                        .desktop
                        .last_presented
                        .swap(renderer.desktop.rendered_frames, Ordering::Relaxed)
                        == renderer.desktop.rendered_frames
                {
                    renderer
                        .desktop
                        .cached_presentations
                        .fetch_add(1, Ordering::Relaxed);
                }
                pass.set_pipeline(engine.composite());
                pass.set_bind_group(0, &output.final_display()[usize::from(self.sample.is_some())], &[]);
                pass.draw(0..3, 0..1);
                return;
            }
            if renderer.rendered != Some(self.projection) {
                return;
            }
            pass.set_pipeline(&renderer.composite);
            let target = &renderer.targets[target_index(self.projection)];
            pass.set_bind_group(0, &target.display[usize::from(self.sample.is_some())], &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    world_center: [f32; 4],
    world_right: [f32; 4],
    world_up: [f32; 4],
    world_dir: [f32; 4],
    clip_low: [f32; 4],
    clip_high: [f32; 4],
    tex_center: [f32; 4],
    tex_right: [f32; 4],
    tex_up: [f32; 4],
    tex_dir: [f32; 4],
    tex_step: [f32; 4],
    tex_half: [f32; 4],
    gradient_to_world: [[f32; 4]; 3],
    light_dir: [f32; 4],
    window: [f32; 4],
    transfer: [f32; 4],
    density: [f32; 4],
    flags: [u32; 4],
    appearance: [f32; 4],
    lighting: [f32; 4],
}

impl Uniforms {
    fn new(volume: &Volume, scene: &Scene, view: Projection) -> Self {
        let (dir, right, up) = view.camera.axes();
        let diameter = (volume.high - volume.low).length();
        let span = view.camera.render_span(diameter);
        let dimensions = Vec3::from_array(scene.size.map(|n| n as f32));
        let edge = Vec3::from_array(volume.size.map(|n| (n - 1).max(1) as f32));
        let half = Vec3::splat(0.5) / dimensions;
        let stretch = (Vec3::ONE - 2.0 * half) / edge;
        let center = view.camera.render_center(volume.center(), right, up, span);
        let windowed = view.windowed();
        let [clip_low, clip_high] = if view.style == RenderStyle::Surface || windowed.is_some() {
            view.crop.surface_bounds(volume)
        } else {
            view.crop.bounds(volume)
        };
        let light = if windowed.is_some() { -dir } else { (-dir - right * 0.25 + up * 0.32).normalize() };
        let gradient = volume.gradient_to_world(edge / (dimensions - Vec3::ONE).max(Vec3::ONE));
        let requested = view.requested_step(volume);
        let stride = if view.style == RenderStyle::Vr {
            requested
        } else {
            requested.max(0.18).max(diameter / 920.0)
        };
        let [low, high] = view.transfer.domain();
        let pad = |v: Vec3| v.extend(0.0).to_array();
        Self {
            world_center: pad(center),
            world_right: pad(right * span),
            world_up: pad(up * span),
            world_dir: pad(dir),
            clip_low: pad(clip_low),
            clip_high: pad(clip_high),
            tex_center: pad(volume.voxel_position(center) * stretch + half),
            tex_right: pad(volume.voxel_delta(right * span) * stretch),
            tex_up: pad(volume.voxel_delta(up * span) * stretch),
            tex_dir: pad(volume.voxel_delta(dir) * stretch),
            tex_step: pad(dimensions.recip()),
            tex_half: pad(half),
            gradient_to_world: [gradient.x_axis, gradient.y_axis, gradient.z_axis].map(pad),
            light_dir: pad(light),
            window: [view.window.center, view.window.width, stride, view.slab_mm],
            transfer: [
                low,
                view.transfer.domain_inverse_width([low, high]),
                view.transfer.opacity,
                f32::from(u8::from(windowed.is_some())),
            ],
            density: [scene.scale, view.smoothing, 0.0, 0.0],
            flags: [
                view.style.shader_mode(),
                match view.window.function {
                    VoiLutFunction::LinearExact => 1,
                    VoiLutFunction::Sigmoid => 2,
                    _ => 0,
                },
                u32::from(scene.masked),
                u32::from(view.hide_support && scene.support.is_some()),
            ],
            appearance: [view.brightness, view.contrast, diameter, 0.0],
            lighting: windowed.map_or([0.0; 4], |model| {
                model.light(view.profile == Profile::Advanced && !view.interactive)
            }),
        }
    }
}

struct Timer {
    query: QuerySet,
    resolve: Buffer,
    readback: Buffer,
    pending: Arc<AtomicBool>,
    value: Arc<AtomicU32>,
    last_sample: Option<Instant>,
    #[cfg(not(target_os = "android"))]
    pass_id: u64,
}

impl Timer {
    fn new(device: &Device) -> Self {
        let buffer = |usage| {
            device.create_buffer(&BufferDescriptor {
                label: Some("Voxel GPU timer"),
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        Self {
            query: device.create_query_set(&QuerySetDescriptor {
                label: Some("Voxel 3D timestamps"),
                ty: QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC),
            readback: buffer(BufferUsages::MAP_READ | BufferUsages::COPY_DST),
            pending: Arc::new(AtomicBool::new(false)),
            value: Arc::new(AtomicU32::new(f32::NAN.to_bits())),
            last_sample: None,
            #[cfg(not(target_os = "android"))]
            pass_id: 0,
        }
    }

    fn available(&self) -> bool {
        !self.pending.load(Ordering::Acquire)
            && self
                .last_sample
                .is_none_or(|time| time.elapsed() >= Duration::from_millis(300))
    }

    fn ms(&self) -> Option<f32> {
        let elapsed = f32::from_bits(self.value.load(Ordering::Relaxed));
        elapsed.is_finite().then_some(elapsed)
    }

    fn record(&mut self, encoder: &mut CommandEncoder, queue: &Queue, ctx: &eframe::egui::Context) {
        self.value.store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.pending.store(true, Ordering::Release);
        self.last_sample = Some(Instant::now());
        encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, 16);
        let pending = self.pending.clone();
        let value = self.value.clone();
        let readback = self.readback.clone();
        let period = queue.get_timestamp_period();
        let repaint = ctx.clone();
        encoder.map_buffer_on_submit(&self.readback, MapMode::Read, .., move |result| {
            if result.is_ok() {
                let elapsed = {
                    let bytes = readback.slice(..).get_mapped_range();
                    let a = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
                    let b = u64::from_ne_bytes(bytes[8..].try_into().unwrap());
                    b.saturating_sub(a) as f32 * period / 1_000_000.0
                };
                readback.unmap();
                value.store(elapsed.to_bits(), Ordering::Relaxed);
            }
            pending.store(false, Ordering::Release);
            repaint.request_repaint();
        });
    }
}

fn target_index(view: Projection) -> usize {
    if view.interactive {
        0
    } else if view.profile == Profile::Advanced {
        2
    } else {
        1
    }
}

struct Upload {
    generation: u64,
    texture: Texture,
    size: [usize; 3],
    bytes_per_voxel: usize,
    scale: f32,
    chunks: Mutex<Receiver<Chunk>>,
    #[cfg(not(target_os = "android"))]
    cancelled: Arc<AtomicBool>,
    next_layer: usize,
    started: Instant,
    #[cfg(not(target_os = "android"))]
    in_flight: Option<Arc<AtomicBool>>,
    #[cfg(not(target_os = "android"))]
    bricks: Option<Arc<re2::ess::Bounds>>,
}

struct Chunk {
    first: usize,
    layers: usize,
    data: Vec<f16>,
    #[cfg(not(target_os = "android"))]
    bricks: Option<Arc<re2::ess::Bounds>>,
}

fn scalar_channels(volume: &Volume) -> usize {
    if volume.slices.iter().any(|slice| slice.padding.is_some()) {
        2
    } else {
        1
    }
}

#[cfg(not(target_os = "android"))]
fn aligned_upload_plane([w, h, _]: [usize; 3], bytes: usize) -> Option<usize> {
    w.checked_mul(bytes)?
        .checked_next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT as usize)?
        .checked_mul(h)
}

#[cfg(not(target_os = "android"))]
fn upload_layout([w, h, d]: [usize; 3], bytes: usize, device_limit: u64) -> Option<(usize, usize)> {
    let plane = aligned_upload_plane([w, h, d], bytes)?;
    let limit = UPLOAD_CHUNK_BYTES
        .max(plane)
        .min(usize::try_from(device_limit).unwrap_or(usize::MAX));
    let layers = limit.checked_div(plane)?.min(d);
    (layers != 0).then(|| (layers, layers * plane))
}

#[cfg(not(target_os = "android"))]
impl Drop for Upload {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Upload {
    fn start(
        device: &Device,
        frame: &View,
        size: [usize; 3],
        bytes_per_voxel: usize,
        #[cfg(not(target_os = "android"))] brick_edge: Option<usize>,
        #[cfg(not(target_os = "android"))] lod: Option<lod::Plan>,
    ) -> Result<Self> {
        let started = Instant::now();
        let volume = Arc::clone(&frame.volume);
        let masked = bytes_per_voxel == 4;
        let format = if masked {
            TextureFormat::Rg16Float
        } else {
            TextureFormat::R16Float
        };
        #[cfg(not(target_os = "android"))]
        let (chunk_layers, _) =
            upload_layout(size, bytes_per_voxel, device.limits().max_buffer_size)
                .context("GPU upload buffer size")?;
        let texture = checked(device, || {
            texture(
                device,
                "Voxel volume density",
                size,
                TextureDimension::D3,
                format,
                TextureUsages::COPY_DST,
            )
        })?;
        let scale = (volume.value_magnitude / 30_000.0).max(1.0);
        let (sender, chunks) = mpsc::sync_channel(2);
        let repaint = frame.repaint.clone();
        #[cfg(not(target_os = "android"))]
        let cancelled = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_os = "android"))]
        let stop = cancelled.clone();
        std::thread::Builder::new()
            .name("voxel-gpu-prepare".into())
            .spawn(move || {
                let [w, h, d] = size;
                let channels = bytes_per_voxel / 2;
                let elements_per_layer = w * h * channels;
                #[cfg(target_os = "android")]
                let chunk_layers = (UPLOAD_CHUNK_BYTES / (2 * elements_per_layer)).max(1);
                let index = |axis: usize, i: usize| {
                    let step = size[axis].saturating_sub(1).max(1);
                    (i * (volume.size[axis] - 1) + step / 2) / step
                };
                let columns = (0..w).map(|x| index(0, x)).collect::<Vec<_>>();
                #[cfg(not(target_os = "android"))]
                let axes = (lod.is_none() && size != volume.size).then(|| {
                    std::array::from_fn::<_, 3, _>(|axis| {
                        (0..size[axis])
                            .map(|i| resample::AxisSample::at(volume.size[axis], size[axis], i))
                            .collect::<Vec<_>>()
                    })
                });
                #[cfg(not(target_os = "android"))]
                let mut builder = brick_edge.and_then(|edge| re2::ess::Builder::new(size, edge));
                for first in (0..d).step_by(chunk_layers) {
                    #[cfg(not(target_os = "android"))]
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let layers = chunk_layers.min(d - first);
                    #[cfg(not(target_os = "android"))]
                    let weights = lod.map(|plan| (first..first + layers)
                        .map(|layer| plan.weights(layer).collect::<Vec<_>>()).collect::<Vec<_>>());
                    let mut data = Vec::new();
                    if data.try_reserve_exact(layers * elements_per_layer).is_err() {
                        return;
                    }
                    data.resize(layers * elements_per_layer, f16::ZERO);
                    data.par_chunks_mut(w * channels)
                        .enumerate()
                        .for_each(|(i, row)| {
                            #[cfg(not(target_os = "android"))]
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            #[cfg(not(target_os = "android"))]
                            if let (Some(plan), Some(weights)) = (lod, &weights) {
                                let start = (i % h) * w;
                                for (x, pixel) in row.chunks_exact_mut(channels).enumerate() {
                                    let [value, coverage] = plan.pooled(&weights[i / h], |z| {
                                        let slice = &volume.slices[z];
                                        let value = slice.values[start + x];
                                        slice.contains_signal(value).then_some(value)
                                    });
                                    pixel[0] = f16::from_f32(value / scale);
                                    if masked {
                                        pixel[1] = f16::from_f32(coverage);
                                    }
                                }
                                return;
                            }
                            #[cfg(not(target_os = "android"))]
                            if let Some([columns, rows, layers]) = &axes {
                                let (y, z) = (rows[i % h], layers[first + i / h]);
                                for (pixel, &x) in row.chunks_exact_mut(channels).zip(columns) {
                                    let [value, coverage] = if masked {
                                        resample::density::<true>(&volume, [x, y, z])
                                    } else {
                                        resample::density::<false>(&volume, [x, y, z])
                                    };
                                    pixel[0] = f16::from_f32(value / scale);
                                    if masked {
                                        pixel[1] = f16::from_f32(coverage);
                                    }
                                }
                                return;
                            }
                            let slice = &volume.slices[index(2, first + i / h)];
                            let start = index(1, i % h) * volume.size[0];
                            for (pixel, &x) in row.chunks_exact_mut(channels).zip(&columns) {
                                let value = slice.values[start + x];
                                if !masked || slice.contains_signal(value) {
                                    pixel[0] = f16::from_f32(value / scale);
                                    if masked {
                                        pixel[1] = f16::ONE;
                                    }
                                }
                            }
                        });
                    #[cfg(not(target_os = "android"))]
                    if let Some(builder) = builder.as_mut() {
                        builder.add(size, first, channels, scale, &data);
                    }
                    #[cfg(not(target_os = "android"))]
                    let bricks = (first+layers == d).then(|| builder.take()
                        .and_then(re2::ess::Builder::finish).map(Arc::new)).flatten();
                    if sender
                        .send(Chunk {
                            first,
                            layers,
                            data,
                            #[cfg(not(target_os = "android"))]
                            bricks,
                        })
                        .is_err()
                    {
                        return;
                    }
                    repaint.request_repaint();
                }
            })?;
        Ok(Self {
            generation: frame.generation,
            texture,
            size,
            bytes_per_voxel,
            scale,
            chunks: Mutex::new(chunks),
            #[cfg(not(target_os = "android"))]
            cancelled,
            next_layer: 0,
            started,
            #[cfg(not(target_os = "android"))]
            in_flight: None,
            #[cfg(not(target_os = "android"))]
            bricks: None,
        })
    }

    fn advance(
        &mut self,
        queue: &Queue,
        #[cfg(not(target_os = "android"))] encoder: &CommandEncoder,
        #[cfg(not(target_os = "android"))] repaint: &eframe::egui::Context,
    ) -> Result<bool> {
        #[cfg(not(target_os = "android"))]
        if self
            .in_flight
            .as_ref()
            .is_some_and(|complete| !complete.load(Ordering::Acquire))
        {
            return Ok(false);
        }
        let batches = if cfg!(target_os = "android") { 2 } else { 1 };
        for _ in 0..batches {
            if self.next_layer == self.size[2] {
                return Ok(true);
            }
            let chunk = match self.chunks.get_mut().expect("upload receiver").try_recv() {
                Ok(chunk) => chunk,
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => {
                    bail!("Volume preparation stopped before all slices were uploaded")
                }
            };
            write_texture(
                queue,
                &self.texture,
                [self.size[0], self.size[1], chunk.layers],
                chunk.first,
                self.bytes_per_voxel,
                bytemuck::cast_slice(&chunk.data),
            );
            self.next_layer += chunk.layers;
            #[cfg(not(target_os = "android"))]
            {
                if chunk.bricks.is_some() {
                    self.bricks = chunk.bricks;
                }
                self.in_flight = Some(submission_fence(encoder, repaint));
            }
        }
        Ok(self.next_layer == self.size[2])
    }
}

fn texture(
    device: &Device,
    label: &str,
    size: [usize; 3],
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
) -> Texture {
    device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: extent(size),
        mip_level_count: 1,
        sample_count: 1,
        dimension,
        format,
        usage: usage | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn write_texture(
    queue: &Queue,
    texture: &Texture,
    size: [usize; 3],
    z: usize,
    bytes: usize,
    data: &[u8],
) {
    queue.write_texture(
        TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: Origin3d {
                x: 0,
                y: 0,
                z: z as u32,
            },
            aspect: TextureAspect::All,
        },
        data,
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some((size[0] * bytes) as u32),
            rows_per_image: Some(size[1] as u32),
        },
        extent(size),
    );
}

fn extent([w, h, d]: [usize; 3]) -> Extent3d {
    Extent3d {
        width: w as u32,
        height: h as u32,
        depth_or_array_layers: d as u32,
    }
}

fn uniform(device: &Device, size: usize) -> Buffer {
    device.create_buffer(&BufferDescriptor {
        label: None,
        size: size as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn resource(binding: u32, resource: BindingResource<'_>) -> BindGroupEntry<'_> {
    BindGroupEntry { binding, resource }
}

fn bind(device: &Device, layout: &BindGroupLayout, entries: &[BindGroupEntry<'_>]) -> BindGroup {
    device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout,
        entries,
    })
}

#[cfg(not(target_os = "android"))]
fn smaller_scalar(size: [usize; 3], bytes: usize, retries: u8) -> Option<usize> {
    if retries >= 2 {
        return None;
    }
    let smaller = size.map(|n| (n.saturating_mul(7) / 8).max(n.min(2)));
    (smaller != size).then(|| smaller.into_iter().try_fold(bytes, usize::checked_mul)).flatten()
}

#[cfg(all(test, not(target_os = "android")))]
#[test]
fn allocation_recovery_is_bounded_and_respects_singleton_axes() {
    assert_eq!(smaller_scalar([512,512,551], 4, 0), Some(448*448*482*4));
    assert_eq!(smaller_scalar([1,1,1], 2, 0), None);
    assert_eq!(smaller_scalar([32,19,1], 2, 2), None);
}

fn checked<T>(device: &Device, f: impl FnOnce() -> T) -> Result<T> {
    device.push_error_scope(ErrorFilter::OutOfMemory);
    device.push_error_scope(ErrorFilter::Internal);
    device.push_error_scope(ErrorFilter::Validation);
    let result = f();
    let validation = pollster::block_on(device.pop_error_scope());
    let internal = pollster::block_on(device.pop_error_scope());
    let memory = pollster::block_on(device.pop_error_scope());
    if let Some(error) = memory.or(internal).or(validation) {
        return Err(anyhow::Error::new(error));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lut::Transfer,
        volume::{Camera, Crop, Geometry, VoxelPlane, Window},
    };

    fn phantom() -> Arc<Volume> {
        let slices = (0..8)
            .map(|z| {
                (
                    Geometry {
                        origin: Vec3::new(0.0, 0.0, z as f32 * 3.0),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [1.0, 2.0],
                    },
                    VoxelPlane {
                        values: (0..64).map(|i| 20.0 + 10.0 * (i / 8) as f32).collect(),
                        hu: true,
                        padding: None,
                    },
                )
            })
            .collect();
        Arc::new(Volume::from_slices([8, 8], slices, -1024.0, 100.0).unwrap())
    }

    /// Run explicitly on a machine with a headless wgpu adapter.
    #[test]
    #[ignore = "requires a wgpu adapter (software Vulkan is sufficient)"]
    fn gpu_reference_projections_and_profile_switch() {
        let instance = Instance::new(&InstanceDescriptor::from_env_or_default());
        let adapter =
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
                .expect("headless wgpu adapter");
        eprintln!("wgpu test adapter {:?}", adapter.get_info());
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_features: adapter.features() & Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
        .unwrap();
        let surface_format = if std::env::var_os("VOXEL_RE2_TEST_SRGB").is_some() {
            TextureFormat::Rgba8UnormSrgb
        } else {
            TARGET_FORMAT
        };
        let state = RenderState {
            adapter,
            available_adapters: vec![],
            target_format: surface_format,
            renderer: Arc::new(eframe::egui::mutex::RwLock::new(
                eframe::egui_wgpu::Renderer::new(&device, surface_format, Default::default()),
            )),
            device: device.clone(),
            queue: queue.clone(),
        };
        let mut renderer = checked(&device, || {
            Renderer::new(&state, true, Capabilities::test_device(true))
        })
        .unwrap();
        assert!(renderer.advanced.is_some());
        let mut window = Window::linear(50.0, 100.0);
        window.function = VoiLutFunction::LinearExact;
        let mut view = View {
            #[cfg(not(target_os = "android"))]
            viewport: (512, 1.0),
            generation: 1,
            volume: phantom(),
            projection: Projection {
                camera: Camera {
                    yaw: 0.0,
                    pitch: 0.0,
                    zoom: 1.0,
                    pan: [0.0; 2],
                },
                style: RenderStyle::Mip,
                window,
                transfer: Transfer {
                    preset: Preset::Gray,
                    opacity: 3.0,
                    shift: 0.0,
                    window,
                    curve: Curve::default(),
                },
                crop: Crop::default(),
                interactive: false,
                hide_support: false,
                smoothing: 0.75,
                profile: Profile::Basic,
                step_factor: 1.0,
                slab_mm: 0.0,
                brightness: 0.0,
                contrast: 1.0,
            },
            sample: None,
            surface: None,
            repaint: Default::default(),
            fallback: Box::new(|| panic!("unexpected fallback")),
        };
        let render = |renderer: &mut Renderer, view: &View| {
            let mut encoder = device.create_command_encoder(&Default::default());
            let wait = Instant::now();
            while renderer.rendered != Some(view.projection) {
                renderer
                    .prepare(&device, &queue, &mut encoder, view)
                    .unwrap();
                assert!(wait.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(1));
            }
            let (target, side) = renderer.rendered_target(view.projection);
            let readback = device.create_buffer(&BufferDescriptor {
                label: Some("Reference pixel"),
                size: 4,
                usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                TexelCopyTextureInfo {
                    texture: target,
                    mip_level: 0,
                    origin: Origin3d {
                        x: side / 2,
                        y: side / 2,
                        z: 0,
                    },
                    aspect: TextureAspect::All,
                },
                TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: None,
                        rows_per_image: None,
                    },
                },
                extent([1, 1, 1]),
            );
            queue.submit([encoder.finish()]);
            let (sender, result) = mpsc::channel();
            readback
                .slice(..)
                .map_async(MapMode::Read, move |value| sender.send(value).unwrap());
            device.poll(PollType::wait_indefinitely()).unwrap();
            result.recv().unwrap().unwrap();
            let bytes = readback.slice(..).get_mapped_range()[..4]
                .try_into()
                .unwrap();
            readback.unmap();
            bytes
        };
        let observed: [u8; 4] = render(&mut renderer, &view);
        let uploaded = renderer.scene.as_ref().unwrap().voxels.clone();
        // Independent analytic reference along the patient Y axis over a linear field.
        for (style, expected, mm) in [
            (RenderStyle::Mip, 90.0, 0.0),
            (RenderStyle::Minip, 20.0, 0.0),
            (RenderStyle::Average, 55.0, 0.0),
            (RenderStyle::Mip, 65.0, 4.0),
            (RenderStyle::Minip, 45.0, 4.0),
        ] {
            view.projection.style = style;
            view.projection.slab_mm = mm;
            let pixel: [u8; 4] = render(&mut renderer, &view);
            assert_eq!(pixel[3], 255);
            assert!(
                (f32::from(pixel[0]) - 2.55 * expected).abs() < 8.0,
                "mode {:?} for slab {mm}: {pixel:?}",
                style.shader_mode()
            );
        }
        assert!(observed[0] > 210);
        view.projection.style = RenderStyle::Vr;
        let basic: [u8; 4] = render(&mut renderer, &view);
        view.projection.profile = Profile::Advanced;
        let advanced: [u8; 4] = render(&mut renderer, &view);
        assert_ne!(basic, advanced);
        assert!(basic[3] > 0 && advanced[3] > 0);
        assert_eq!(renderer.scene.as_ref().unwrap().voxels, uploaded);
        assert!(renderer.upload.is_none());
        if let Some(timer) = &renderer.timer {
            assert!(timer.ms().is_some_and(|ms| ms > 0.0));
        }
        view.projection.style = RenderStyle::Surface;
        view.surface = Some(Arc::new(Surface {
            sampling: [1; 3],
            vertices: [[1.0, 7.0, 3.0], [6.0, 7.0, 3.0], [3.5, 7.0, 18.0]]
                .into_iter()
                .map(|position| Vertex {
                    position,
                    normal: [0.0, -1.0, 0.0],
                    color: [0.30, 0.82, 0.76],
                })
                .collect(),
        }));
        let mesh: [u8; 4] = render(&mut renderer, &view);
        assert_eq!(mesh[3], 255);
        assert!(mesh[1] > mesh[0]);
        #[cfg(not(target_os = "android"))]
        check_experimental_path(&state, &mut renderer, &mut view);
        state.renderer.write().callback_resources.insert(renderer);
        Renderer::release(&state);
        let resources = state.renderer.read();
        let renderer = resources.callback_resources.get::<Renderer>().unwrap();
        assert!(renderer.scene.is_none() && renderer.upload.is_none() && renderer.mesh.is_none());
        assert!(renderer.rendered.is_none());

        #[cfg(not(target_os = "android"))]
        {
            let lost = renderer.desktop.lost.clone();
            drop(resources);
            lost.store(true, Ordering::Release);
            Renderer::sync_desktop(&state, Some(view.generation), Some(view.generation));
            assert!(
                state
                    .renderer
                    .read()
                    .callback_resources
                    .get::<Renderer>()
                    .is_none()
            );
            Renderer::retry_experimental(&state);
            Renderer::sync_desktop(&state, Some(view.generation), Some(view.generation));
            assert_eq!(Renderer::experimental_status(&state), Status::DeviceLost);
        }
    }
}

#[cfg(all(test, not(target_os = "android")))]
fn check_experimental_path(state: &RenderState, renderer: &mut Renderer, view: &mut View) {
    fn image(state: &RenderState, renderer: &mut Renderer, view: &View) -> Vec<u8> {
        let _ = view.repaint.run(Default::default(), |_| {});
        let mut encoder = state.device.create_command_encoder(&Default::default());
        renderer
            .prepare(&state.device, &state.queue, &mut encoder, view)
            .unwrap();
        let (texture, side) = renderer.rendered_target(view.projection);
        let size = extent([side as usize, side as usize, 1]);
        let bytes = size.width * 4;
        let pitch = bytes.next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = state.device.create_buffer(&BufferDescriptor {
            label: Some("C03 full image readback"),
            size: u64::from(pitch) * u64::from(size.height),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(size.height),
                },
            },
            size,
        );
        state.queue.submit([encoder.finish()]);
        let (send, read) = mpsc::channel();
        buffer
            .slice(..)
            .map_async(MapMode::Read, move |result| send.send(result).unwrap());
        state.device.poll(PollType::wait_indefinitely()).unwrap();
        read.recv().unwrap().unwrap();
        let mapped = buffer.slice(..).get_mapped_range();
        mapped
            .chunks_exact(pitch as usize)
            .flat_map(|row| row[..bytes as usize].iter().copied())
            .collect()
    }

    fn benchmark(state: &RenderState, renderer: &mut Renderer, view: &View, name: &str) {
        if std::env::var_os("VOXEL_RE2_TEST_BENCH").is_none() {
            return;
        }
        let mut times = Vec::new();
        for _ in 0..21 {
            renderer.rendered = None;
            let started = Instant::now();
            let _ = view.repaint.run(Default::default(), |_| {});
            let mut encoder = state.device.create_command_encoder(&Default::default());
            renderer
                .prepare(&state.device, &state.queue, &mut encoder, view)
                .unwrap();
            let submission = state.queue.submit([encoder.finish()]);
            state
                .device
                .poll(PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let first = times.remove(0);
        times.sort_by(f64::total_cmp);
        eprintln!(
            "RE2 benchmark {name}: first_sample_ms={first:.3} median_ms={:.3} p95_ms={:.3} n={} uploads={}",
            (times[9] + times[10]) * 0.5,
            times[18],
            times.len(),
            renderer.desktop.controller.counters().uploads,
        );
    }

    view.surface = None;
    view.projection.style = RenderStyle::Vr;
    view.projection.profile = Profile::Basic;
    let original = image(state, renderer, view);
    if let Some(path) = std::env::var_os("VOXEL_RE1_TEST_READBACK") {
        std::fs::write(path, &original).unwrap();
    }
    assert!(original.chunks_exact(4).any(|pixel| pixel[3] > 0));
    benchmark(state, renderer, view, "RE1");
    if std::env::var_os("VOXEL_RE2_TEST_BENCH").is_some() {
        for (mode, label) in [
            (RenderStyle::Mip, "RE1-MIP"),
            (RenderStyle::Minip, "RE1-MinIP"),
            (RenderStyle::Average, "RE1-AIP"),
        ] {
            view.projection.style = mode;
            benchmark(state, renderer, view, label);
        }
        view.projection.style = RenderStyle::Vr;
    }
    let scalar = renderer.scene.as_ref().unwrap().voxels.clone();
    let mut scene = renderer.scene.take().unwrap();
    scene.masked = true;
    assert!(matches!(
        renderer.build_experimental(&state.device, &view.volume, &scene),
        Err(Failure::UnsupportedTextureLayout)
    ));
    scene.masked = false;
    renderer.scene = Some(scene);

    renderer.desktop.controller.request(Some(view.generation));
    renderer.desktop.fault = Some(Failure::Validation);
    assert_eq!(image(state, renderer, view), original);
    assert_eq!(
        renderer.desktop.controller.status(),
        Status::Fallback(Failure::Validation)
    );
    assert_eq!(image(state, renderer, view), original);
    assert_eq!(renderer.desktop.controller.counters().initializations, 1);

    // Check an actual budget refusal on the existing texture, without an OOM.
    let plan = &mut renderer.desktop.volume_plan.as_mut().unwrap().bytes;
    let budget = plan.budget.effective;
    plan.budget.effective = renderer.scene.as_ref().unwrap().bytes - 1;
    renderer.desktop.controller.retry();
    assert_eq!(image(state, renderer, view), original);
    assert_eq!(
        renderer.desktop.controller.status(),
        Status::Fallback(Failure::Budget)
    );
    renderer
        .desktop
        .volume_plan
        .as_mut()
        .unwrap()
        .bytes
        .budget
        .effective = budget;

    renderer.desktop.controller.retry();
    assert_eq!(image(state, renderer, view), original);
    assert_eq!(renderer.desktop.controller.status(), Status::Preparing);
    renderer.desktop.set_request(None);
    assert_eq!(renderer.desktop.controller.status(), Status::Re1);
    assert_eq!(renderer.desktop.controller.counters().cancelled, 1);
    assert!(renderer.desktop.controller.active().is_none());

    renderer.desktop.controller.request(Some(view.generation));
    assert_eq!(image(state, renderer, view), original);
    assert_eq!(renderer.desktop.controller.status(), Status::Preparing);
    let first = Instant::now();
    let experimental = image(state, renderer, view);
    let first_ms = first.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(renderer.desktop.controller.status(), Status::Re2);
    assert!(experimental.chunks_exact(4).any(|pixel| pixel[3] > 0));
    renderer.desktop.render_quality.ess = re2::ess::EssMode::Off;
    renderer.rendered = None;
    let ess_off = image(state, renderer, view);
    renderer.desktop.render_quality.ess = re2::ess::EssMode::On;
    renderer.rendered = None;
    let ess_on = image(state, renderer, view);
    let diagnostics = renderer.desktop.controller.active().unwrap().ess_report();
    assert_eq!(diagnostics["active"], true);
    assert_eq!(ess_on, ess_off, "ESS must preserve the production sample lattice");
    let saved = view.projection;
    for profile in [Profile::Basic, Profile::Advanced] {
        view.projection.profile = profile;
        for tissue in [crate::lut::Tissue::General, crate::lut::Tissue::Myocardium] {
            view.projection.transfer.preset = Preset::Experimental(tissue);
            view.projection.transfer.window = crate::volume::Window::linear(40., 400.);
            renderer.desktop.render_quality.ess = re2::ess::EssMode::Off;
            renderer.rendered = None;
            let reference = image(state, renderer, view);
            assert!(reference.chunks_exact(4).any(|p| p[3] > 0));
            renderer.desktop.render_quality.ess = re2::ess::EssMode::On;
            renderer.rendered = None;
            assert!(image(state, renderer, view) == reference, "ESS mismatch for {tissue:?}");
        }
    }
    view.projection = saved;
    renderer.rendered = None;
    assert_eq!(renderer.desktop.controller.counters().uploads, 1);
    renderer.desktop.render_quality.ess = re2::ess::EssMode::Automatic;
    if let Some(path) = std::env::var_os("VOXEL_RE2_TEST_READBACK") {
        std::fs::write(path, &experimental).unwrap();
    }
    benchmark(state, renderer, view, "RE2");
    if std::env::var_os("VOXEL_RE2_TEST_BENCH").is_some() {
        view.projection.profile = Profile::Advanced;
        benchmark(state, renderer, view, "RE2-Advanced");
        view.projection.profile = Profile::Basic;
    }
    let coverage = |pixels: &[u8]| pixels.chunks_exact(4).filter(|pixel| pixel[3] > 0).count();
    eprintln!(
        "C03 DVR first render+readback {first_ms:.3} ms; coverage RE1={} RE2={}",
        coverage(&original),
        coverage(&experimental),
    );

    let initial_light = renderer.desktop.lighting;
    renderer.desktop.lighting = Lighting::default();
    let initial_method = renderer.desktop.gradient;
    let scalar_before = renderer.desktop.controller.counters().uploads;
    // Selecting another method changes only the uniform and the cached frame.
    for method in [
        GradientMethod::LegacyExtinction,
        GradientMethod::Central,
        GradientMethod::OneSided,
    ] {
        renderer.desktop.gradient = method;
        renderer.rendered = None;
        let frame = image(state, renderer, view);
        assert!(
            frame
                .chunks_exact(4)
                .zip(experimental.chunks_exact(4))
                .all(|(a, b)| a[3] == b[3])
        );
        assert_eq!(renderer.scene.as_ref().unwrap().voxels, scalar);
        assert_eq!(
            renderer.desktop.controller.counters().uploads,
            scalar_before
        );
    }
    // With a flat extinction LUT, only the scalar field has a gradient.
    // The production fragment must change lighting while preserving opacity.
    let curve = view.projection.transfer.curve;
    view.projection.transfer.curve = Curve {
        points: [[0.35, 0.45, 0.6, 0.05]; 5],
        replace: true,
    };
    renderer.desktop.gradient = GradientMethod::LegacyExtinction;
    let flat_extinction = image(state, renderer, view);
    renderer.desktop.gradient = GradientMethod::Central;
    renderer.rendered = None;
    let lit_scalar = image(state, renderer, view);
    assert_ne!(lit_scalar, flat_extinction);
    assert!(
        lit_scalar
            .chunks_exact(4)
            .zip(flat_extinction.chunks_exact(4))
            .all(|(a, b)| a[3] == b[3])
    );
    assert_eq!(
        renderer.desktop.controller.counters().uploads,
        scalar_before
    );
    view.projection.transfer.curve = curve;
    renderer.desktop.gradient = initial_method;

    renderer.desktop.lighting = initial_light;
    let mut warm = Vec::new();
    for _ in 0..3 {
        view.projection.camera.yaw += 0.07;
        let started = Instant::now();
        let image = image(state, renderer, view);
        assert!(coverage(&image) > 0);
        warm.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    eprintln!("C03 RE2 changed-view render+readback after first frame, ms {warm:?}");

    view.projection.camera.yaw = 0.0;
    for (mode, expected, slab) in [
        (RenderStyle::Mip, 90.0, 0.0),
        (RenderStyle::Minip, 20.0, 0.0),
        (RenderStyle::Average, 55.0, 0.0),
        (RenderStyle::Mip, 64.45, 4.0),
        (RenderStyle::Minip, 46.575, 4.0),
    ] {
        view.projection.style = mode;
        view.projection.slab_mm = slab;
        let pixels = image(state, renderer, view);
        let side = renderer.rendered_target(view.projection).1 as usize;
        let center = 4 * ((side / 2) * side + side / 2);
        let pixel = &pixels[center..center + 4];
        let value = f32::from(pixel[0]) / 2.55;
        assert_eq!(pixel[3], 255);
        assert!(
            (value - expected).abs() <= 0.7,
            "RE2 projection mode {:?}, slab {slab}: {value} vs {expected}",
            mode.shader_mode()
        );
        if slab == 0.0 {
            let name = match mode {
                RenderStyle::Mip => "RE2-MIP",
                RenderStyle::Minip => "RE2-MinIP",
                _ => "RE2-AIP",
            };
            benchmark(state, renderer, view, name);
        }
        eprintln!(
            "C03 RE2 projection mode={} slab={slab}: scalar {value:.4}, expected {expected:.4}",
            mode.shader_mode()
        );
    }

    // MIP, MinIP and AIP exit before the lit DVR sample path.
    for mode in [RenderStyle::Mip, RenderStyle::Minip, RenderStyle::Average] {
        view.projection.style = mode;
        renderer.desktop.gradient = GradientMethod::Central;
        let central = image(state, renderer, view);
        renderer.desktop.gradient = GradientMethod::LegacyExtinction;
        renderer.rendered = None;
        assert_eq!(image(state, renderer, view), central);
    }
    renderer.desktop.gradient = initial_method;
    view.projection.style = RenderStyle::Vr;
    view.projection.slab_mm = 0.0;
    let unclipped = image(state, renderer, view);
    view.projection.crop.high.x = 0.5;
    let clipped = image(state, renderer, view);
    assert!(coverage(&clipped) > 0 && coverage(&clipped) < coverage(&unclipped));
    assert!(
        clipped
            .chunks_exact(4)
            .zip(unclipped.chunks_exact(4))
            .all(|(visible, original)| visible[3] == 0 || visible == original)
    );
    view.projection.crop = crate::volume::Crop::default();
    view.projection.profile = Profile::Advanced;
    view.projection.camera.yaw = 0.6;
    let advanced = image(state, renderer, view);
    assert!(coverage(&advanced) > 0);
    assert!(renderer.desktop.set_request(None));
    renderer.rendered = None;
    view.projection.camera.yaw = 0.0;
    view.projection.profile = Profile::Basic;
    let started = Instant::now();
    assert_eq!(image(state, renderer, view), original);
    eprintln!(
        "C03 RE1 restored render+readback {:.3} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(renderer.scene.as_ref().unwrap().voxels, scalar);
    assert_eq!(renderer.desktop.controller.counters().uploads, 1);
    assert_eq!(renderer.desktop.controller.counters().switches, 2);

    // Re-use the exact production path with a flat material. The middle ray
    // spans eight y cells at 2 mm. Compare 16 mm with sigma=0.125 1/mm.
    renderer.desktop.controller.request(Some(view.generation));
    view.projection.smoothing = 0.0;
    view.projection.transfer.opacity = 1.0;
    view.projection.transfer.curve = Curve {
        points: [[0.35, 0.55, 0.73, 0.125]; 5],
        replace: true,
    };
    image(state, renderer, view);
    let at_center = |renderer: &Renderer, view: &View, rgba: &[u8]| {
        let n = renderer.rendered_target(view.projection).1 as usize;
        let offset = 4 * (n * (n / 2) + n / 2);
        <[u8; 4]>::try_from(&rgba[offset..offset + 4]).unwrap()
    };
    for step_factor in [0.5, 1.0, 2.0, 2.375] {
        view.projection.step_factor = step_factor;
        let pixels = image(state, renderer, view);
        let alpha = f64::from(at_center(renderer, view, &pixels)[3]) / 255.0;
        assert!(
            (alpha - (1.0 - (-2.0_f64).exp())).abs() <= 1.0 / 255.0,
            "C05 optical path alpha {alpha}"
        );
    }
    if let Some(directory) = std::env::var_os("VOXEL_RE2_TERMINATION_READBACK") {
        let before = view.projection.transfer;
        let material = |rgb: f32, sigma: f32| [rgb, rgb, rgb, sigma];
        for (name, points) in [
            ("dense", [material(0.6, 0.36); 5]),
            ("dark", [material(0.014, 0.36); 5]),
            ("translucent", [material(0.4, 0.025); 5]),
            (
                "varying",
                [
                    [0.2, 0.3, 0.5, 0.31],
                    [0.8, 0.5, 0.2, 0.56],
                    [0.5, 0.4, 0.8, 0.35],
                    [0.5, 0.8, 0.8, 0.35],
                    [0.8, 0.3, 0.2, 0.67],
                ],
            ),
        ] {
            view.projection.transfer.curve = Curve {
                points,
                replace: true,
            };
            let rgba = image(state, renderer, view);
            std::fs::write(
                std::path::Path::new(&directory).join(format!("{name}.rgba")),
                rgba,
            )
            .unwrap();
        }
        view.projection.transfer = before;
    }
    view.projection.transfer.opacity = 0.0;
    let empty = image(state, renderer, view);
    assert!(empty.iter().all(|&channel| channel == 0));
    view.projection.transfer.opacity = 1.0;
    let pixels = image(state, renderer, view);
    check_optical_composite(state, renderer, view, at_center(renderer, view, &pixels));
    view.projection.transfer.curve = Curve::default();
    let normal_window = view.projection.transfer.window;
    let visible_window = image(state, renderer, view);
    view.projection.transfer.window = crate::volume::Window::linear(1000.0, 100.0);
    assert!(
        image(state, renderer, view)
            .iter()
            .all(|&channel| channel == 0)
    );
    assert!(visible_window.iter().any(|&channel| channel != 0));
    view.projection.transfer.window = normal_window;
    assert_eq!(renderer.desktop.controller.counters().uploads, 1);
    use re2::LightingMode;
    let equal_alpha = |a: &[u8], b: &[u8]| {
        a.chunks_exact(4)
            .zip(b.chunks_exact(4))
            .all(|(a, b)| a[3] == b[3])
    };
    renderer.desktop.gradient = GradientMethod::Central;
    for profile in [Profile::Basic, Profile::Advanced] {
        view.projection.profile = profile;
        renderer.desktop.lighting = Lighting {
            mode: LightingMode::Ambient,
            ..Lighting::default()
        };
        renderer.rendered = None;
        let ambient = image(state, renderer, view);
        renderer.desktop.lighting.mode = LightingMode::Local;
        renderer.desktop.lighting.direction = Some(-Vec3::Y);
        renderer.rendered = None;
        let front = image(state, renderer, view);
        assert!(equal_alpha(&ambient, &front));
        assert_ne!(ambient, front);
        renderer.desktop.lighting.direction = Some(Vec3::Y);
        renderer.rendered = None;
        assert_eq!(image(state, renderer, view), ambient);
        renderer.desktop.lighting.mode = LightingMode::Unlit;
        renderer.rendered = None;
        let unlit = image(state, renderer, view);
        assert!(equal_alpha(&front, &unlit));
        assert_ne!(ambient, unlit);
    }
    assert_eq!(renderer.desktop.controller.counters().uploads, 1);
    view.projection.profile = Profile::Basic;
    renderer.desktop.lighting = initial_light;
    renderer.desktop.gradient = initial_method;
    check_optical_phantoms(state, renderer, view, image);
}

#[cfg(all(test, not(target_os = "android")))]
fn check_optical_composite(state: &RenderState, renderer: &Renderer, view: &View, pixel: [u8; 4]) {
    let n = renderer.rendered_target(view.projection).1;
    let target = texture(
        &state.device,
        "C05 framebuffer",
        [n as usize, n as usize, 1],
        TextureDimension::D2,
        state.target_format,
        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
    );
    let target_view = target.create_view(&Default::default());
    let readback = state.device.create_buffer(&BufferDescriptor {
        label: None,
        size: 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let encoded = |v: f64| {
        if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    let a = f64::from(pixel[3]) / 255.0;
    assert!(a > 0.0 && a < 1.0);
    for (background, clear) in [(0.0, Color::BLACK), (1.0, Color::WHITE)] {
        let mut encoder = state.device.create_command_encoder(&Default::default());
        {
            let engine = renderer.desktop.controller.active().unwrap();
            let pipeline = engine.composite();
            let binding = &renderer.desktop.output.as_ref().unwrap().display[0];
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(clear),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, binding, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            TexelCopyTextureInfo {
                origin: Origin3d {
                    x: n / 2,
                    y: n / 2,
                    z: 0,
                },
                ..target.as_image_copy()
            },
            TexelCopyBufferInfo {
                buffer: &readback,
                layout: Default::default(),
            },
            extent([1, 1, 1]),
        );
        state.queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::channel();
        readback
            .slice(..)
            .map_async(MapMode::Read, move |result| send.send(result).unwrap());
        state.device.poll(PollType::wait_indefinitely()).unwrap();
        receive.recv().unwrap().unwrap();
        {
            let bytes = readback.slice(..).get_mapped_range();
            for channel in 0..3 {
                let linear = f64::from(pixel[channel]) / 255.0;
                let final_color = if state.target_format.is_srgb() {
                    encoded(linear + (1.0 - a) * background)
                } else {
                    a * encoded(linear / a) + (1.0 - a) * background
                };
                assert!(
                    (f64::from(bytes[channel]) - 255.0 * final_color).abs() <= 1.0,
                    "C05 final blend {:?} pixel {:?} over {background}: {:?} expected {final_color}",
                    state.target_format,
                    pixel,
                    &*bytes
                );
            }
            assert_eq!(bytes[3], 255);
        }
        readback.unmap();
    }
}

#[cfg(all(test, not(target_os = "android")))]
fn check_optical_phantoms(
    state: &RenderState,
    renderer: &mut Renderer,
    view: &mut View,
    image: impl Fn(&RenderState, &mut Renderer, &View) -> Vec<u8>,
) {
    use crate::volume::{Geometry, VoxelPlane};
    view.projection.transfer.curve = Curve::default();
    view.projection.transfer.preset = Preset::Gray;
    view.projection.transfer.opacity = 2.0;
    view.projection.step_factor = 1.0;
    for shape in 0..7 {
        let slices = (0..8)
            .map(|z| {
                let values = (0..64)
                    .map(|i| {
                        let x = (i % 8) as i32;
                        let y = (i / 8) as i32;
                        match shape {
                            0 => 62.0,
                            1 => {
                                if y < 3 {
                                    30.0
                                } else if y < 6 {
                                    90.0
                                } else {
                                    70.0
                                }
                            }
                            2 => {
                                if (x - 4).pow(2) + (y - 3).pow(2) + (z - 4_i32).pow(2) < 11 {
                                    88.0
                                } else {
                                    3.0
                                }
                            }
                            3 => {
                                if x == 3 {
                                    91.0
                                } else {
                                    0.0
                                }
                            }
                            5 => {
                                if (x - 3).pow(2) + (z - 4_i32).pow(2) < 8 {
                                    88.0
                                } else {
                                    6.0
                                }
                            }
                            6 => {
                                if x == 3 && z == 4 {
                                    92.0
                                } else {
                                    4.0
                                }
                            }
                            _ => {
                                if z == 4 {
                                    -1000.0
                                } else {
                                    72.0
                                }
                            }
                        }
                    })
                    .collect();
                (
                    Geometry {
                        origin: Vec3::new(
                            if shape == 2 { z as f32 * 0.25 } else { 0.0 },
                            0.0,
                            z as f32 * 3.0,
                        ),
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [1.0, 2.0],
                    },
                    VoxelPlane {
                        values,
                        hu: true,
                        padding: (shape == 4).then_some([-1000.0; 2]),
                    },
                )
            })
            .collect();
        view.volume = Arc::new(Volume::from_slices([8, 8], slices, -1024.0, 100.0).unwrap());
        view.generation += 1;
        view.projection.style = RenderStyle::Vr;
        renderer.desktop.controller.request(Some(view.generation));
        let start = Instant::now();
        let dvr = loop {
            let pixels = image(state, renderer, view);
            if renderer.desktop.controller.active().is_some()
                && renderer
                    .scene
                    .as_ref()
                    .is_some_and(|s| s.generation == view.generation)
            {
                break pixels;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(dvr.chunks_exact(4).any(|p| p[3] > 0));
        assert!(
            dvr.chunks_exact(4)
                .all(|p| p[..3].iter().all(|&c| c <= p[3]))
        );
        view.projection.profile = Profile::Advanced;
        let advanced = image(state, renderer, view);
        assert!(advanced.chunks_exact(4).any(|p| p[3] > 0));
        if shape == 2 || shape == 4 {
            let saved = renderer.desktop.lighting;
            renderer.desktop.lighting.mode = re2::LightingMode::Unlit;
            renderer.rendered = None;
            let unlit = image(state, renderer, view);
            assert!(
                unlit
                    .chunks_exact(4)
                    .zip(advanced.chunks_exact(4))
                    .all(|(a, b)| a[3] == b[3])
            );
            renderer.desktop.lighting = saved;
            renderer.rendered = None;
        }
        view.projection.profile = Profile::Basic;
        if shape == 3 {
            view.projection.smoothing = 1.0;
            let smooth = image(state, renderer, view);
            // The one-voxel wall has both clear and occupied pixels.
            // Smoothing affects only the normal, never the material.
            assert_eq!(dvr.len(), smooth.len());
            assert!(dvr.chunks_exact(4).any(|p| p[3] == 0));
            for (index, (before, after)) in dvr.chunks_exact(4)
                .zip(smooth.chunks_exact(4)).enumerate()
            {
                assert_eq!(
                    before[3], after[3],
                    "normal smoothing changed wall opacity at pixel {index}"
                );
            }
            view.projection.smoothing = 0.0;
        }
        for mode in [RenderStyle::Mip, RenderStyle::Minip, RenderStyle::Average] {
            view.projection.style = mode;
            assert!(
                image(state, renderer, view)
                    .chunks_exact(4)
                    .any(|p| p[3] == 255)
            );
        }
        if shape == 0 {
            let mask = texture(
                &state.device,
                "C05 binary support",
                [2, 1, 1],
                TextureDimension::D3,
                TextureFormat::R8Unorm,
                TextureUsages::COPY_DST,
            );
            write_texture(&state.queue, &mask, [2, 1, 1], 0, 1, &[0, 255]);
            renderer.scene.as_mut().unwrap().support = Some(mask.create_view(&Default::default()));
            view.projection.style = RenderStyle::Vr;
            view.projection.hide_support = true;
            image(state, renderer, view);
            let masked = image(state, renderer, view);
            let coverage = |frame: &[u8]| frame.chunks_exact(4).filter(|p| p[3] > 0).count();
            assert!(coverage(&masked) > 0 && coverage(&masked) < coverage(&dvr));
            view.projection.hide_support = false;
        }
    }
}

#[cfg(all(test, not(target_os = "android")))]
#[test]
fn experimental_budget_does_not_change_density_resolution() {
    let overhead = re2::TABLE_BYTES + re2::UNIFORM_BYTES;
    let budget = memory::Allocation {
        budget: memory::Budget::resolve(
            memory::BudgetInputs {
                architecture: memory::Architecture::Unknown,
                ram: (None, None),
                benchmark_limit: Some(1024 + overhead),
                driver: memory::DriverMemory::default(),
                cpu_staging: 0,
                resident: 0,
            },
        ),
        fixed: overhead,
        support: 0,
        mesh: 0,
        staging: 0,
        source_cpu: None,
    };
    assert_eq!(check_experimental_budget(1024, budget), Ok(()));
    assert_eq!(
        check_experimental_budget(1025, budget),
        Err(Failure::Budget)
    );
    assert_eq!(
        check_experimental_budget(usize::MAX, budget),
        Err(Failure::Budget)
    );
}
