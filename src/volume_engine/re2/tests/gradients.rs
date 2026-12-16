use glam::{DMat3, DVec3, Mat3};

use super::*;

const VALIDITY: f64 = 0.85;
const MIN_DISTANCE: f64 = 0.5;
const RELATIVE_NOISE: f64 = 4.0 * f32::EPSILON as f64;

#[derive(Debug)]
struct Reference {
    gradient: DVec3,
    normal: Option<DVec3>,
}

fn sampled(raw: &[[f64; 2]], size: [usize; 3], point: DVec3, scale: f64) -> Option<f64> {
    let [weighted, coverage] = cpu_sample(raw, size, point.as_vec3().to_array(), false);
    (coverage >= VALIDITY).then(|| weighted * scale / coverage)
}

fn reference(
    fixture: &Fixture,
    raw: &[[f64; 2]],
    grid: &Grid,
    position: Vec3,
    one_sided: bool,
) -> Reference {
    let unavailable = Reference {
        gradient: DVec3::ZERO,
        normal: None,
    };
    let p = position.as_dvec3();
    if !position.cmpge(grid.source_bounds[0]).all()
        || !position.cmple(grid.source_bounds[1]).all()
        || (fixture.support && p.x >= (fixture.size[0] - 1) as f64 * 0.5)
    {
        return unavailable;
    }
    let last = DVec3::from_array(fixture.size.map(|n| (n - 1) as f64));
    let center = p.clamp(DVec3::ZERO, last);
    let sample = |point| sampled(raw, fixture.size, point, f64::from(fixture.scale));
    let Some(value) = sample(center) else {
        return unavailable;
    };
    let derivative = |axis: usize| {
        if last[axis] == 0.0 {
            return Some(0.0);
        }
        let mut taps = Vec::new();
        for direction in [-1.0, 1.0] {
            let at = (center[axis] + direction).clamp(0.0, last[axis]);
            if (at - center[axis]).abs() < MIN_DISTANCE {
                continue;
            }
            let mut point = center;
            point[axis] = at;
            if let Some(value) = sample(point) {
                taps.push((at, value));
            }
        }
        if taps.is_empty() {
            return None;
        }
        if one_sided && taps.len() == 2 {
            let closer = usize::from(center[axis] - taps[0].0 <= taps[1].0 - center[axis]);
            // Retain the farther tap, preferring the positive one on a tie.
            taps = vec![taps[closer]];
        }
        if taps.len() == 1 {
            taps.push((center[axis], value));
            taps.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let [(a, low), (b, high)] = [taps[0], taps[1]];
        let delta = high - low;
        Some(
            if delta.abs() <= low.abs().max(high.abs()) * RELATIVE_NOISE {
                0.0
            } else {
                delta / (b - a)
            },
        )
    };
    let components = [derivative(0), derivative(1), derivative(2)];
    let index_gradient = DVec3::from_array(components.map(|v| v.unwrap_or(0.0)));
    let basis = grid.index_to_mm.as_dmat3();
    // Reciprocal lattice vectors, computed independently from the ABI matrix.
    let reciprocal = DMat3::from_cols(
        basis.y_axis.cross(basis.z_axis),
        basis.z_axis.cross(basis.x_axis),
        basis.x_axis.cross(basis.y_axis),
    ) / basis.determinant();
    let gradient = reciprocal * index_gradient;
    Reference {
        gradient,
        normal: if components.iter().all(Option::is_some) {
            gradient.try_normalize()
        } else {
            None
        },
    }
}

fn full_precision(fixture: &Fixture) -> Vec<[f64; 2]> {
    fixture
        .values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            if fixture.validity.as_ref().is_none_or(|valid| valid[i]) {
                [f64::from(v) / f64::from(fixture.scale), 1.0]
            } else {
                [0.0, 0.0]
            }
        })
        .collect()
}

fn patient_linear(size: [usize; 3], basis: Mat3, expected: Vec3) -> Fixture {
    Fixture::new("patient linear", size, |x, y, z| {
        expected.dot(Vec3::new(8.0, -4.0, 4.0) + basis * Vec3::new(x, y, z)) - 40.0
    })
}

fn bases() -> [Mat3; 6] {
    let anisotropic = Mat3::from_diagonal(Vec3::new(0.5, 1.0, 2.0));
    let rotation = Mat3::from_cols(Vec3::Y, -Vec3::X, Vec3::Z);
    let shear = Mat3::from_cols(Vec3::X, Vec3::Y, Vec3::new(0.5, -0.25, 1.0));
    [
        Mat3::IDENTITY,
        anisotropic,
        rotation,
        shear,
        rotation * shear * anisotropic,
        rotation * shear * anisotropic * Mat3::from_diagonal(Vec3::new(1.0, 1.0, -1.0)),
    ]
}

