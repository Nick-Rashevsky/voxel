use super::*;
// Relative amplitudes share the WBVR unit peak and global optical scale.
// Clamp to measured endpoints, including zero tails for Lungs and Myocardium.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tissue {
    GreyLevel,
    General,
    Skin,
    TransparentSkin,
    BonesSkin,
    Bones2,
    Lungs,
    Heart,
    Myocardium,
}
impl Tissue {
    pub const ALL: [Self; 9] = [
        Self::GreyLevel,
        Self::General,
        Self::Skin,
        Self::TransparentSkin,
        Self::BonesSkin,
        Self::Bones2,
        Self::Lungs,
        Self::Heart,
        Self::Myocardium,
    ];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::GreyLevel => tr("КТ · Градации серого", "CT GreyLevel"),
            Self::General => tr("КТ · Общий", "CT General"),
            Self::Skin => tr("КТ · Кожа", "CT Skin"),
            Self::TransparentSkin => tr("КТ · Прозрачная кожа", "CT Transparent Skin"),
            Self::BonesSkin => tr("КТ · Кости + кожа", "CT Bones + Skin"),
            Self::Bones2 => tr("КТ · Кости 2", "CT Bones2"),
            Self::Lungs => tr("КТ · Лёгкие", "CT Lungs"),
            Self::Heart => tr("КТ · Сердце", "CT Heart"),
            Self::Myocardium => tr("КТ · Миокард", "CT Myocardium"),
        }
    }
    fn nodes(self) -> &'static [Stop] {
        match self {
            Self::GreyLevel => {
                const {
                    &[
                        stop(-99.0, [0, 0, 0], 0.000),
                        stop(501.0, [255, 255, 255], 1.000),
                    ]
                }
            }
            Self::General => {
                const {
                    &[
                        stop(-233.0, [85, 238, 238], 0.000),
                        stop(-217.0, [85, 238, 238], 0.800),
                        stop(-192.0, [85, 238, 238], 0.000),
                        stop(34.0, [128, 0, 0], 0.007),
                        stop(77.0, [128, 0, 0], 0.715),
                        stop(124.0, [255, 176, 0], 0.000),
                        stop(148.0, [255, 128, 0], 0.309),
                        stop(204.0, [255, 255, 170], 0.595),
                        stop(298.0, [255, 255, 255], 1.000),
                        stop(1106.0, [255, 255, 255], 0.817),
                        stop(1443.0, [0, 0, 255], 0.000),
                        stop(1456.0, [0, 0, 255], 1.000),
                        stop(2239.0, [0, 0, 255], 1.000),
                        stop(2248.0, [0, 0, 255], 0.000),
                    ]
                }
            }
            Self::Skin => {
                const {
                    &[
                        stop(-837.0, [0, 0, 0], 0.000),
                        stop(-698.0, [255, 208, 187], 0.203),
                        stop(-91.0, [255, 139, 80], 0.303),
                        stop(1.0, [0, 0, 0], 0.000),
                        stop(36.0, [128, 0, 0], 0.187),
                        stop(76.0, [163, 76, 55], 0.395),
                        stop(120.0, [255, 88, 68], 0.556),
                        stop(177.0, [255, 0, 0], 0.710),
                        stop(221.0, [255, 255, 0], 0.796),
                        stop(320.0, [255, 255, 255], 0.875),
                        stop(2050.0, [255, 255, 255], 0.875),
                    ]
                }
            }
            Self::TransparentSkin => {
                const {
                    &[
                        stop(-771.0, [101, 86, 76], 0.000),
                        stop(-712.0, [255, 208, 187], 0.429),
                        stop(-696.0, [255, 197, 142], 0.114),
                        stop(-542.0, [255, 176, 80], 0.000),
                        stop(14.0, [0, 0, 0], 0.000),
                        stop(47.0, [128, 0, 0], 0.138),
                        stop(95.0, [163, 76, 55], 0.295),
                        stop(149.0, [255, 88, 68], 0.428),
                        stop(208.0, [255, 0, 0], 0.525),
                        stop(271.0, [255, 255, 0], 0.607),
                        stop(333.0, [255, 255, 255], 0.875),
                    ]
                }
            }
            Self::BonesSkin => {
                const {
                    &[
                        stop(-624.0, [41, 211, 220], 0.044),
                        stop(-610.0, [36, 191, 197], 0.800),
                        stop(-515.0, [96, 181, 189], 0.044),
                        stop(-482.0, [87, 157, 165], 0.000),
                        stop(114.0, [255, 0, 0], 0.036),
                        stop(305.0, [255, 255, 0], 0.416),
                        stop(1617.0, [221, 221, 221], 0.623),
                    ]
                }
            }
            Self::Bones2 => {
                const {
                    &[
                        stop(97.0, [255, 0, 32], 0.000),
                        stop(241.0, [160, 0, 0], 0.102),
                        stop(275.0, [255, 255, 0], 0.595),
                        stop(318.0, [255, 255, 255], 0.744),
                        stop(2078.0, [255, 255, 255], 0.791),
                    ]
                }
            }
            Self::Lungs => {
                const {
                    &[
                        stop(-950.0, [255, 255, 255], 0.000),
                        stop(-900.0, [255, 218, 160], 0.600),
                        stop(-800.0, [255, 182, 76], 0.500),
                        stop(-600.0, [128, 0, 0], 0.286),
                        stop(-299.0, [0, 0, 0], 0.000),
                    ]
                }
            }
            Self::Heart => {
                const {
                    &[
                        stop(-2020.0, [0, 0, 0], 0.000),
                        stop(-339.0, [255, 128, 0], 0.000),
                        stop(-270.0, [0, 0, 0], 0.000),
                        stop(-100.0, [80, 0, 0], 0.000),
                        stop(-16.0, [128, 0, 0], 0.000),
                        stop(5.0, [128, 0, 0], 0.193),
                        stop(109.0, [163, 76, 55], 0.306),
                        stop(200.0, [255, 0, 0], 0.372),
                        stop(307.0, [255, 255, 0], 0.515),
                        stop(399.0, [255, 255, 255], 0.760),
                        stop(2067.0, [255, 255, 255], 0.800),
                    ]
                }
            }
            Self::Myocardium => {
                const {
                    &[
                        stop(-342.0, [255, 128, 0], 0.000),
                        stop(-273.0, [0, 0, 0], 0.000),
                        stop(-103.0, [128, 64, 32], 0.000),
                        stop(-19.0, [160, 64, 64], 0.000),
                        stop(2.0, [128, 0, 0], 0.193),
                        stop(46.0, [188, 128, 96], 0.275),
                        stop(108.0, [255, 128, 0], 0.331),
                        stop(181.0, [255, 255, 0], 0.306),
                        stop(216.0, [255, 128, 0], 0.198),
                        stop(233.0, [255, 255, 255], 0.000),
                    ]
                }
            }
        }
    }
    fn bounds(self) -> [f32; 2] {
        let p = self.nodes();
        [p[0].signal, p[p.len() - 1].signal]
    }
    pub(super) fn domain(self, w: Window) -> [f32; 2] {
        if window_domain(w) == [0.; 2] {
            return [0.; 2];
        }
        let d = self
            .bounds()
            .map(|h| w.center + w.width * ((h - 40.) / 400.));
        if (d[1] - d[0]).is_finite() {
            d
        } else {
            [0.; 2]
        }
    }
    pub(super) fn table(self) -> Vec<[f32; 4]> {
        let [lo, hi] = self.bounds();
        let mut lut = interpolate(self.nodes(), lo, hi);
        // Pin extrema to nearest texel so sampling cannot erase narrow peaks or valleys.
        for n in self.nodes() {
            let i = (((n.signal - lo) / (hi - lo)) * (TABLE_SIZE - 1) as f32).round() as usize;
            lut[i] = [n.rgb[0], n.rgb[1], n.rgb[2], n.density];
        }
        lut
    }
}
#[cfg(test)]
#[test]
fn tissue_windows_and_peaks() {
    for t in Tissue::ALL {
        let p = Preset::Experimental(t);
        for (ww, wl) in [(50., 40.), (400., 40.), (400., 200.), (2000., 500.)] {
            let transfer = Transfer {
                window: Window::linear(wl, ww),
                preset: p,
                opacity: 1.,
                shift: 0.,
                curve: Curve::default(),
            };
            let lut = Lookup::new(transfer);
            assert!(lut.table.iter().flatten().all(|v| v.is_finite()));
            for n in t.nodes() {
                let h = wl + ww * ((n.signal - 40.) / 400.);
                let a = lut.sample(h)[3];
                assert!((a - n.density).abs() < 0.11, "{t:?} {h} {a}");
                assert!(lut.table.iter().any(|v| v[3] == n.density));
            }
            if matches!(t, Tissue::Lungs | Tissue::Myocardium) {
                for h in [-50000., 50000.] {
                    assert_eq!(lut.sample(h)[3], 0.);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn natural_bone_preserves_every_extinction_sample() {
    for (i, rgba) in Preset::CtBone.table().iter().enumerate() {
        let x = i as f32 / (TABLE_SIZE - 1) as f32;
        let u = ((x - 115.0 / 600.0) / (220.0 / 600.0)).clamp(0.0, 1.0);
        assert_eq!(rgba[3], u * u * (3.0 - 2.0 * u));
    }
}

#[test]
fn rc_reference_boundaries() {
    for (t, low, high) in [(Tissue::BonesSkin, 0.044, 0.623), (Tissue::General, 0., 0.)] {
        let lut = Lookup::new(Transfer {
            window: Window::linear(40., 400.), preset: Preset::Experimental(t),
            opacity: 1., shift: 0., curve: Curve::default(),
        });
        assert_eq!(lut.sample(-1024.)[3], low);
        assert_eq!(lut.sample(3000.)[3], high);
        if t == Tissue::General {
            assert_eq!(lut.sample(1700.), [0., 0., 1., 1.]);
        }
    }
}
