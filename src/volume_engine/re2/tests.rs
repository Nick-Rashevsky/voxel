mod gradients;
mod lighting;
mod optics;

use std::mem::size_of;

use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Vec3};
use half::f16;
use wgpu::util::DeviceExt;

use super::*;
use crate::{dicom, volume::Geometry};

#[test]
fn grid_preserves_centres_footprint_rotation_and_shear() {
    let ortho = Mat3::from_rotation_z(0.73);
    let bases = [
        Mat3::IDENTITY,
        Mat3::from_diagonal(Vec3::new(0.7, 1.2, 2.5)),
        ortho * Mat3::from_cols(Vec3::X * 0.7, Vec3::Y * 1.2, Vec3::new(0.5, 0.3, 2.5)),
    ];
    let origin = Vec3::new(35.0, -72.0, 100.0);
    for basis in bases {
        let grid = Grid::new(origin, basis, [9, 7, 5], [9, 7, 5]).unwrap();
        let size = grid.dimensions();
        assert_eq!(grid.source_bounds, [Vec3::splat(-0.5), size - 0.5]);
        for index in [
            Vec3::ZERO,
            size - 1.0,
            Vec3::new(1.7, 2.1, 0.25),
            grid.source_bounds[0],
            grid.source_bounds[1],
        ] {
            let uvw = (index + 0.5) / size;
            let mm = basis * index;
            let patient = grid.origin + mm;
            assert!((uvw * size - 0.5).abs_diff_eq(index, 2e-6));
            assert!((grid.origin + grid.index_to_mm * index).abs_diff_eq(patient, 2e-5));
            assert!((grid.mm_to_index * (patient - origin)).abs_diff_eq(index, 2e-5));
        }
        let d = Vec3::new(0.1, -0.5, 0.9).normalize();
        let index_delta = grid.mm_to_index * d * 17.0;
        assert!(((grid.index_to_mm * index_delta).length() - 17.0).abs() < 5e-6);
    }
    let grid = Grid::new(origin, bases[2], [9, 7, 5], [5, 4, 3]).unwrap();
    assert!(grid.index_to_mm.abs_diff_eq(bases[2] * 2.0, 1e-6));
    assert_eq!(
        grid.source_bounds,
        [Vec3::splat(-0.25), Vec3::new(4.25, 3.25, 2.25)]
    );
    let fractional = Grid::new(origin, Mat3::IDENTITY, [9, 7, 5], [4, 4, 3]).unwrap();
    assert_eq!(fractional.spacing, Vec3::new(8.0 / 3.0, 2.0, 2.0));
    let singleton = Grid::new(origin, bases[1], [1, 5, 1], [1, 5, 1]).unwrap();
    assert_eq!(singleton.source_bounds[1], Vec3::new(0.5, 4.5, 0.5));
}

#[test]
fn rejects_invalid_dimensions_spacing_and_degenerate_basis() {
    for basis in [
        Mat3::ZERO,
        Mat3::from_diagonal(Vec3::new(0.0, 1.0, 2.0)),
        Mat3::from_cols(Vec3::X, Vec3::X, Vec3::Z),
        Mat3::from_cols(Vec3::NAN, Vec3::Y, Vec3::Z),
        Mat3::from_diagonal(Vec3::new(1e-8, 1.0, 10.0)),
    ] {
        assert!(Grid::new(Vec3::ZERO, basis, [3; 3], [3; 3]).is_err());
    }
    assert!(Grid::new(Vec3::ZERO, Mat3::IDENTITY, [0, 1, 1], [1; 3]).is_err());
    assert!(Grid::new(Vec3::NAN, Mat3::IDENTITY, [1; 3], [1; 3]).is_err());
    assert_eq!(Sampling::select(None, false), Sampling::Manual);
    assert_eq!(Sampling::select(None, true), Sampling::Hardware);
    assert_eq!(Sampling::select(Some("nearest"), true), Sampling::Nearest);
}

