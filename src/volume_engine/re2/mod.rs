mod coordinates;
pub(crate) mod ess;
mod lighting;
pub(crate) use lighting::Lighting;
pub(crate) use lighting::LightingMode;
mod optics;
pub(crate) use optics::TABLE_BYTES;
#[cfg(test)]
mod tests;

use std::mem::size_of;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use dicom_pixeldata::VoiLutFunction;
use glam::Vec3;
use wgpu::*;

use crate::lut::MaterialCurve;
use crate::volume::{Projection, RenderStyle, Volume};
use crate::volume_engine::{Profile, switching::Failure};
pub(crate) use coordinates::{Grid, GridError, resampling_stride};

macro_rules! shader_source {
    ($linear:literal, $lut:literal) => {
        concat!(
            include_str!("coordinates.wgsl"),
            include_str!("sampling.wgsl"),
            include_str!($linear),
            include_str!("gradients.wgsl"),
            include_str!("optics.wgsl"),
            include_str!("lighting.wgsl"),
            include_str!($lut),
            include_str!("ess.wgsl"),
            include_str!("volume_re2.wgsl"),
            include_str!("composite.wgsl"),
            include_str!("post.wgsl"),
        )
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sampling {
    Nearest,
    Manual,
    Hardware,
    Bilinear,
    ManualBilinear,
}

impl Sampling {
    pub fn select(preference: Option<&str>, filterable: bool) -> Self {
        match (preference, filterable) {
            (Some("nearest"), _) => Self::Nearest,
            (Some("bilinear"), true) => Self::Bilinear,
            (Some("bilinear"), false) => Self::ManualBilinear,
            (Some("manual"), _) | (_, false) => Self::Manual,
            _ => Self::Hardware,
        }
    }

    fn source(self, filter_lut: bool) -> &'static str {
        match (self, filter_lut) {
            (Self::Hardware | Self::Bilinear, true) => shader_source!("sampling_hardware.wgsl", "lut_hardware.wgsl"),
            (Self::Hardware | Self::Bilinear, false) => shader_source!("sampling_hardware.wgsl", "lut_manual.wgsl"),
            (_, true) => shader_source!("sampling_manual.wgsl", "lut_hardware.wgsl"),
            (_, false) => shader_source!("sampling_manual.wgsl", "lut_manual.wgsl"),
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GradientMethod {
    #[default]
    Central = 0,
    OneSided = 1,
    LegacyExtinction = 2,
}

impl GradientMethod {
    pub fn select(preference: Option<&str>) -> Self {
        match preference {
            Some("one-sided") => Self::OneSided,
            Some("legacy") => Self::LegacyExtinction,
            _ => Self::Central,
        }
    }
}

pub(crate) struct Inputs<'a> {
    pub volume: &'a Volume,
    pub scalar: &'a TextureView,
    pub mask: &'a TextureView,
    pub lut: &'a TextureView,
    pub sampler: &'a Sampler,
    pub masked: bool,
    pub scale: f32,
    pub size: [usize; 3],
    pub lod: Option<super::lod::Plan>,
    pub sampling: Sampling,
    pub advanced: bool,
    pub target: TextureFormat,
    pub surface: TextureFormat,
    pub filter_lut: bool,
    pub full_ray: bool,
    pub measure_ess: bool,
    pub bricks: Option<std::sync::Arc<ess::Bounds>>,
    #[cfg(test)]
    pub invalid_shader: bool,
}

pub(crate) struct Experimental {
    grid: Grid,
    input_has_padding: bool,
    scalar_scale: f32,
    sampling: Sampling,
    params: Buffer,
    basic: RenderBundle,
    advanced: bool,
    specialized: Arc<ProjectionPipelines>,
    optical_lut: Texture,
    optical_key: Mutex<Option<MaterialCurve>>,
    composite: RenderPipeline,
    full_ray: bool,
    pooled: bool,
    bricks: Option<std::sync::Arc<ess::Bounds>>,
    occupancy: Texture,
    occupancy_state: Mutex<EssState>,
    counters: Option<Buffer>,
}

#[derive(Default)]
struct EssState {
    key: Option<(MaterialCurve, [u32; 2])>,
    stats: ess::Occupancy,
    active: bool,
    reason: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PipelineKey {
    sampling: Sampling,
    lut_filterable: bool,
    advanced: bool,
    target: TextureFormat,
    surface: TextureFormat,
    measure_ess: bool,
}

pub(crate) struct PipelineSet {
    key: PipelineKey,
    layout: BindGroupLayout,
    basic: RenderPipeline,
    specialized: Arc<ProjectionPipelines>,
    composite: RenderPipeline,
}

struct ProjectionPipelines {
    shader: ShaderModule,
    layout: PipelineLayout,
    target: TextureFormat,
    post: OnceLock<Result<RenderPipeline, Failure>>,
}

impl ProjectionPipelines {
    fn create(&self, device: &Device) -> RenderPipeline {
        device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Voxel RE2 projection"),
            layout: Some(&self.layout),
            vertex: VertexState {
                module: &self.shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(FragmentState {
                module: &self.shader,
                entry_point: Some("projection"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format: self.target,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn record(&self, device: &Device, pipeline: &RenderPipeline, binding: &BindGroup) -> RenderBundle {
        let mut encoder = device.create_render_bundle_encoder(&RenderBundleEncoderDescriptor {
            label: Some("Voxel RE2 volume commands"),
            color_formats: &[Some(self.target)],
            depth_stencil: None,
            sample_count: 1,
            multiview: None,
        });
        encoder.set_pipeline(pipeline);
        encoder.set_bind_group(0, binding, &[]);
        encoder.draw(0..3, 0..1);
        encoder.finish(&RenderBundleDescriptor { label: Some("Voxel RE2 volume bundle") })
    }
}

impl PipelineSet {
    fn build(
        device: &Device,
        input: &Inputs<'_>,
        key: PipelineKey,
    ) -> Result<(Self, f64, f64), Failure> {
        let source = input.sampling.source(input.filter_lut);
        #[cfg(test)]
        let source = if input.invalid_shader {
            "invalid shader"
        } else {
            source
        };
        let source = if input.measure_ess {
            std::borrow::Cow::Owned(instrument(source))
        } else {
            std::borrow::Cow::Borrowed(source)
        };
        let started = Instant::now();
        let shader = scope(device, Failure::Validation, || {
            device.create_shader_module(ShaderModuleDescriptor {
                label: Some("Voxel RE2 coordinates and sampling"),
                source: ShaderSource::Wgsl(source),
            })
        })?;
        let shader_ms = elapsed_ms(started);

        let mut entries =
            volume_entries(ShaderStages::FRAGMENT, input.sampling, input.filter_lut).to_vec();
        if input.measure_ess {
            entries.push(BindGroupLayoutEntry {
                binding: 10,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: BufferSize::new(COUNTER_BYTES),
                },
                count: None,
            });
        }
        let layout = scope(device, Failure::Resource, || {
            device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("Voxel RE2 projection bindings"),
                entries: &entries,
            })
        })?;
        let pipeline_start = Instant::now();
        let (basic, composite, specialized) = scope(device, Failure::Validation, || {
            let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
                label: Some("Voxel RE2 projection layout"),
                bind_group_layouts: &[&layout],
                push_constant_ranges: &[],
            });
            let specialized = Arc::new(ProjectionPipelines {
                shader, layout: pipeline_layout, target: input.target, post: OnceLock::new(),
            });
            let basic = specialized.create(device);
            let shader = &specialized.shader;
            let composite = device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("Voxel RE2 linear volume composite"),
                layout: None,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some("composite_optical"),
                    compilation_options: PipelineCompilationOptions {
                        constants: &[(
                            "srgb_attachment",
                            f64::from(u8::from(input.surface.is_srgb())),
                        )],
                        ..Default::default()
                    },
                    targets: &[Some(ColorTargetState {
                        format: input.surface,
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });
            (basic, composite, specialized)
        })?;
        let pipeline_ms = elapsed_ms(pipeline_start);

        Ok((
            Self {
                key,
                layout,
                basic,
                specialized,
                composite,
            },
            shader_ms,
            pipeline_ms,
        ))
    }
}

impl Experimental {
    pub fn new(
        device: &Device,
        input: Inputs<'_>,
        cache: &mut Option<PipelineSet>,
        compilations: &mut u64,
    ) -> Result<Self, Failure> {
        let grid = match input.lod {
            Some(plan) => Grid::pooled(input.volume, plan),
            None => Grid::from_volume(input.volume, input.size),
        }.map_err(Failure::Grid)?;
        let key = PipelineKey {
            sampling: input.sampling,
            lut_filterable: input.filter_lut,
            advanced: input.advanced,
            target: input.target,
            surface: input.surface,
            measure_ess: input.measure_ess,
        };
        #[cfg(test)]
        if input.invalid_shader {
            // Fault injection must still exercise shader validation after a
            // successful compilation has been cached.
            return match PipelineSet::build(device, &input, key) {
                Err(reason) => Err(reason),
                Ok(_) => Err(Failure::Preparation),
            };
        }
        let (shader_ms, pipeline_ms) = if cache.as_ref().is_some_and(|entry| entry.key == key) {
            (0.0, 0.0)
        } else {
            let (pipelines, shader_ms, pipeline_ms) = PipelineSet::build(device, &input, key)?;
            *cache = Some(pipelines);
            *compilations += 1;
            (shader_ms, pipeline_ms)
        };
        let pipelines = cache.as_ref().expect("prepared Device pipelines");
        let bindings_start = Instant::now();
        let mut bricks = input.bricks.clone();
        let occupancy_texture = |dimensions: [usize; 3]| {
            device.create_texture(&TextureDescriptor {
                label: Some("Voxel RE2 occupancy"),
                size: Extent3d {
                    width: dimensions[0] as u32,
                    height: dimensions[1] as u32,
                    depth_or_array_layers: dimensions[2] as u32,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D3,
                format: TextureFormat::R8Uint,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let occupancy = if let Some(bounds) = &bricks {
            scope(device, Failure::Resource, || {
                occupancy_texture(bounds.dimensions)
            })
            .ok()
        } else {
            None
        };
        let occupancy = match occupancy {
            Some(texture) => texture,
            None => {
                bricks = None;
                scope(device, Failure::Resource, || occupancy_texture([1; 3]))?
            }
        };
        let (params, volume_binding, optical_lut, counters) =
            scope(device, Failure::Resource, || {
                let params = device.create_buffer(&BufferDescriptor {
                    label: Some("Voxel RE2 projection ABI"),
                    size: size_of::<Uniforms>() as u64,
                    usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let optical_lut = optics::create_table(device);
                let optical_view = optical_lut.create_view(&Default::default());
                let occupancy_view = occupancy.create_view(&Default::default());
                let mut entries = vec![
                    binding(0, params.as_entire_binding()),
                    binding(1, BindingResource::TextureView(input.scalar)),
                    binding(2, BindingResource::TextureView(input.lut)),
                    binding(3, BindingResource::TextureView(input.mask)),
                    binding(4, BindingResource::Sampler(input.sampler)),
                    binding(7, BindingResource::TextureView(&optical_view)),
                    binding(9, BindingResource::TextureView(&occupancy_view)),
                ];
                let counters = input.measure_ess.then(|| {
                    device.create_buffer(&BufferDescriptor {
                        label: Some("Voxel ray benchmark counters"),
                        size: COUNTER_BYTES,
                        usage: BufferUsages::STORAGE
                            | BufferUsages::COPY_SRC
                            | BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                });
                if let Some(buffer) = &counters {
                    entries.push(binding(10, buffer.as_entire_binding()));
                }
                let binding = device.create_bind_group(&BindGroupDescriptor {
                    label: Some("Voxel RE2 scene"),
                    layout: &pipelines.layout,
                    entries: &entries,
                });
                (params, binding, optical_lut, counters)
            })?;
        let bindings_ms = elapsed_ms(bindings_start);

        let bundle_start = Instant::now();
        let basic = scope(device, Failure::Validation, || {
            pipelines.specialized.record(device, &pipelines.basic, &volume_binding)
        })?;
        let bundle_ms = elapsed_ms(bundle_start);

        crate::app_log::event(
            "graphics.re2.pipeline.ready",
            format_args!(
                "shader_ms={shader_ms:.3} pipeline_ms={pipeline_ms:.3} bindings_ms={bindings_ms:.3} bundle_ms={bundle_ms:.3} additional_buffer_bytes={} optical_lut_bytes={TABLE_BYTES} filter_lut={} grid=affine",
                size_of::<Uniforms>(),
                input.filter_lut,
            ),
        );
        #[cfg(test)]
        eprintln!(
            "RE2 preparation on test adapter: shader_ms={shader_ms:.3} pipeline_ms={pipeline_ms:.3} bindings_ms={bindings_ms:.3} bundle_ms={bundle_ms:.3}"
        );
        Ok(Self {
            grid,
            input_has_padding: input.masked,
            scalar_scale: input.scale,
            sampling: input.sampling,
            params,
            basic,
            advanced: input.advanced,
            specialized: pipelines.specialized.clone(),
            optical_lut,
            optical_key: Mutex::new(None),
            composite: pipelines.composite.clone(),
            full_ray: input.full_ray,
            pooled: input.lod.is_some(),
            bricks,
            occupancy,
            occupancy_state: Mutex::new(EssState::default()),
            counters,
        })
    }

    pub fn update(
        &self,
        queue: &Queue,
        volume: &Volume,
        view: Projection,
        support: bool,
        gradient: GradientMethod,
        lighting: Lighting,
        ess_mode: ess::EssMode,
        optimization: super::lod::Settings,
    ) -> [f32; 2] {
        let mut params = Uniforms::new(
            &self.grid,
            volume,
            view,
            self.scalar_scale,
            self.input_has_padding,
            support,
            self.sampling,
        );
        let dvr = view.style == RenderStyle::Vr;
        if !self.pooled {
            params.optimization[2] = 0.0;
        }
        params.optimization[1] = f32::from(u8::from(dvr && optimization.jitter));
        params.optimization[3] = 0.55 + params.density[1];
        // density.w selects the gradient method.
        params.density[3] = if view.windowed().is_some() && gradient == GradientMethod::LegacyExtinction {
            GradientMethod::Central
        } else {
            gradient
        } as u32 as f32;
        params.transfer[3] = f32::from(u8::from(self.full_ray));
        if view.style == RenderStyle::Vr {
            let direction = Vec3::from_slice(&params.world_dir);
            let detailed =
                view.profile == Profile::Advanced && !view.interactive && self.advanced;
            (params.light_dir, params.lighting) = lighting.uniform(direction, detailed);
            if let Some(windowed) = view.windowed()
                && lighting.mode == lighting::LightingMode::Profile
                && lighting.coefficients == Lighting::default().coefficients
            {
                params.lighting = windowed.light(detailed);
            }

            let mut cached = self
                .optical_key
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (key, _) = view.material();
            if *cached != Some(key) {
                optics::write_table(queue, &self.optical_lut, key);
                *cached = Some(key);
            }
        }
        params.ess = self.update_occupancy(queue, view, ess_mode);
        params.ess[2] = u32::from(view.profile == Profile::Advanced && !view.interactive && self.advanced);
        if let Some(buffer) = &self.counters {
            queue.write_buffer(buffer, 0, &[0; COUNTER_BYTES as usize]);
        }
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        [view.requested_step(volume), params.window[2]]
    }

    fn update_occupancy(
        &self, queue: &Queue, view: Projection, mode: ess::EssMode,
    ) -> [u32; 4] {
        let mut state = self
            .occupancy_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active = false;
        let allowed = match (mode, view.style, self.bricks.as_ref()) {
            (ess::EssMode::Off, _, _) => Err("disabled"),
            (_, style, _) if style != RenderStyle::Vr => Err("projection_mode"),
            (_, _, None) => Err("structure_unavailable"),
            (_, _, Some(bounds)) => Ok(bounds),
        };
        let bounds = match allowed {
            Ok(bounds) => bounds,
            Err(reason) => {
                state.reason = if mode == ess::EssMode::Off { "disabled" } else { reason };
                return [0; 4];
            }
        };
        let (curve, domain) = view.material();
        let key = (curve, domain.map(f32::to_bits));
        if state.key != Some(key) {
            let sigma: Vec<_> = curve
                .table()
                .into_iter()
                .map(|rgba| optics::encode_material(rgba)[3])
                .collect();
            let (occupied, stats) = bounds.occupancy(domain, &sigma);
            queue.write_texture(
                self.occupancy.as_image_copy(),
                &occupied,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bounds.dimensions[0] as u32),
                    rows_per_image: Some(bounds.dimensions[1] as u32),
                },
                self.occupancy.size(),
            );
            state.key = Some(key);
            state.stats = stats;
        }
        let beneficial = bounds.count() >= 8 && state.stats.empty >= bounds.count().div_ceil(4);
        state.reason = match mode {
            ess::EssMode::Off => "disabled",
            ess::EssMode::Automatic if !beneficial => "insufficient_empty_bricks",
            _ => "",
        };
        state.active = state.reason.is_empty();
        let edge = bounds.brick as u32;
        [if state.active { edge } else { 0 }, 0, 0, 0]
    }

    pub(crate) fn counters(&self) -> Option<&Buffer> {
        self.counters.as_ref()
    }

    pub(crate) fn ess_bytes(&self) -> usize {
        self.bricks.as_ref().map_or(1, |b| b.count())
    }

    pub(crate) fn ess_report(&self) -> serde_json::Value {
        let state = self
            .occupancy_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        serde_json::json!({
            "active": state.active,
            "fallback_reason": (!state.reason.is_empty()).then_some(state.reason),
            "brick_edge": self.bricks.as_ref().map(|b| b.brick),
            "brick_dimensions": self.bricks.as_ref().map(|b| b.dimensions),
            "brick_count": self.bricks.as_ref().map(|b| b.count()),
            "build_ms": self.bricks.as_ref().map(|b| b.build_ms),
            "build_elapsed_ms": self.bricks.as_ref().map(|b| b.elapsed_ms),
            "occupancy": state.key.as_ref().map(|_| state.stats),
            "gpu_bytes": self.bricks.as_ref().map_or(1, |b| b.count()),
            "skipped_distance_mm": serde_json::Value::Null,
            "skipped_blocks": serde_json::Value::Null,
            "ray_sample_count": serde_json::Value::Null,
        })
    }

    pub fn bundle(&self) -> &RenderBundle {
        &self.basic
    }

    pub fn post_pipeline(&self, device: &Device) -> (Result<RenderPipeline, Failure>, bool) {
        let mut compiled = false;
        let result = self.specialized.post.get_or_init(|| {
            compiled = true;
            let source = &self.specialized.shader;
            scope(device, Failure::Validation, || device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("Voxel DVR image reconstruction"),
                layout: None,
                vertex: VertexState { module: source, entry_point: Some("vertex"),
                    compilation_options: Default::default(), buffers: &[] },
                fragment: Some(FragmentState { module: source, entry_point: Some("reconstruct_image"),
                    compilation_options: Default::default(), targets: &[Some(ColorTargetState {
                        format: self.specialized.target, blend: None, write_mask: ColorWrites::ALL,
                    })] }),
                primitive: Default::default(),
                depth_stencil: None, multisample: Default::default(), multiview: None, cache: None,
            }))
        });
        (result.clone(), compiled)
    }

    pub fn composite(&self) -> &RenderPipeline {
        &self.composite
    }

    pub fn display_bindings(
        &self,
        device: &Device,
        sampler: &Sampler,
        image: &TextureView,
        bounds: &[Buffer; 2],
        extent: &Buffer,
    ) -> [BindGroup; 2] {
        let layout = self.composite.get_bind_group_layout(0);
        bounds.each_ref().map(|bounds| {
            device.create_bind_group(&BindGroupDescriptor {
                label: Some("Voxel RE2 volume display"),
                layout: &layout,
                entries: &[
                    binding(4, BindingResource::Sampler(sampler)),
                    binding(5, BindingResource::TextureView(image)),
                    binding(6, bounds.as_entire_binding()),
                    binding(8, extent.as_entire_binding()),
                ],
            })
        })
    }

    pub fn full_ray(&self) -> bool {
        self.full_ray
    }

    pub fn sampling(&self) -> Sampling {
        self.sampling
    }

    pub fn spacing(&self) -> Vec3 {
        self.grid.spacing
    }
}

fn binding(binding: u32, resource: BindingResource<'_>) -> BindGroupEntry<'_> {
    BindGroupEntry { binding, resource }
}

fn instrument(source: &str) -> String {
    // The diagnostic shader differs only at explicit observation points.
    // No writable storage is required by the normal Viewer pipeline.
    source
        .replace(
            "// BENCHMARK_DECLARATIONS",
            r#"
struct EssCounters {
    density_points: atomic<u32>,
    empty_bricks: atomic<u32>,
    distance_lo: atomic<u32>,
    distance_hi: atomic<u32>,
    maximum_ray_um: atomic<u32>,
    maximum_step_nm: atomic<u32>,
    max_geometric_steps: atomic<u32>,
    coarsened_primary_rays: atomic<u32>,
}
@group(0) @binding(10) var<storage, read_write> ess_counters: EssCounters;
"#,
        )
        .replace(
            "// BENCHMARK_LOCALS",
            r#"
var count_points = 0u;
var count_bricks = 0u;
var distance_mm = 0.0;
var previous_empty = vec3i(-1);
"#,
        )
        .replace("// BENCHMARK_BEGIN_STEP", "let step_start = t - length_mm;")
        .replace(
            "// BENCHMARK_EMPTY_BRICK",
            r#"
if any(cell != previous_empty) {
    count_bricks += 1u;
    previous_empty = cell;
}
distance_mm += t - step_start;
"#,
        )
        .replace("// BENCHMARK_DENSITY_SAMPLE", "count_points += 1u;")
        .replace(
            "// BENCHMARK_PUBLISH",
            r#"
atomicMax(&ess_counters.maximum_ray_um, u32(clamp(round((exit-entry) * 1000.0), 0.0, 4294967040.0)));
atomicMax(&ess_counters.maximum_step_nm, u32(clamp(round(stride * 1000000.0), 0.0, 4294967040.0)));
atomicMax(&ess_counters.max_geometric_steps, u32(ceil((exit-entry) / stride)));
if stride > view.window.z { atomicAdd(&ess_counters.coarsened_primary_rays, 1u); }
atomicAdd(&ess_counters.density_points, count_points);
atomicAdd(&ess_counters.empty_bricks, count_bricks);
let distance = u32(clamp(round(distance_mm * 1024.0), 0.0, 4294967040.0));
let previous_lo = atomicAdd(&ess_counters.distance_lo, distance);
if previous_lo > 0xffffffffu - distance {
    atomicAdd(&ess_counters.distance_hi, 1u);
}
"#,
        )
}

fn volume_entries(
    visibility: ShaderStages,
    sampling: Sampling,
    filter_lut: bool,
) -> [BindGroupLayoutEntry; 7] {
    let entry = |binding, ty| BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    };
    let texture = |binding, view_dimension, filterable| {
        entry(
            binding,
            BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable },
                view_dimension,
                multisampled: false,
            },
        )
    };
    [
        entry(
            0,
            BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: BufferSize::new(size_of::<Uniforms>() as u64),
            },
        ),
        texture(1, TextureViewDimension::D3, matches!(sampling, Sampling::Hardware | Sampling::Bilinear)),
        texture(2, TextureViewDimension::D2, true),
        texture(3, TextureViewDimension::D3, false),
        entry(4, BindingType::Sampler(SamplerBindingType::Filtering)),
        texture(7, TextureViewDimension::D2, filter_lut),
        entry(
            9,
            BindingType::Texture {
                sample_type: TextureSampleType::Uint,
                view_dimension: TextureViewDimension::D3,
                multisampled: false,
            },
        ),
    ]
}

#[repr(C, align(16))]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    world_center: [f32; 4],
    world_right: [f32; 4],
    world_up: [f32; 4],
    world_dir: [f32; 4],
    clip_low: [f32; 4],
    clip_high: [f32; 4],
    cell_low: [f32; 4],
    cell_high: [f32; 4],
    gradient_to_world: [[f32; 4]; 3],
    light_dir: [f32; 4],
    window: [f32; 4],
    transfer: [f32; 4],
    density: [f32; 4],
    flags: [u32; 4],
    appearance: [f32; 4],
    lighting: [f32; 4],
    ess: [u32; 4],
    optimization: [f32; 4],
}

pub(crate) const COUNTER_BYTES: u64 = 32;

pub(crate) const UNIFORM_BYTES: usize = size_of::<Uniforms>();

const _: () = {
    assert!(size_of::<Uniforms>() == 320);
    assert!(std::mem::align_of::<Uniforms>() == 16);
    assert!(std::mem::offset_of!(Uniforms, optimization) == 304);
    assert!(std::mem::offset_of!(Uniforms, lighting) == 272);
    assert!(std::mem::offset_of!(Uniforms, gradient_to_world) == 128);
    assert!(std::mem::offset_of!(Uniforms, light_dir) == 176);
    assert!(std::mem::offset_of!(Uniforms, transfer) == 208);
    assert!(std::mem::offset_of!(Uniforms, density) == 224);
    assert!(std::mem::offset_of!(Uniforms, flags) == 240);
};

impl Uniforms {
    fn new(
        grid: &Grid,
        volume: &Volume,
        view: Projection,
        scale: f32,
        has_padding: bool,
        support: bool,
        sampling: Sampling,
    ) -> Self {
        let (direction, right, up) = view.camera.axes();
        let direction = direction.normalize();
        let diameter = (volume.high - volume.low).length();
        let span = view.camera.render_span(diameter);
        let center = view
            .camera
            .render_center(volume.center() - grid.origin, right, up, span);
        let [footprint_low, footprint_high] = grid.physical_bounds();
        let [crop_low, crop_high] = view.crop.bounds(volume);
        let crop_low = crop_low - grid.origin;
        let crop_high = crop_high - grid.origin;
        let clip_low = Vec3::select(view.crop.low.cmple(Vec3::ZERO), footprint_low, crop_low);
        let clip_high = Vec3::select(view.crop.high.cmpge(Vec3::ONE), footprint_high, crop_high);
        let finite = |value: f32, default: f32| {
            if value.is_finite() { value } else { default }
        };
        let requested = view.requested_step(volume);
        let step = if view.style == RenderStyle::Vr {
            requested
        } else {
            requested.max(0.18).max(diameter / 920.0)
                .max((footprint_high - footprint_low).length() / 1919.0)
        };
        let (_, [low, high]) = view.material();
        let inverse_width = view.transfer.domain_inverse_width([low, high]);
        let pad = |v: Vec3| v.extend(0.0).to_array();
        let gradient = grid.mm_to_index.transpose();
        Self {
            world_center: pad(center),
            world_right: pad(right * span),
            world_up: pad(up * span),
            world_dir: pad(direction),
            clip_low: pad(clip_low),
            clip_high: pad(clip_high),
            cell_low: pad(grid.source_bounds[0].max(Vec3::splat(-0.5))),
            cell_high: pad(grid.source_bounds[1].min(grid.dimensions() - 0.5)),
            gradient_to_world: [gradient.x_axis, gradient.y_axis, gradient.z_axis].map(pad),
            light_dir: [0.0; 4],
            window: [
                finite(view.window.center, 0.0),
                finite(view.window.width, 1.0),
                step,
                finite(view.slab_mm, 0.0),
            ],
            transfer: [
                finite(low, 0.0),
                inverse_width,
                finite(view.transfer.opacity, 0.0).max(0.0),
                0.0,
            ],
            density: [
                scale,
                finite(view.smoothing, 0.0).clamp(0.0, 1.0),
                match sampling {
                    Sampling::Nearest => 1.0,
                    Sampling::Bilinear | Sampling::ManualBilinear if view.style == RenderStyle::Vr => 2.0,
                    _ => 0.0,
                },
                0.0,
            ],
            flags: [
                view.style.shader_mode(),
                match view.window.function {
                    VoiLutFunction::LinearExact => 1,
                    VoiLutFunction::Sigmoid => 2,
                    _ => 0,
                },
                u32::from(has_padding),
                u32::from(view.hide_support && support),
            ],
            appearance: [
                finite(view.brightness, 0.0),
                finite(view.contrast, 1.0),
                diameter,
                0.0,
            ],
            lighting: [0.0; 4],
            ess: [0; 4],
            optimization: [0.0, 0.0, volume.size[2] as f32, 0.0],
        }
    }
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn scope<T>(
    device: &Device,
    validation: Failure,
    create: impl FnOnce() -> T,
) -> Result<T, Failure> {
    // Device-wide scopes stay on the eframe render thread, sequentially.
    device.push_error_scope(ErrorFilter::OutOfMemory);
    device.push_error_scope(ErrorFilter::Internal);
    device.push_error_scope(ErrorFilter::Validation);
    let value = create();
    let invalid = pollster::block_on(device.pop_error_scope());
    let internal = pollster::block_on(device.pop_error_scope());
    let memory = pollster::block_on(device.pop_error_scope());
    if memory.is_some() {
        Err(Failure::OutOfMemory)
    } else if internal.is_some() {
        Err(Failure::Preparation)
    } else if invalid.is_some() {
        Err(validation)
    } else {
        Ok(value)
    }
}