#[test]
fn patient_linear_reference_covers_geometry_and_boundary_stencils() {
    let size = [7, 5, 8];
    let expected = Vec3::new(-2.0, 3.0, 4.0);
    for basis in bases() {
        let grid = Grid::new(Vec3::new(8.0, -4.0, 4.0), basis, size, size).unwrap();
        let fixture = patient_linear(size, basis, expected);
        let raw = full_precision(&fixture);
        for position in [
            Vec3::splat(-0.5),
            Vec3::ZERO,
            Vec3::new(1.25, 2.375, 4.625),
            Vec3::new(6.125, 3.5, 6.3125),
            Vec3::new(6.5, 4.5, 7.5),
        ] {
            for one_sided in [false, true] {
                let output = reference(&fixture, &raw, &grid, position, one_sided);
                assert!((output.gradient - expected.as_dvec3()).length() < 1e-10);
                assert!(output.normal.unwrap().dot(expected.as_dvec3().normalize()) > 1.0 - 1e-12);
            }
        }
    }
}

#[test]
fn scalar_reference_direction_magnitude_and_missing_data() {
    let size = [9, 9, 9];
    let grid = Grid::new(Vec3::ZERO, Mat3::IDENTITY, size, size).unwrap();
    let sphere = Fixture::new("sphere", size, |x, y, z| {
        40.0 - Vec3::new(x - 4.0, y - 4.0, z - 4.0).length_squared()
    });
    let cylinder = Fixture::new("cylinder", size, |x, y, _| {
        80.0 - (x - 4.0).powi(2) - (y - 4.0).powi(2)
    });
    for (fixture, gradient) in [
        (sphere, DVec3::new(-4.0, 2.0, 4.0)),
        (cylinder, DVec3::new(-4.0, 2.0, 0.0)),
    ] {
        let raw = full_precision(&fixture);
        let output = reference(&fixture, &raw, &grid, Vec3::new(6.0, 3.0, 2.0), false);
        assert_eq!(output.gradient, gradient);
        assert_eq!(output.normal, Some(gradient.normalize()));
        assert!(
            reference(&fixture, &raw, &grid, Vec3::splat(4.0), false)
                .normal
                .is_none()
        );
    }
    let flat = Fixture::new("padding constant", size, |_, _, _| -1023.0);
    let mut pad = Fixture {
        validity: Some((0..729).map(|i| i / 81 != 4).collect()),
        ..flat
    };
    for point in [
        Vec3::new(4.0, 4.0, 3.125),
        Vec3::new(4.0, 4.0, 3.25),
        Vec3::splat(4.0),
    ] {
        let output = reference(&pad, &full_precision(&pad), &grid, point, false);
        assert_eq!(output.gradient, DVec3::ZERO);
        assert!(output.normal.is_none());
    }
    pad.validity = Some((0..729).map(|i| i == 364).collect());
    let isolated = reference(&pad, &full_precision(&pad), &grid, Vec3::splat(4.0), false);
    assert_eq!(isolated.gradient, DVec3::ZERO);
    assert!(isolated.normal.is_none());
}