#[test]
fn acquisition_footprint_survives_fractional_reduction_at_legacy_budget() {
    let source = [512, 512, 584];
    let mut caps = crate::volume_engine::Capabilities::test_device(true);
    caps.budget = 112 << 20;
    assert_eq!(caps.texture_size(source, 4), Some([295, 295, 337]));
    for (depth, mib, expected) in [
        (584, 112, [295, 295, 337]),
        (584, 224, [372, 372, 424]),
        (551, 224, [379, 379, 408]),
        (207, 112, [418, 418, 168]),
        (207, 224, [512, 512, 207]),
    ] {
        caps.budget = mib << 20;
        let size = [512, 512, depth];
        assert_eq!(caps.texture_size(size, 4), Some(expected));
        let stride = resampling_stride(size, expected).unwrap();
        let endpoints = Vec3::from_array(expected.map(|n| (n - 1) as f32)) * stride;
        assert!(endpoints.abs_diff_eq(Vec3::new(511.0, 511.0, (depth - 1) as f32), 6e-5));
    }
    caps.budget = 112 << 20;
    let basis = Mat3::from_rotation_z(0.73)
        * Mat3::from_cols(Vec3::X * 0.57, Vec3::Y * 0.72, Vec3::new(0.21, -0.07, 1.4));
    let origin = Vec3::new(-95.0, 50.0, 20.0);
    for source in [
        [128; 3],
        [256; 3],
        [512; 3],
        source,
        [512, 512, 1000],
        [1, 21, 17],
    ] {
        let stored = caps.texture_size(source, 4).unwrap();
        let grid = Grid::new(origin, basis, source, stored).unwrap();
        let edge = Vec3::from_array(source.map(|n| n as f32 - 0.5));
        let stride = resampling_stride(source, stored).unwrap();
        assert_eq!(grid.origin, origin);
        assert!(
            grid.index_to_mm
                .abs_diff_eq(basis * Mat3::from_diagonal(stride), 2e-6)
        );
        for corner in 0..8 {
            let from = Vec3::from_array(std::array::from_fn(|i| {
                if corner & (1 << i) == 0 {
                    -0.5
                } else {
                    edge[i]
                }
            }));
            let to = Vec3::from_array(std::array::from_fn(|i| {
                grid.source_bounds[(corner >> i) & 1][i]
            }));
            let local = basis * from;
            assert!((grid.index_to_mm * to).abs_diff_eq(local, 3e-4));
            assert!((grid.mm_to_index * local).abs_diff_eq(to, 1e-4));
        }
    }
    caps.budget = 1024 << 20;
    assert_eq!(caps.texture_size(source, 4), Some(source));
}

#[test]
fn grid_validation_reports_the_failing_contract() {
    let check = |basis, source, gpu| Grid::new(Vec3::ZERO, basis, source, gpu).err();
    assert_eq!(
        check(Mat3::IDENTITY, [0, 2, 2], [2; 3]),
        Some(GridError::InvalidDimensions)
    );
    assert_eq!(
        check(Mat3::IDENTITY, [2; 3], [1; 3]),
        Some(GridError::ResamplingGeometryMismatch)
    );
    assert_eq!(
        check(Mat3::ZERO, [2; 3], [2; 3]),
        Some(GridError::InvalidVoxelSpacing)
    );
    assert_eq!(
        check(Mat3::from_cols(Vec3::X, Vec3::X, Vec3::Z), [2; 3], [2; 3]),
        Some(GridError::SingularTransform)
    );
    assert_eq!(
        check(Mat3::from_cols(Vec3::NAN, Vec3::Y, Vec3::Z), [2; 3], [2; 3]),
        Some(GridError::NonFiniteTransform)
    );
    assert_eq!(
        check(
            Mat3::from_diagonal(Vec3::new(1e-8, 1.0, 10.0)),
            [2; 3],
            [2; 3]
        ),
        Some(GridError::IllConditionedTransform)
    );
}

#[test]
fn acquisition_order_uses_ipp_and_rejects_missing_slice_gap() {
    let origin = Vec3::new(15.0, 20.0, -50.0);
    let delta = Vec3::new(0.35, -0.60, 2.0);
    let slice = |z: u16| {
        (
            Geometry {
                origin: origin + delta * f32::from(z),
                column: Vec3::X,
                row: Vec3::Y,
                spacing: [0.7, 1.2],
            },
            z,
        )
    };
    let mut reversed = [slice(2), slice(1), slice(0)];
    let actual = Volume::order_slices([7, 5], &mut reversed).unwrap();
    assert!(actual.abs_diff_eq(delta, 2e-6));
    assert_eq!(reversed.map(|(_, z)| z), [0, 1, 2]);
    assert!(Volume::order_slices([7, 5], &mut [slice(0), slice(1), slice(3)]).is_err());
}

