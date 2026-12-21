use super::*;
use crate::lut::Preset;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Layer {
    rgb_sigma: [f32; 4],
    distance_mask_ref_repeat: [f32; 4],
}

impl Layer {
    fn new(color: [f32; 3], extinction: f32, mm: f32) -> Self {
        Self {
            rgb_sigma: [color[0], color[1], color[2], extinction],
            distance_mask_ref_repeat: [mm, 1.0, 0.0, 1.0],
        }
    }

    fn repeated(mut self, count: u32) -> Self {
        self.distance_mask_ref_repeat[3] =
            (count as f32).copysign(self.distance_mask_ref_repeat[3]);
        self
    }

    fn attenuated(mut self, weight: f32) -> Self {
        self.distance_mask_ref_repeat[1] = weight;
        self
    }

    fn referenced(mut self, reference_mm: f32) -> Self {
        self.distance_mask_ref_repeat[2] = reference_mm;
        self.distance_mask_ref_repeat[3] = -self.distance_mask_ref_repeat[3].abs();
        self
    }
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Probe {
    span: [u32; 4],
    material: [f32; 4],
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Output {
    color_alpha: [f32; 4],
    transmittance_and_segment: [f32; 4],
    display: [f32; 4],
    optical_lut: [f32; 4],
}

const PROBES: &str = r#"
struct Layer { rgb_sigma: vec4f, distance_mask_ref_repeat: vec4f }
struct Probe { span: vec4u, material: vec4f }
struct Output {
    color_alpha: vec4f, transmittance_and_segment: vec4f, display: vec4f, optical_lut: vec4f
}
@group(1) @binding(0) var<storage, read> layers: array<Layer>;
@group(1) @binding(1) var<storage, read> queries: array<Probe>;
@group(1) @binding(2) var<storage, read_write> outputs: array<Output>;
@compute @workgroup_size(32)
fn optics_readback(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= arrayLength(&queries) { return; }
    let query = queries[id.x];
    var ray = Accumulation(vec3f(0.0), 1.0, 0.0);
    var first = Segment(0.0, 1.0);
    var first_sigma = 0.0;
    for (var k = query.span.x; k < query.span.y; k++) {
        let layer = layers[k];
        let p = layer.distance_mask_ref_repeat;
        var sigma = layer.rgb_sigma.w;
        if p.w < 0.0 { sigma = extinction_from_reference(sigma, p.z); }
        let effective = scaled_extinction(sigma, p.y);
        let segment = segment_optics(effective, p.x);
        if k == query.span.x {
            first = segment;
            first_sigma = effective;
        }
        for (var j = 0u; j < u32(abs(p.w)); j++) {
            if query.span.z != 0u && ray.transmittance <= 0.013 { break; }
            ray = accumulate(ray, segment, layer.rgb_sigma.rgb);
        }
    }
    let mat = optical_material(query.material.x);
    let output = vec4f(ray.color_linear, ray.opacity);
    outputs[id.x] = Output(output, vec4f(ray.transmittance, first.opacity, first.transmittance, first_sigma),
        display_color(output, query.span.w != 0u), vec4f(mat.color_linear, mat.extinction_per_mm));
}
"#;

fn reference_sigma(a: f64, mm: f64) -> f64 {
    if !(0.0..=1.0).contains(&a) || !mm.is_finite() || mm <= 0.0 {
        0.0
    } else if a == 1.0 {
        80.0 / mm
    } else {
        -(-a).ln_1p() / mm
    }
}

fn reference_segment(layer: Layer) -> (f64, f64, f64) {
    let [mm, weight, reference, repeat] = layer.distance_mask_ref_repeat.map(f64::from);
    let a = f64::from(layer.rgb_sigma[3]);
    let sigma = if repeat < 0.0 {
        reference_sigma(a, reference)
    } else {
        a
    };
    let valid = |v: f64| v.is_finite() && v > 0.0;
    let depth = if valid(sigma) && valid(mm) && valid(weight) {
        sigma * mm * weight
    } else {
        0.0
    };
    let effective = if valid(sigma) && valid(weight) {
        sigma * weight
    } else {
        0.0
    };
    (depth, -(-depth).exp_m1(), effective)
}

fn reference(layers: &[Layer], early: bool) -> ([f64; 4], f64) {
    // Independent analytic depth sum and independent per-layer emission sum.
    let mut total_depth: f64 = 0.0;
    let mut color = [0.0; 4];
    for layer in layers {
        let (depth, opacity, _) = reference_segment(*layer);
        for _ in 0..layer.distance_mask_ref_repeat[3].abs() as u32 {
            let leading = (-total_depth).exp();
            if early && leading <= 0.013 {
                break;
            }
            for (dst, source) in color[..3].iter_mut().zip(layer.rgb_sigma) {
                *dst += leading * opacity * f64::from(source);
            }
            total_depth += depth;
        }
    }
    color[3] = -(-total_depth).exp_m1();
    (color, (-total_depth).exp())
}

fn analytic_cases() -> Vec<Vec<Layer>> {
    let material = |mm| Layer::new([0.3, 0.8, 0.5], 0.2, mm);
    let red = Layer::new([1.0, 0.0, 0.0], 0.4, 1.0);
    let green = Layer::new([0.0, 1.0, 0.0], 1.0, 1.0);
    let opaque = Layer::new([0.2, 0.1, 0.7], 1.0, 0.7).referenced(0.7);
    let transparent = Layer::new([0.9, 0.4, 0.1], 0.0, 1.0);
    let mut rows = vec![
        vec![],
        vec![material(10.0)],
        vec![material(1.0).repeated(10)],
        vec![material(0.5).repeated(20)],
        vec![material(2.0), material(7.75), material(0.25)],
        vec![red, green],
        vec![green, red],
        vec![red, green, red, transparent],
        vec![transparent],
        vec![opaque, green],
        vec![green, opaque],
        vec![material(0.0)],
        vec![material(-1.0)],
        vec![material(f32::NAN)],
        vec![Layer::new([0.0; 3], -0.5, 1.0)],
        vec![Layer::new([0.0; 3], f32::INFINITY, 1.0)],
        vec![Layer::new([1.0; 3], 1e-8, 1.0).repeated(1920)],
        vec![material(1000.0)],
    ];
    rows.extend(
        [0.0, 0.25, 0.5, 0.75, 1.0, -0.25, f32::NAN].map(|w| vec![material(10.0).attenuated(w)]),
    );
    for a in [0.0, 1e-8, 0.031, 0.08, 0.99999, 1.0, 1.5, -0.5] {
        for mm in [0.125, 1.0, 2.5, 0.0, -1.0, f32::NAN] {
            rows.push(vec![Layer::new([0.5; 3], a, 1.25).referenced(mm)]);
        }
    }
    for k in 0..=32 {
        rows.push(vec![Layer::new([0.5; 3], k as f32 * 0.03125, 2.0)]);
        rows.push(vec![material(k as f32 * 0.125)]);
    }
    rows
}

#[test]
fn analytical_partition_order_and_termination_bounds() {
    let cases = analytic_cases();
    let expected = (-2.0_f64).exp();
    for layers in &cases[1..=4] {
        assert!((reference(layers, false).1 - expected).abs() < 5e-9);
    }
    let (a, t) = reference(&cases[5], false);
    let (b, r) = reference(&cases[6], false);
    assert_eq!(t, r);
    assert_ne!(a[..3], b[..3]);
    for channel in 0..3 {
        assert!(a[channel] + t <= 1.0); // White background; black is a[channel].
    }
    let mut ray = vec![Layer::new([1.0; 3], 0.8, 1.0).repeated(32)];
    let (full, _) = reference(&ray, false);
    let (truncated, remaining) = reference(&ray, true);
    for channel in 0..4 {
        assert!(full[channel] - truncated[channel] <= remaining && remaining <= 0.013);
    }
    ray.clear();
    assert_eq!(reference(&ray, false), ([0.0; 4], 1.0));
}

#[test]
fn presets_preserve_extinction_and_encode_linear_color() {
    for preset in Preset::ALL.into_iter().chain(crate::lut::Tissue::ALL.map(Preset::Experimental)) {
        let table = preset.table();
        for row in table {
            let encoded = crate::volume_engine::re2::optics::encode_material(row);
            assert_eq!(encoded[3], f16::from_f32(row[3]));
            for channel in 0..3 {
                let v = f64::from(row[channel]);
                let linear = if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                };
                assert!((f64::from(encoded[channel].to_f32()) - linear).abs() <= 0.00025);
            }
        }
    }
}

#[test]
#[ignore = "requires a wgpu adapter (software Vulkan is sufficient)"]
fn production_wgsl_optics_readback() {
    let instance = Instance::new(&InstanceDescriptor::from_env_or_default());
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        .expect("headless wgpu adapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&DeviceDescriptor::default())).unwrap();
    let mut cases = analytic_cases();
    cases.push(vec![Layer::new([1.0; 3], 0.8, 1.0).repeated(32)]);
    let authored: [[f32; 4]; 8] = std::array::from_fn(|i| {
        [
            i as f32 / 7.0,
            0.5,
            1.0 - i as f32 / 7.0,
            if i == 3 {
                0.75
            } else if i == 6 {
                0.1875
            } else {
                0.0
            },
        ]
    });
    let encoded = authored.map(crate::volume_engine::re2::optics::encode_material);
    let extent = Extent3d {
        width: 8,
        height: 1,
        depth_or_array_layers: 1,
    };
    let lut = device
        .create_texture_with_data(
            &queue,
            &TextureDescriptor {
                label: Some("C05 peak and palette"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba16Float,
                usage: TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&encoded),
        )
        .create_view(&Default::default());
    let sampler = device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..Default::default()
    });
    let mut params = Uniforms::zeroed();
    params.transfer = [-4.0, 0.125, 1.0, 0.0];
    let params = buffer(
        &device,
        "Optical domain",
        bytemuck::bytes_of(&params),
        BufferUsages::UNIFORM,
    );
    let mut queries = Vec::new();
    let mut layers = Vec::new();
    let positions = [-9.0, -4.0, -3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 9.0];
    for (i, case) in cases.iter().enumerate() {
        let start = layers.len() as u32;
        layers.extend(case);
        let end = layers.len() as u32;
        for srgb in [0, 1] {
            for early in [0, 1] {
                queries.push(Probe {
                    span: [start, end, early, srgb],
                    material: [positions[i % positions.len()], 0.0, 0.0, 0.0],
                });
            }
        }
    }
    for i in 0..15 {
        // Every node and midpoint, including the one-texel opacity peak.
        queries.push(Probe {
            span: [0; 4],
            material: [-4.0 + i as f32 * (8.0 / 14.0), 0.0, 0.0, 0.0],
        });
    }
    let input = buffer(
        &device,
        "Optical layers",
        bytemuck::cast_slice(&layers),
        BufferUsages::STORAGE,
    );
    let queries_gpu = buffer(
        &device,
        "Optical queries",
        bytemuck::cast_slice(&queries),
        BufferUsages::STORAGE,
    );
    let bytes = (queries.len() * size_of::<Output>()) as u64;
    let allocate = |usage| {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: bytes,
            usage,
            mapped_at_creation: false,
        })
    };
    let output_gpu = allocate(BufferUsages::STORAGE | BufferUsages::COPY_SRC);
    let readback = allocate(BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    for filter in [true, false] {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("C05 production optics probes"),
            source: ShaderSource::Wgsl(
                format!("{}\n{PROBES}", Sampling::Manual.source(filter)).into(),
            ),
        });
        let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &shader,
            entry_point: Some("optics_readback"),
            compilation_options: Default::default(),
            cache: None,
        });
        let mut entries = vec![
            binding(0, params.as_entire_binding()),
            binding(7, BindingResource::TextureView(&lut)),
        ];
        if filter {
            entries.push(binding(4, BindingResource::Sampler(&sampler)));
        }
        let material = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let buffers = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(1),
            entries: &[
                binding(0, input.as_entire_binding()),
                binding(1, queries_gpu.as_entire_binding()),
                binding(2, output_gpu.as_entire_binding()),
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &material, &[]);
            pass.set_bind_group(1, &buffers, &[]);
            pass.dispatch_workgroups((queries.len() as u32).div_ceil(32), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output_gpu, 0, &readback, 0, bytes);
        queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(MapMode::Read, move |result| send.send(result).unwrap());
        device.poll(PollType::wait_indefinitely()).unwrap();
        receive.recv().unwrap().unwrap();
        let data = readback.slice(..).get_mapped_range();
        let mut rgb = ErrorStats::default();
        let mut opacity = ErrorStats::default();
        let mut transmittance = ErrorStats::default();
        let mut lut_error = ErrorStats::default();
        let mut display = ErrorStats::default();
        let mut sum_squares = 0.0;
        for (i, (query, row)) in queries
            .iter()
            .zip(bytemuck::cast_slice::<u8, Output>(&data))
            .enumerate()
        {
            let [start, end, early, srgb] = query.span;
            let source = &layers[start as usize..end as usize];
            let (expected, transmitted) = reference(source, early != 0);
            let final_color = row.color_alpha.map(f64::from);
            for channel in 0..3 {
                rgb.record(final_color[channel], expected[channel], 4e-6);
                sum_squares += (final_color[channel] - expected[channel]).powi(2);
                let straight = if expected[3] > 0.0 {
                    expected[channel] / expected[3]
                } else {
                    0.0
                };
                let encoded = if straight <= 0.0031308 {
                    12.92 * straight
                } else {
                    1.055 * straight.powf(1.0 / 2.4) - 0.055
                };
                display.record(
                    f64::from(row.display[channel]),
                    if srgb == 0 {
                        encoded * expected[3]
                    } else {
                        expected[channel]
                    },
                    4e-6,
                );
            }
            opacity.record(final_color[3], expected[3], 4e-6);
            transmittance.record(
                f64::from(row.transmittance_and_segment[0]),
                transmitted,
                4e-6,
            );
            if let Some(first) = source.first() {
                let (depth, alpha, sigma) = reference_segment(*first);
                let actual = f64::from(row.transmittance_and_segment[1]);
                assert!(
                    (actual - alpha).abs() <= 3e-7,
                    "alpha probe {i}: {actual} vs {alpha}"
                );
                if alpha > 0.0 && alpha < 0.031 {
                    assert!(
                        (actual - alpha).abs() <= alpha * 3e-6,
                        "small alpha probe {i}"
                    );
                }
                assert!(
                    (f64::from(row.transmittance_and_segment[2]) - (-depth).exp()).abs() <= 3e-7
                );
                assert!(
                    (f64::from(row.transmittance_and_segment[3]) - sigma).abs()
                        <= 2e-6 * sigma.abs() + 3e-7
                );
            }
            let at = ((f64::from(query.material[0]) + 4.0) / 8.0).clamp(0.0, 1.0) * 7.0;
            let lower = at.floor() as usize;
            let frac = at.fract();
            for channel in 0..4 {
                let a = f64::from(encoded[lower][channel].to_f32());
                let b = f64::from(encoded[(lower + 1).min(7)][channel].to_f32());
                lut_error.record(
                    f64::from(row.optical_lut[channel]),
                    a + frac * (b - a),
                    2e-6,
                );
            }
        }
        eprintln!(
            "C05 optics filter={filter} probes={} RGB RMSE {:.9e}",
            queries.len(),
            (sum_squares / rgb.count as f64).sqrt()
        );
        for (name, stats) in [
            ("RGB", rgb),
            ("opacity", opacity),
            ("transmittance", transmittance),
            ("LUT", lut_error),
            ("display", display),
        ] {
            eprintln!(
                "C05 {name} max={:.9e} mean={:.9e}",
                stats.max,
                stats.sum / stats.count as f64
            );
        }
        drop(data);
        readback.unmap();
    }
}