fn phantoms() -> Vec<(Mat3, Fixture)> {
    let size = [7, 5, 8];
    let expected = Vec3::new(-2.0, 3.0, 4.0);
    let mut cases: Vec<_> = bases()
        .into_iter()
        .map(|basis| (basis, patient_linear(size, basis, expected)))
        .collect();
    let identity = Mat3::IDENTITY;
    cases.push((
        Mat3::from_rotation_z(0.37) * bases()[4],
        Fixture::new("oblique ramp", size, |x, y, z| 5.0 * x - 2.0 * y + z),
    ));
    for axis in 0..3 {
        cases.push((
            identity,
            Fixture::new("axial ramp", size, |x, y, z| 9.0 * [x, y, z][axis] - 25.0),
        ));
    }
    let small = Fixture {
        scale: 1e-8,
        ..Fixture::new("small scalar units", size, |x, y, z| {
            (x - 3.0 * y + 2.0 * z) * 1e-8
        })
    };
    cases.extend([
        (identity, Fixture::new("constant", size, |_, _, _| -375.0)),
        (
            identity,
            Fixture::new("quadratic", size, |x, y, z| x * x + 2.0 * y * y - z * z),
        ),
        (
            identity,
            Fixture::new("sphere", size, |x, y, z| {
                40.0 - Vec3::new(x - 3.0, y - 2.0, z - 4.0).length_squared()
            }),
        ),
        (
            identity,
            Fixture::new("cylinder", size, |x, y, _| {
                40.0 - (x - 3.0).powi(2) - (y - 2.0).powi(2)
            }),
        ),
        (
            identity,
            Fixture::new("thin structure", size, |x, _, _| {
                if x == 3.0 { 900.0 } else { -350.0 }
            }),
        ),
        (
            identity,
            Fixture::new(
                "sharp edge",
                size,
                |x, _, _| if x >= 3.0 { 800.0 } else { -240.0 },
            ),
        ),
        (
            identity,
            Fixture::new("noisy volume", size, |x, y, z| {
                let hash = (x as u32 + 13 * y as u32 + 61 * z as u32)
                    .wrapping_mul(0x9e3779b9)
                    .rotate_left(7);
                60.0 + f32::from((hash & 0x7f) as u16) - z * 7.0
            }),
        ),
        (
            identity,
            Fixture::new("singleton and axis 2", [1, 2, 6], |_, y, z| {
                4.0 * y - 6.0 * z
            }),
        ),
        (
            identity,
            Fixture::new("all singleton", [1; 3], |_, _, _| -2.0),
        ),
        (identity, small),
        (
            identity,
            Fixture {
                scale: 1e24,
                ..Fixture::new("large scalar finite normalization", size, |x, y, z| {
                    (x + 2.0 * y + z) * 1e24
                })
            },
        ),
        (
            identity,
            Fixture {
                validity: Some((0..7 * 5 * 8).map(|i| i / 35 != 3).collect()),
                ..Fixture::new("padding constant", size, |_, _, _| -1023.0)
            },
        ),
        (
            identity,
            Fixture {
                validity: Some((0..7 * 5 * 8).map(|i| i / 35 != 3).collect()),
                ..Fixture::new("missing slice with real gradient", size, |x, y, z| {
                    4.0 * x - 3.0 * y + 2.0 * z
                })
            },
        ),
        (
            identity,
            Fixture {
                validity: Some((0..7 * 5 * 8).map(|i| i == 3 + 2 * 7 + 4 * 35).collect()),
                ..Fixture::new("isolated valid voxel", size, |_, _, _| 850.0)
            },
        ),
        (
            identity,
            Fixture {
                support: true,
                ..Fixture::new("support edge constant", size, |_, _, _| 700.0)
            },
        ),
        (
            identity,
            Fixture {
                support: true,
                ..Fixture::new("support edge real gradient", size, |x, y, z| {
                    9.0 * x + 2.0 * y - z
                })
            },
        ),
        (
            identity,
            Fixture::new("F16 storage error", size, |x, y, z| {
                2053.0 + 5.0 * x + 2.0 * y - z
            }),
        ),
    ]);
    cases
}

fn points(size: [usize; 3]) -> Vec<Probe> {
    let last = Vec3::from_array(size.map(|n| (n - 1) as f32));
    let special = [
        Vec3::splat(-0.75),
        Vec3::splat(-0.5),
        Vec3::ZERO,
        last,
        last + 0.5,
        last + 0.75,
        Vec3::new(1.0, 1.0, 0.5),
        Vec3::new(3.0, 2.0, 4.0),
        Vec3::new(2.875, 2.0, 4.0),
        Vec3::new(1.0, 1.0, 3.125),
        Vec3::new(1.0, 1.0, 2.125),
        Vec3::new(1.0, 1.0, 2.1875),
        Vec3::new(1.0, 1.0, 4.875),
        Vec3::new(3.0, 1.0, 2.0),
        last * 0.5,
    ];
    let fractions = (0..64).map(|i| {
        let v = |a| (((37 + a * i) % 97) as f32 / 96.0 * 16.0).round() / 16.0;
        last * Vec3::new(v(31), v(47), v(73))
    });
    special
        .into_iter()
        .chain(fractions)
        .map(|index| Probe {
            index: index.extend(0.0).to_array(),
            origin: [0.0; 4],
            direction: [0.0, 0.0, 1.0, 0.0],
        })
        .collect()
}