fn unsigned_dicom_values() -> Vec<f32> {
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    let temp = tempfile::tempdir().unwrap();
    for slice in [1, 0] {
        let mut object = dicom::tests::ct(100 + slice, slice as f32 * 2.5, slice, "1.2.3.8");
        object.put(DataElement::new(
            Tag(0x0028, 0x0103),
            VR::US,
            PrimitiveValue::from(0u16),
        ));
        object
            .write_to_file(temp.path().join(format!("{slice}.dcm")))
            .unwrap();
    }
    let parsed = dicom::import_paths(&[temp.path().into()], None).unwrap();
    let volume = parsed.series[0].volume().unwrap();
    let values: Vec<f32> = volume
        .slices
        .iter()
        .flat_map(|plane| plane.values.iter().copied())
        .collect();
    // 0xBFFA masked to unsigned 12-bit 0xFFA, rescaled with slope 2.5 and offset −1024.
    assert_eq!(
        values,
        [
            9201.0, -949.0, 4093.5, 4096.0, 9201.0, -941.5, 4093.5, 4096.0
        ]
    );
    values
}

#[test]
fn unsigned_dicom_affine_calibration_precedes_gpu_encoding() {
    unsigned_dicom_values();
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Probe {
    index: [f32; 4],
    origin: [f32; 4],
    direction: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ResultRow {
    nearest: [f32; 4],
    manual: [f32; 4],
    active: [f32; 4],
    uvw: [f32; 4],
    round_trip: [f32; 4],
    geometry: [f32; 4],
    interval_and_step: [f32; 4],
    central: GradientProbe,
    one_sided: GradientProbe,
    transform: [f32; 4],
    capped_ray: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GradientProbe {
    patient_and_magnitude: [f32; 4],
    normal_and_validity: [f32; 4],
}

const PROBE_WGSL: &str = r#"
struct Probe { index: vec4f, origin: vec4f, direction: vec4f }
struct GradientProbe { patient_and_magnitude: vec4f, normal_and_validity: vec4f }
fn output_gradient(g: Gradient) -> GradientProbe {
    return GradientProbe(vec4f(g.patient, g.magnitude),
        vec4f(g.toward_density, select(0.0, 1.0, g.normal_valid)));
}
struct Row {
    nearest: vec4f, manual: vec4f, selected: vec4f,
    uvw: vec4f, round_trip: vec4f, geometry: vec4f, interval_and_step: vec4f,
    central: GradientProbe, one_sided: GradientProbe, transform: vec4f, capped_ray: vec4f,
}
@group(1) @binding(0) var<storage, read> probes: array<Probe>;
@group(1) @binding(1) var<storage, read_write> rows: array<Row>;
@compute @workgroup_size(32)
fn probes_3d(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= arrayLength(&probes) { return; }
    let input = probes[id.x];
    let dims = vec3i(textureDimensions(density_texture));
    let index = input.index.xyz;
    let nearest = nearest_density(index, dims);
    let manual = manual_density(index, dims);
    let linear = linear_density(index, dims);
    let uvw = index_to_texture(index, vec3f(dims));
    let inverse = transpose(view.gradient_to_world);
    let origin_index = inverse * input.origin.xyz;
    let interval = ray_interval(
        origin_index, inverse * input.direction.xyz,
        view.cell_low.xyz, view.cell_high.xyz, vec2f(-10000.0, 10000.0),
    );
    var step = vec2f(0.0);
    if interval.x < interval.y {
        step = ray_step(max(interval.y - 0.07, interval.x), interval.y, 0.3);
    }
    // Exercise the long-ray bound at varied physical scales and signed entries.
    let entry = input.origin.w;
    let exit = entry + input.direction.w;
    let stride = (exit - entry) / 1919.0;
    var last = entry;
    var visited = 0u;
    var min_segment = stride;
    for (var i = 1u; i <= 1920u && last < exit; i++) {
        let next = ray_boundary(entry, exit, stride, i);
        min_segment = min(min_segment, next - last);
        visited = i;
        last = next;
    }
    let center = voxel(index);
    rows[id.x] = Row(
        vec4f(nearest, decode_density(nearest, view.density.x, view.flags.z != 0u)),
        vec4f(manual, decode_density(manual, view.density.x, view.flags.z != 0u)),
        vec4f(linear, center),
        vec4f(uvw, 0.0),
        vec4f(texture_to_index(uvw, vec3f(dims)), 0.0),
        vec4f(origin_index, select(0.0, 1.0, inside_cells(index, view.cell_low.xyz, view.cell_high.xyz))),
        vec4f(interval, step),
        output_gradient(physical_gradient(index, dims, center, false)),
        output_gradient(physical_gradient(index, dims, center, true)),
        vec4f(view.gradient_to_world * vec3f(0.5, -1.25, 2.0), 0.0),
        vec4f(exit - last, f32(visited), min_segment, stride),
    );
}
"#;

#[derive(Default)]
struct ErrorStats {
    max: f64,
    sum: f64,
    count: usize,
}

impl ErrorStats {
    fn record(&mut self, measured: f64, expected: f64, tolerance: f64) {
        let delta = (measured - expected).abs();
        assert!(
            delta <= tolerance,
            "{measured} vs {expected}, error {delta} exceeds {tolerance}"
        );
        self.max = self.max.max(delta);
        self.sum += delta;
        self.count += 1;
    }

    fn print(&self, name: &str) {
        eprintln!(
            "C03 {name}: n={} max={:.9} mean={:.9}",
            self.count,
            self.max,
            self.sum / self.count as f64
        );
    }
}

fn cpu_sample(raw: &[[f64; 2]], size: [usize; 3], index: [f32; 3], nearest: bool) -> [f64; 2] {
    let p = index.map(f64::from);
    let lower = p.map(|x| {
        if nearest {
            (x + 0.5).floor()
        } else {
            x.floor()
        }
    });
    let count = if nearest { 1 } else { 8 };
    let mut out = [0.0; 2];
    for neighbor in 0..count {
        let mut weight = 1.0;
        let at: [usize; 3] = std::array::from_fn(|axis| {
            let upper = neighbor & (1 << axis) != 0;
            if !nearest {
                let fraction = p[axis] - lower[axis];
                weight *= if upper { fraction } else { 1.0 - fraction };
            }
            (lower[axis] as isize + isize::from(upper)).clamp(0, size[axis] as isize - 1) as usize
        });
        let value = raw[(at[2] * size[1] + at[1]) * size[0] + at[0]];
        out[0] += weight * value[0];
        out[1] += weight * value[1];
    }
    out
}

fn decode_cpu(raw: [f64; 2], scale: f64, masked: bool) -> [f64; 2] {
    match (masked, raw[1] >= 0.85) {
        (true, false) => [0.0, 0.0],
        (true, true) => [raw[0] / raw[1] * scale, 1.0],
        (false, _) => [raw[0] * scale, 1.0],
    }
}

struct Fixture {
    name: &'static str,
    size: [usize; 3],
    values: Vec<f32>,
    validity: Option<Vec<bool>>,
    support: bool,
    scale: f32,
}

impl Fixture {
    fn new(name: &'static str, size: [usize; 3], value: impl Fn(f32, f32, f32) -> f32) -> Self {
        let [w, h, d] = size;
        let values = (0..w * h * d)
            .map(|i| value((i % w) as f32, (i / w % h) as f32, (i / (w * h)) as f32))
            .collect();
        Self {
            name,
            size,
            values,
            validity: None,
            support: false,
            scale: 1.0,
        }
    }

    fn half_samples(&self, errors: &mut ErrorStats) -> (Vec<[f64; 2]>, Vec<f16>) {
        let mut upload = Vec::new();
        let mut reference = Vec::new();
        for (i, &value) in self.values.iter().enumerate() {
            let valid = self.validity.as_ref().is_none_or(|v| v[i]);
            let code = if valid {
                f16::from_f32(value / self.scale)
            } else {
                f16::ZERO
            };
            let decoded = f64::from(code.to_f32());
            if valid {
                // Binary16 relative half-ULP and subnormal half-step, in scalar units.
                let visible = f64::from(value);
                errors.record(
                    decoded * f64::from(self.scale),
                    visible,
                    visible.abs() / 2048.0 + f64::from(self.scale) * 2f64.powi(-25) + 1e-4,
                );
            }
            upload.push(code);
            if self.validity.is_some() {
                upload.push(if valid { f16::ONE } else { f16::ZERO });
            }
            reference.push([decoded, if valid { 1.0 } else { 0.0 }]);
        }
        (reference, upload)
    }
}

fn probe_layout_entry(binding: u32, read_only: bool) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::COMPUTE,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn buffer(device: &Device, name: &str, data: &[u8], usage: BufferUsages) -> Buffer {
    device.create_buffer_init(&util::BufferInitDescriptor {
        label: Some(name),
        contents: data,
        usage,
    })
}

fn texture_view(
    device: &Device,
    queue: &Queue,
    size: [usize; 3],
    format: TextureFormat,
    data: &[u8],
) -> TextureView {
    let size = Extent3d {
        width: size[0] as u32,
        height: size[1] as u32,
        depth_or_array_layers: size[2] as u32,
    };
    let texture = device.create_texture(&TextureDescriptor {
        label: Some("C03 synthetic sampler input"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D3,
        format,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let row = size.width * (format.block_copy_size(None).unwrap());
    queue.write_texture(
        texture.as_image_copy(),
        data,
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row),
            rows_per_image: Some(size.height),
        },
        size,
    );
    texture.create_view(&Default::default())
}

fn probe_readback(
    device: &Device,
    queue: &Queue,
    fixture: &Fixture,
    grid: &Grid,
    sampling: Sampling,
    encoded: &[f16],
    points: &[Probe],
) -> Vec<ResultRow> {
    let source = format!("{}\n{PROBE_WGSL}", sampling.source(true));
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("Production RE2 sampling + readback entry"),
        source: ShaderSource::Wgsl(source.into()),
    });
    let volume_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &volume_entries(ShaderStages::COMPUTE, sampling, true),
    });
    let probe_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[probe_layout_entry(0, true), probe_layout_entry(1, false)],
    });
    let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[&volume_layout, &probe_layout],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: Some(&layout),
        module: &shader,
        entry_point: Some("probes_3d"),
        compilation_options: Default::default(),
        cache: None,
    });
    let masked = fixture.validity.is_some();
    let format = if masked {
        TextureFormat::Rg16Float
    } else {
        TextureFormat::R16Float
    };
    let texture = texture_view(
        device,
        queue,
        fixture.size,
        format,
        bytemuck::cast_slice(encoded),
    );
    let support = texture_view(device, queue, [2, 1, 1], TextureFormat::R8Unorm, &[0, 255]);
    let occupancy = texture_view(device, queue, [1; 3], TextureFormat::R8Uint, &[0]);
    let dummy = device
        .create_texture(&TextureDescriptor {
            label: Some("Unused LUT in sampling probes"),
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba16Float,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let sampler = device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..Default::default()
    });
    let m = grid.mm_to_index.transpose();
    let mut params = Uniforms::zeroed();
    params.cell_low = grid.source_bounds[0].extend(0.0).to_array();
    params.cell_high = grid.source_bounds[1].extend(0.0).to_array();
    params.gradient_to_world = [m.x_axis, m.y_axis, m.z_axis].map(|v| v.extend(0.0).to_array());
    params.density[0] = fixture.scale;
    params.density[2] = f32::from(u8::from(sampling == Sampling::Nearest));
    params.flags[2] = u32::from(masked);
    params.flags[3] = u32::from(fixture.support);
    let uniform = buffer(
        device,
        "Synthetic projection ABI",
        bytemuck::bytes_of(&params),
        BufferUsages::UNIFORM,
    );
    let volume_binding = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &volume_layout,
        entries: &[
            binding(0, uniform.as_entire_binding()),
            binding(1, BindingResource::TextureView(&texture)),
            binding(2, BindingResource::TextureView(&dummy)),
            binding(3, BindingResource::TextureView(&support)),
            binding(4, BindingResource::Sampler(&sampler)),
            binding(7, BindingResource::TextureView(&dummy)),
            binding(9, BindingResource::TextureView(&occupancy)),
        ],
    });
    let probes = buffer(
        device,
        "C03 query points",
        bytemuck::cast_slice(points),
        BufferUsages::STORAGE,
    );
    let byte_len = (points.len() * size_of::<ResultRow>()) as u64;
    let create_buffer = |usage| {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: byte_len,
            usage,
            mapped_at_creation: false,
        })
    };
    let result = create_buffer(BufferUsages::STORAGE | BufferUsages::COPY_SRC);
    let staging = create_buffer(BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    let probe_binding = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &probe_layout,
        entries: &[
            binding(0, probes.as_entire_binding()),
            binding(1, result.as_entire_binding()),
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &volume_binding, &[]);
        pass.set_bind_group(1, &probe_binding, &[]);
        pass.dispatch_workgroups((points.len() as u32).div_ceil(32), 1, 1);
    }
    encoder.copy_buffer_to_buffer(&result, 0, &staging, 0, byte_len);
    queue.submit([encoder.finish()]);
    let (send, receive) = std::sync::mpsc::channel();
    staging
        .slice(..)
        .map_async(MapMode::Read, move |result| send.send(result).unwrap());
    device.poll(PollType::wait_indefinitely()).unwrap();
    receive.recv().unwrap().unwrap();
    bytemuck::cast_slice::<u8, ResultRow>(&staging.slice(..).get_mapped_range()).to_vec()
}

