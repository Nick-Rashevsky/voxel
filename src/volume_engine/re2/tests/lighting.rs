use glam::DVec3;

use super::*;

fn unit(v: [f32; 3]) -> Option<DVec3> {
    let v = DVec3::from_array(v.map(f64::from));
    if v.is_finite() && v.abs().max_element() >= 1e-20 {
        Some(v / v.length())
    } else {
        None
    }
}

fn reference(
    normal: [f32; 3],
    light: [f32; 3],
    eye: [f32; 3],
    coefficients: [f32; 4],
    valid: bool,
    enabled: bool,
) -> [f64; 3] {
    if !enabled {
        return [1.0, 0.0, 0.0];
    }
    let strength = |x: f32| {
        if x.is_finite() {
            f64::from(x.clamp(0.0, 1.0))
        } else {
            0.0
        }
    };
    let [ka, kd, ks, p] = coefficients;
    let ambient = strength(ka);
    let Some((n, l)) = valid.then(|| unit(normal).zip(unit(light))).flatten() else {
        return [ambient, 0.0, 0.0];
    };
    let nl = n.dot(l);
    if nl <= 0.0 {
        return [ambient, 0.0, 0.0];
    }
    let diffuse = strength(kd) * nl.min(1.0);
    let specular = if let Some(v) = unit(eye).filter(|v| n.dot(*v) > 0.0)
        && (1.0..=128.0).contains(&p)
        && (l + v).abs().max_element() >= 1e-20
    {
        strength(ks)
            * n.dot((l + v).normalize())
                .clamp(0.0, 1.0)
                .powf(f64::from(p))
    } else {
        0.0
    };
    [ambient, diffuse, specular]
}