#[derive(Default)]
struct Errors {
    gradient: ErrorStats,
    magnitude: ErrorStats,
    angle: ErrorStats,
    unit: ErrorStats,
    normalization: ErrorStats,
    storage_gradient: ErrorStats,
    interpolation: ErrorStats,
    transform: ErrorStats,
}

impl Errors {
    fn report(&self, sampling: Sampling, one_sided: bool, group: &str) {
        for (name, stats) in [
            ("gradient", &self.gradient),
            ("magnitude", &self.magnitude),
            ("angle_deg", &self.angle),
            ("unit_length", &self.unit),
            ("normalization_deg", &self.normalization),
            ("storage_gradient", &self.storage_gradient),
            ("interpolation", &self.interpolation),
            ("affine_transform", &self.transform),
        ] {
            eprintln!(
                "C04 {group} {sampling:?} one_sided={one_sided} {name} n={} max={:.9e} mean={:.9e}",
                stats.count,
                stats.max,
                stats.sum / stats.count as f64,
            );
        }
    }
}

fn angle_between(a: DVec3, b: DVec3) -> f64 {
    a.cross(b).length().atan2(a.dot(b)).to_degrees()
}

#[test]
#[ignore = "requires a wgpu adapter (software Vulkan is sufficient)"]
fn production_wgsl_gradients_and_normals_read_back() {
    let instance = Instance::new(&InstanceDescriptor::from_env_or_default());
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        .expect("headless wgpu adapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&DeviceDescriptor::default())).unwrap();
    eprintln!(
        "C04 gradient adapter {:?} requested features {:?}",
        adapter.get_info(),
        device.features()
    );
    for sampling in [Sampling::Manual, Sampling::Hardware] {
        let mut errors = [Errors::default(), Errors::default()];
        let mut stress = [Errors::default(), Errors::default()];
        for (basis, fixture) in phantoms() {
            let grid = Grid::new(Vec3::ZERO, basis, fixture.size, fixture.size).unwrap();
            let probes = points(fixture.size);
            let mut storage = ErrorStats::default();
            let (raw, encoded) = fixture.half_samples(&mut storage);
            let full = full_precision(&fixture);
            let observed = probe_readback(
                &device, &queue, &fixture, &grid, sampling, &encoded, &probes,
            );
            let scalar_range = fixture
                .values
                .iter()
                .copied()
                .map(f32::abs)
                .fold(0.0, f32::max);
            // Positions are dyadic. This reserves interpolation and FP32 error in scalar
            // units, then propagates it by the reciprocal basis and minimum stencil span.
            let tolerance = 8e-6 * f64::from(scalar_range);
            let patient_tol = tolerance
                * 4.0
                * basis
                    .as_dmat3()
                    .inverse()
                    .transpose()
                    .abs()
                    .to_cols_array()
                    .into_iter()
                    .sum::<f64>();
            let normalized_tol = 3e-7;
            let scale = f64::from(fixture.scale);
            let statistics = if fixture.scale == 1.0 {
                &mut errors
            } else {
                &mut stress
            };
            for (p, row) in probes.iter().zip(&observed) {
                let position = Vec3::from_slice(&p.index);
                let transform =
                    basis.as_dmat3().inverse().transpose() * DVec3::new(0.5, -1.25, 2.0);
                let sample = sampled(
                    &raw,
                    fixture.size,
                    position.as_dvec3(),
                    f64::from(fixture.scale),
                );
                let visible = !fixture.support || position.x < (fixture.size[0] - 1) as f32 * 0.5;
                let scalar = sample.filter(|_| visible);
                assert_eq!(
                    row.active[3] == 1.0,
                    scalar.is_some(),
                    "{} center {position}",
                    fixture.name
                );

                for (i, stats) in statistics.iter_mut().enumerate() {
                    let one_sided = i == 1;
                    let cpu = reference(&fixture, &raw, &grid, position, one_sided);
                    let precise = reference(&fixture, &full, &grid, position, one_sided);
                    let result = if one_sided {
                        row.one_sided
                    } else {
                        row.central
                    };
                    let [x, y, z, magnitude] = result.patient_and_magnitude.map(f64::from);
                    let [nx, ny, nz, valid] = result.normal_and_validity.map(f64::from);
                    let actual = DVec3::new(x, y, z);
                    let normal = DVec3::new(nx, ny, nz);
                    assert!(actual.is_finite() && normal.is_finite() && magnitude.is_finite());
                    assert_eq!(
                        valid == 1.0,
                        cpu.normal.is_some(),
                        "{} {sampling:?} at {position}, one_sided={one_sided}: GPU {actual:?}, CPU {cpu:?}",
                        fixture.name
                    );
                    for axis in 0..3 {
                        stats.gradient.record(
                            actual[axis] / scale,
                            cpu.gradient[axis] / scale,
                            patient_tol / scale,
                        );
                        stats.storage_gradient.record(
                            cpu.gradient[axis] / scale,
                            precise.gradient[axis] / scale,
                            f64::INFINITY,
                        );
                        stats.transform.record(
                            f64::from(row.transform[axis]),
                            transform[axis],
                            2e-6,
                        );
                    }
                    stats.magnitude.record(
                        magnitude / scale,
                        cpu.gradient.length() / scale,
                        patient_tol * 2.0 / scale,
                    );
                    if let Some(expected) = cpu.normal {
                        stats.angle.record(
                            angle_between(normal, expected),
                            0.0,
                            (patient_tol * 2.0 / cpu.gradient.length())
                                .min(1.0)
                                .asin()
                                .to_degrees()
                                + 2e-5,
                        );
                        stats.unit.record(normal.length(), 1.0, normalized_tol);
                        stats.normalization.record(
                            angle_between(normal, actual.normalize()),
                            0.0,
                            1e-5,
                        );
                    } else {
                        assert_eq!(normal, DVec3::ZERO);
                    }
                    if let Some(scalar) = scalar {
                        stats.interpolation.record(
                            f64::from(row.active[2]) / scale,
                            scalar / scale,
                            tolerance / scale,
                        );
                    }
                    if fixture.name == "patient linear" && cpu.normal.is_some() {
                        assert!((actual - DVec3::new(-2.0, 3.0, 4.0)).length() < 5e-4);
                    }
                }
            }
        }
        for (i, stats) in errors.iter().enumerate() {
            stats.report(sampling, i == 1, "scalar_units");
            stress[i].report(sampling, i == 1, "stress_normalized_by_scale");
        }
    }
}

#[test]
fn derivative_accuracy_on_quadratic_and_clipped_constant() {
    let size = [7, 5, 8];
    let grid = Grid::new(Vec3::ZERO, Mat3::IDENTITY, size, size).unwrap();
    let quadratic = Fixture::new("quadratic", size, |x, y, z| x * x + 2.0 * y * y - z * z);
    let raw = full_precision(&quadratic);
    let mut central = ErrorStats::default();
    let mut one_sided = ErrorStats::default();
    for x in [1.0, 1.25, 2.5, 4.875] {
        let p = Vec3::new(x, 2.25, 3.5);
        let exact = (p * Vec3::new(2.0, 4.0, -2.0)).as_dvec3();
        let c = reference(&quadratic, &raw, &grid, p, false).gradient;
        let f = reference(&quadratic, &raw, &grid, p, true).gradient;
        for i in 0..3 {
            central.record(c[i], exact[i], 1e-10);
            one_sided.record(f[i], exact[i], 2.0);
        }
    }
    assert!(one_sided.max > central.max);
    eprintln!(
        "C04 quadratic stencil vs analytic: central max={:.6} mean={:.6}; one_sided max={:.6} mean={:.6}",
        central.max,
        central.sum / central.count as f64,
        one_sided.max,
        one_sided.sum / one_sided.count as f64,
    );

    let fixture = Fixture::new("constant", size, |_, _, _| 400.0);
    let raw = full_precision(&fixture);
    let p = Vec3::new(1.0, 2.0, 3.0);
    // p is retained by an x<=1.25 physical crop, its upper neighbor is
    // clipped from the image but remains an observed scalar.
    assert!(p.x <= 1.25 && p.x + 1.0 > 1.25);
    for one_sided in [false, true] {
        let output = reference(&fixture, &raw, &grid, p, one_sided);
        assert_eq!(output.gradient, DVec3::ZERO);
        assert!(output.normal.is_none());
    }
}

#[test]
fn gradient_method_defaults_to_central() {
    assert_eq!(GradientMethod::select(None), GradientMethod::Central);
    assert_eq!(
        GradientMethod::select(Some("central")),
        GradientMethod::Central
    );
    assert_eq!(
        GradientMethod::select(Some("invalid")),
        GradientMethod::Central
    );
    assert_eq!(
        GradientMethod::select(Some("one-sided")),
        GradientMethod::OneSided
    );
    assert_eq!(
        GradientMethod::select(Some("legacy")),
        GradientMethod::LegacyExtinction
    );
}