#[test]
#[ignore = "requires a wgpu adapter (software Vulkan is sufficient)"]
fn production_wgsl_coordinates_and_samplers_read_back() {
    let instance = Instance::new(&InstanceDescriptor::from_env_or_default());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    eprintln!(
        "C03 sampling adapter={:?} device_features={:?}",
        adapter.get_info(),
        device.features()
    );
    let dims = [7, 5, 4];
    let mut padding = Fixture::new("padding", dims, |_, _, _| -937.25);
    padding.validity = Some(
        (0..padding.values.len())
            .map(|i| i % dims[0] != 3)
            .collect(),
    );
    let mut support = Fixture::new("support", dims, |x, y, z| (x + 2.0 * y - z) * 20.0);
    support.support = true;
    let mut unsigned = Fixture::new("unsigned DICOM", [2; 3], |_, _, _| 0.0);
    unsigned.values = unsigned_dicom_values();
    unsigned.scale = 2.5;
    let all = [
        Fixture::new("constant", dims, |_, _, _| -2500.3),
        Fixture::new("ramp-x", dims, |x, _, _| x * 32.0 - 96.0),
        Fixture::new("ramp-y", dims, |_, y, _| y * 16.0 - 32.0),
        Fixture::new("ramp-z", dims, |_, _, z| z * 8.0 - 20.0),
        Fixture::new("3D ramp", dims, |x, y, z| {
            x * 16.0 - y * 32.0 + z * 4.0 - 47.0
        }),
        Fixture::new(
            "step",
            dims,
            |x, _, _| if x < 3.0 { -945.0 } else { 2100.0 },
        ),
        Fixture::new("sphere", dims, |x, y, z| {
            if Vec3::new(x - 3.0, y - 2.0, z - 1.5).length() < 2.2 {
                530.0
            } else {
                -110.0
            }
        }),
        Fixture::new("one-to-two-voxel structure", dims, |x, y, _| {
            if x == 3.0 && (1.0..=2.0).contains(&y) {
                890.0
            } else {
                -70.0
            }
        }),
        Fixture::new("checkerboard", dims, |x, y, z| {
            if (x + y + z).rem_euclid(2.0) == 0.0 {
                -1024.0
            } else {
                640.0
            }
        }),
        Fixture::new("singleton axes", [1, 4, 1], |_, y, _| 19.0 * y - 81.0),
        padding,
        support,
        unsigned,
    ];
    let mut quant = ErrorStats::default();
    let mut coordinates = ErrorStats::default();
    let mut nearest = ErrorStats::default();
    let mut manual_encoded = ErrorStats::default();
    let mut hardware_encoded = ErrorStats::default();
    let mut manual_scalar = ErrorStats::default();
    let mut hardware_scalar = ErrorStats::default();
    let mut ray = ErrorStats::default();
    for fixture in all {
        let basis = if fixture.name == "3D ramp" {
            Mat3::from_rotation_z(0.7)
                * Mat3::from_cols(Vec3::X, 2.0 * Vec3::Y, Vec3::new(0.2, 0.3, 1.5))
        } else {
            Mat3::from_diagonal(Vec3::new(0.5, 1.0, 3.0))
        };
        let grid = Grid::new(
            Vec3::new(100.0, -20.0, 46.0),
            basis,
            fixture.size,
            fixture.size,
        )
        .unwrap();
        let (reference, encoded) = fixture.half_samples(&mut quant);
        let limit = grid.dimensions() - 0.5;
        let mut probe_points: Vec<Vec3> = vec![
            Vec3::ZERO,
            grid.dimensions() - 1.0,
            limit,
            Vec3::splat(-0.5),
            Vec3::splat(-0.75),
        ];
        for i in 0..96 {
            let fraction = Vec3::new(
                (17 * i % 107) as f32,
                (31 * i % 109) as f32,
                (47 * i % 113) as f32,
            ) / 16.0;
            probe_points.push((fraction - 0.5).min(limit));
        }
        // Parallel inside/outside, starting inside, reverse and parallel on face.
        let rays = [
            (Vec3::new(-1.0, 0.0, 0.0), Vec3::X),
            (Vec3::new(-1.0, -1.0, 0.0), Vec3::X),
            (Vec3::ZERO, -Vec3::X),
            (Vec3::new(0.0, -0.5, 0.0), Vec3::X),
            (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, -1.0, 0.0)),
        ];
        let points: Vec<_> = probe_points
            .iter()
            .enumerate()
            .map(|(i, &point)| {
                let (origin, dir) = rays[i % rays.len()];
                Probe {
                    index: point.extend(0.0).to_array(),
                    origin: (basis * origin)
                        .extend([-640.0, -0.003, 0.0, 1000.0][i % 4])
                        .to_array(),
                    direction: (basis * dir)
                        .normalize()
                        .extend([620.8, 0.006, 3.2, 900.1][i % 4])
                        .to_array(),
                }
            })
            .collect();

        let max_code = reference.iter().map(|v| v[0].abs()).fold(1.0, f64::max);
        let scalar_tol = 3e-6 * max_code;
        // A portable bound for up to 1/16 fractional-coordinate uncertainty
        // per axis. The llvmpipe measurements are reported separately.
        let hardware_tol = scalar_tol + 3.0 * 2.0 * max_code / 16.0;
        let masked = fixture.validity.is_some();
        let format = if masked {
            TextureFormat::Rg16Float
        } else {
            TextureFormat::R16Float
        };
        let filterable = adapter
            .get_texture_format_features(format)
            .flags
            .contains(TextureFormatFeatureFlags::FILTERABLE);
        let default_path = Sampling::select(None, filterable);
        for sampling in [Sampling::Manual, Sampling::Nearest, default_path] {
            let rows = probe_readback(
                &device, &queue, &fixture, &grid, sampling, &encoded, &points,
            );
            for (i, observed) in rows.iter().enumerate() {
                let [remaining, visited, min_segment, stride] = observed.capped_ray;
                assert_eq!(remaining, 0.0);
                assert!((1919.0..=1920.0).contains(&visited));
                assert!(min_segment.is_finite() && min_segment > 0.0 && min_segment <= stride);
                let p = probe_points[i];
                let nearest_ref = cpu_sample(&reference, fixture.size, p.to_array(), true);
                let linear_ref = cpu_sample(&reference, fixture.size, p.to_array(), false);
                let visibility = decode_cpu(linear_ref, f64::from(fixture.scale), masked);
                nearest.record(f64::from(observed.nearest[0]), nearest_ref[0], 0.0);
                assert_eq!(
                    &observed.nearest[2..],
                    &decode_cpu(nearest_ref, f64::from(fixture.scale), masked).map(|v| v as f32)
                );
                manual_encoded.record(f64::from(observed.manual[0]), linear_ref[0], scalar_tol);
                assert!((f64::from(observed.manual[1]) - linear_ref[1]).abs() < 2e-6 || !masked);
                assert_eq!(f64::from(observed.manual[3]), visibility[1]);
                manual_scalar.record(
                    f64::from(observed.manual[2]),
                    visibility[0],
                    scalar_tol * f64::from(fixture.scale) * 2.0,
                );
                if sampling == Sampling::Hardware {
                    hardware_encoded.record(
                        f64::from(observed.active[0]),
                        linear_ref[0],
                        hardware_tol,
                    );
                } else {
                    manual_encoded.record(f64::from(observed.active[0]), linear_ref[0], scalar_tol);
                }
                let hidden = fixture.support && p.x >= (fixture.size[0] - 1) as f32 * 0.5;
                let active_ref = if hidden {
                    [0.0, 0.0]
                } else if sampling == Sampling::Nearest {
                    decode_cpu(nearest_ref, f64::from(fixture.scale), masked)
                } else {
                    visibility
                };
                if sampling != Sampling::Hardware || !masked || (linear_ref[1] - 0.85).abs() > 0.01
                {
                    assert_eq!(
                        f64::from(observed.active[3]),
                        active_ref[1],
                        "{}",
                        fixture.name
                    );
                    let tolerance = if sampling == Sampling::Hardware {
                        hardware_tol
                    } else {
                        scalar_tol
                    };
                    let stats = if sampling == Sampling::Hardware {
                        &mut hardware_scalar
                    } else {
                        &mut manual_scalar
                    };
                    stats.record(
                        f64::from(observed.active[2]),
                        active_ref[0],
                        tolerance * f64::from(fixture.scale) * 2.0,
                    );
                }
                let point = p.as_dvec3();
                let uvw = (point + 0.5) / grid.dimensions().as_dvec3();
                let origin = rays[i % rays.len()].0;
                for axis in 0..3 {
                    coordinates.record(f64::from(observed.uvw[axis]), uvw[axis], 2e-6);
                    coordinates.record(f64::from(observed.round_trip[axis]), point[axis], 2e-6);
                    coordinates.record(
                        f64::from(observed.geometry[axis]),
                        f64::from(origin[axis]),
                        2e-6,
                    );
                }
                assert_eq!(
                    observed.geometry[3] != 0.0,
                    p.cmpge(grid.source_bounds[0]).all() && p.cmple(limit).all()
                );

                let x_mm = basis.x_axis.length();
                let x_edge = grid.dimensions().x - 0.5;
                let expected = match i % rays.len() {
                    0 => [0.5 * x_mm, (x_edge + 1.0) * x_mm],
                    1 => [0.0, 0.0],
                    2 => [-x_edge * x_mm, 0.5 * x_mm],
                    // Use a diagonal affine for exact face and tangent constructions.
                    3 if fixture.name != "3D ramp" => [-0.5 * x_mm, x_edge * x_mm],
                    4 if fixture.name != "3D ramp" => [0.0, 0.0],
                    _ => continue,
                };
                for (value, reference) in observed.interval_and_step[..2].iter().zip(expected) {
                    ray.record(f64::from(*value), f64::from(reference), 6e-6);
                }
                let exit = expected[1];
                let len = (exit - expected[0]).clamp(0.0, 0.07);
                ray.record(
                    f64::from(observed.interval_and_step[2]),
                    f64::from(exit - len * 0.5),
                    6e-6,
                );
                ray.record(
                    f64::from(observed.interval_and_step[3]),
                    f64::from(len),
                    6e-6,
                );
            }
        }
        eprintln!(
            "C03 sampling fixture {} {:?}: {} probes/method",
            fixture.name,
            fixture.size,
            points.len()
        );
    }
    quant.print("f16 storage scalar units");
    coordinates.print("coordinate components");
    nearest.print("nearest raw");
    manual_encoded.print("manual interpolation in encoded units");
    manual_scalar.print("manual and nearest in calibrated scalar units");
    if hardware_encoded.count > 0 {
        hardware_encoded.print("hardware interpolation in encoded units");
        hardware_scalar.print("hardware interpolation in calibrated scalar units");
    }
    ray.print("ray intervals and final partial steps in mm");
}