#[test]
fn local_reference_is_one_sided_and_handles_missing_vectors() {
    let front = [0.0, 0.0, 1.0];
    let back = [0.0, 0.0, -1.0];
    let coeff = [0.25, 0.5, 0.125, 16.0];
    assert_eq!(
        reference(front, front, front, coeff, true, true),
        [0.25, 0.5, 0.125]
    );
    assert_eq!(
        reference(front, front, back, coeff, true, true),
        [0.25, 0.5, 0.0]
    );
    assert_eq!(
        reference(front, back, back, coeff, true, true),
        [0.25, 0.0, 0.0]
    );
    assert_eq!(
        reference(front, front, front, coeff, false, true),
        [0.25, 0.0, 0.0]
    );
    assert_eq!(
        reference(front, [f32::NAN; 3], front, coeff, true, true),
        [0.25, 0.0, 0.0]
    );
    assert_eq!(
        reference(front, front, front, coeff, true, false),
        [1.0, 0.0, 0.0]
    );
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LightProbe {
    normal: [f32; 4],
    light: [f32; 4],
    eye: [f32; 4],
    coefficients: [f32; 4],
}

impl LightProbe {
    fn new(n: [f32; 3], l: [f32; 3], v: [f32; 3]) -> Self {
        Self {
            normal: [n[0], n[1], n[2], 1.0],
            light: [l[0], l[1], l[2], 1.0],
            eye: [v[0], v[1], v[2], 0.0],
            coefficients: [0.42, 0.58, 0.14, 20.0],
        }
    }
}

const WGSL: &str = r#"
struct LightProbe { normal: vec4f, light: vec4f, eye: vec4f, coefficients: vec4f }
struct LightingReadback { terms: vec4f, color: vec4f }
@group(0) @binding(8) var<storage, read> light_probes: array<LightProbe>;
@group(0) @binding(9) var<storage, read_write> light_outputs: array<LightingReadback>;
@compute @workgroup_size(32)
fn light_readback(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= arrayLength(&light_probes) { return; }
    let p = light_probes[id.x];
    let light = local_light(p.light.xyz, p.eye.xyz, p.coefficients, p.light.w != 0.0);
    let terms = local_terms(p.normal.xyz, p.normal.w != 0.0, light);
    let color = clamp(vec3f(0.13, 0.42, 0.91)*(terms.x+terms.y)+terms.z, vec3f(0.0), vec3f(1.0));
    light_outputs[id.x] = LightingReadback(vec4f(terms, select(0.0, 1.0, needs_normal(light))), vec4f(color, 1.0));
}
"#;

#[test]
#[ignore = "requires a wgpu adapter (software Vulkan is sufficient)"]
fn production_wgsl_local_lighting_readback() {
    let z = [0.0, 0.0, 1.0];
    let x = [1.0, 0.0, 0.0];
    let negative_z = [0.0, 0.0, -1.0];
    let front = LightProbe::new(z, z, z);
    let mut probes = vec![
        front,
        LightProbe::new(x, z, x),
        LightProbe::new(negative_z, z, z),
        LightProbe::new(z, z, negative_z),
        LightProbe::new([0.0; 3], z, z),
        LightProbe::new([f32::NAN; 3], z, z),
        LightProbe::new(z, [f32::INFINITY; 3], z),
        LightProbe::new(z, z, [f32::NAN; 3]),
        LightProbe {
            normal: [0.0, 0.0, 1.0, 0.0],
            ..front
        },
        LightProbe {
            light: [0.0, 0.0, 1.0, 0.0],
            ..front
        },
        LightProbe {
            coefficients: [f32::NAN, f32::INFINITY, 0.1, f32::NAN],
            ..front
        },
        LightProbe {
            coefficients: [0.4, 0.0, 0.0, 20.0],
            ..front
        },
        LightProbe {
            coefficients: [0.0, 0.6, 0.0, 20.0],
            ..front
        },
        LightProbe {
            coefficients: [0.0, 0.0, 0.6, 20.0],
            ..front
        },
        LightProbe {
            coefficients: [0.4, 0.0, 0.6, 0.0],
            ..front
        },
    ];
    for shininess in [1.0, 4.0, 20.0, 64.0, 128.0] {
        for i in 0..=96 {
            let angle = i as f32 * std::f32::consts::TAU / 96.0;
            let n = [angle.cos(), 0.13, angle.sin()];
            let l = [angle.sin(), 0.4, angle.cos()];
            let v = [0.2, angle.cos(), 0.9];
            probes.push(LightProbe {
                coefficients: [0.25, 0.7, 0.5, shininess],
                ..LightProbe::new(n, l, v)
            });
        }
    }
    let instance = Instance::new(&InstanceDescriptor::from_env_or_default());
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        .expect("headless wgpu adapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&DeviceDescriptor::default())).unwrap();
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("C06 production local lighting probes"),
        source: ShaderSource::Wgsl(format!("{}\n{WGSL}", Sampling::Manual.source(true)).into()),
    });
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &shader,
        entry_point: Some("light_readback"),
        compilation_options: Default::default(),
        cache: None,
    });
    let input = buffer(
        &device,
        "Light probes",
        bytemuck::cast_slice(&probes),
        BufferUsages::STORAGE,
    );
    let bytes = (probes.len() * size_of::<[f32; 8]>()) as u64;
    let allocate = |usage| {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: bytes,
            usage,
            mapped_at_creation: false,
        })
    };
    let results = allocate(BufferUsages::STORAGE | BufferUsages::COPY_SRC);
    let readback = allocate(BufferUsages::MAP_READ | BufferUsages::COPY_DST);
    let data = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            binding(8, input.as_entire_binding()),
            binding(9, results.as_entire_binding()),
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &data, &[]);
        pass.dispatch_workgroups((probes.len() as u32).div_ceil(32), 1, 1);
    }
    encoder.copy_buffer_to_buffer(&results, 0, &readback, 0, bytes);
    queue.submit([encoder.finish()]);
    let (send, receive) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(MapMode::Read, move |r| send.send(r).unwrap());
    device.poll(PollType::wait_indefinitely()).unwrap();
    receive.recv().unwrap().unwrap();
    let mapped = readback.slice(..).get_mapped_range();
    let mut terms = ErrorStats::default();
    let mut color = ErrorStats::default();
    let mut term_squared = 0.0;
    let mut color_squared = 0.0;
    let first3 = |a: [f32; 4]| [a[0], a[1], a[2]];
    for (i, (probe, got)) in probes
        .iter()
        .zip(bytemuck::cast_slice::<u8, [f32; 8]>(&mapped))
        .enumerate()
    {
        let expected = reference(
            first3(probe.normal),
            first3(probe.light),
            first3(probe.eye),
            probe.coefficients,
            probe.normal[3] != 0.0,
            probe.light[3] != 0.0,
        );
        for channel in 0..3 {
            terms.record(f64::from(got[channel]), expected[channel], 3e-5);
            if expected[channel] == 0.0 {
                assert_eq!(got[channel], 0.0, "inactive term, probe {i}");
            }
            term_squared += (f64::from(got[channel]) - expected[channel]).powi(2);
            let rgb = ([0.13_f64, 0.42, 0.91][channel] * (expected[0] + expected[1]) + expected[2])
                .clamp(0.0, 1.0);
            color.record(f64::from(got[4 + channel]), rgb, 4e-5);
            color_squared += (f64::from(got[4 + channel]) - rgb).powi(2);
        }
        if [6, 9, 10, 11, 14].contains(&i) {
            assert_eq!(got[3], 0.0);
        }
    }
    for (name, stats, squared) in [
        ("terms", terms, term_squared),
        ("RGB", color, color_squared),
    ] {
        let n = stats.count as f64;
        eprintln!(
            "C06 {name} probes={} max={:.9e} mean={:.9e} rmse={:.9e}",
            probes.len(),
            stats.max,
            stats.sum / n,
            (squared / n).sqrt()
        );
    }
}
