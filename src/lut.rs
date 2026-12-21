use crate::{i18n::tr, volume::Window};
use glam::Vec3;
use serde::{Deserialize, Serialize};

#[path="tissue.rs"]
mod tissue;
pub use tissue::Tissue;

pub const TABLE_SIZE: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    Tissue,
    Bone,
    Vessels,
    Lung,
    Skin,
    Gray,
    Fat,
    Muscle,
    Dense,
    CtBone,
    HighestDensity,
    Experimental(Tissue),
}

#[derive(Clone, Copy)]
struct Stop {
    signal: f32,
    rgb: [f32; 3],
    density: f32,
}

const fn stop(signal: f32, rgb: [u8; 3], density: f32) -> Stop {
    Stop {
        signal,
        rgb: [
            rgb[0] as f32 / 255.0,
            rgb[1] as f32 / 255.0,
            rgb[2] as f32 / 255.0,
        ],
        density,
    }
}

impl Preset {
    pub const ALL: [Self; 9] = [
        Self::Bone,
        Self::Tissue,
        Self::Vessels,
        Self::Lung,
        Self::Skin,
        Self::Gray,
        Self::Fat,
        Self::Muscle,
        Self::Dense,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Experimental(t) => t.label(),
            Self::Tissue => tr("Мягкие ткани", "Soft tissue"),
            Self::Bone => tr("Кости", "Bone"),
            Self::Vessels => tr("Сосуды с контрастом", "Contrast vessels"),
            Self::Lung => tr("Лёгкие", "Lungs"),
            Self::Skin => tr("Кожа и подкожная клетчатка", "Skin and subcutaneous tissue"),
            Self::Gray => tr("Оттенки серого", "Grayscale"),
            Self::Fat => tr("Жировая ткань", "Fat"),
            Self::Muscle => tr("Мышцы", "Muscle"),
            Self::Dense => tr("Высокий контраст", "High contrast"),
            Self::CtBone => tr("КТ · Кости", "CT Bone"),
            Self::HighestDensity => tr("Максимальная плотность", "Highest Density"),
        }
    }

    fn stops(self) -> &'static [Stop] {
        match self {
            Self::Tissue => {
                const {
                    &[
                        stop(-118.0, [147, 81, 61], 0.0),
                        stop(-68.0, [177, 103, 77], 0.001),
                        stop(-20.0, [199, 114, 88], 0.009),
                        stop(24.0, [205, 125, 103], 0.031),
                        stop(55.0, [214, 132, 124], 0.076),
                        stop(107.0, [235, 166, 140], 0.090),
                        stop(168.0, [238, 163, 137], 0.052),
                        stop(253.0, [244, 198, 154], 0.006),
                        stop(355.0, [245, 212, 173], 0.0),
                    ]
                }
            }
            Self::Bone => {
                const {
                    &[
                        stop(145.0, [157, 115, 83], 0.0),
                        stop(224.0, [179, 135, 90], 0.006),
                        stop(355.0, [211, 175, 129], 0.060),
                        stop(540.0, [238, 217, 178], 0.165),
                        stop(850.0, [247, 232, 199], 0.31),
                        stop(1460.0, [253, 245, 223], 0.50),
                    ]
                }
            }
            Self::Vessels => {
                const {
                    &[
                        stop(121.0, [157, 35, 36], 0.0),
                        stop(150.0, [184, 44, 45], 0.025),
                        stop(191.0, [216, 66, 63], 0.103),
                        stop(283.0, [247, 111, 88], 0.22),
                        stop(420.0, [255, 161, 125], 0.30),
                        stop(555.0, [248, 180, 144], 0.08),
                        stop(700.0, [246, 199, 169], 0.0),
                    ]
                }
            }
            Self::Lung => {
                const {
                    &[
                        stop(-972.0, [34, 67, 91], 0.0),
                        stop(-942.0, [63, 103, 134], 0.006),
                        stop(-875.0, [101, 159, 190], 0.058),
                        stop(-730.0, [148, 198, 210], 0.092),
                        stop(-552.0, [191, 220, 213], 0.058),
                        stop(-357.0, [213, 225, 202], 0.016),
                        stop(-205.0, [225, 227, 209], 0.0),
                    ]
                }
            }
            Self::Skin => {
                const {
                    &[
                        stop(-162.0, [156, 106, 78], 0.0),
                        stop(-115.0, [211, 147, 104], 0.019),
                        stop(-66.0, [225, 169, 131], 0.051),
                        stop(-5.0, [236, 181, 146], 0.09),
                        stop(61.0, [238, 174, 148], 0.10),
                        stop(153.0, [245, 190, 160], 0.045),
                        stop(313.0, [249, 206, 181], 0.0),
                    ]
                }
            }
            Self::Gray => {
                const {
                    &[
                        stop(0.0, [18, 21, 23], 0.0),
                        stop(0.25, [68, 76, 84], 0.004),
                        stop(0.48, [119, 133, 145], 0.035),
                        stop(0.72, [190, 202, 212], 0.13),
                        stop(1.0, [246, 246, 244], 0.40),
                    ]
                }
            }
            Self::Fat => {
                const {
                    &[
                        stop(-200.0, [139, 97, 48], 0.0),
                        stop(-157.0, [185, 131, 62], 0.013),
                        stop(-107.0, [232, 178, 95], 0.071),
                        stop(-71.0, [248, 207, 137], 0.118),
                        stop(-30.0, [248, 221, 160], 0.029),
                        stop(2.0, [252, 233, 179], 0.0),
                    ]
                }
            }
            Self::Muscle => {
                const {
                    &[
                        stop(-12.0, [119, 53, 56], 0.0),
                        stop(17.0, [153, 59, 68], 0.015),
                        stop(44.0, [193, 81, 87], 0.086),
                        stop(67.0, [222, 116, 109], 0.11),
                        stop(108.0, [244, 164, 143], 0.045),
                        stop(174.0, [250, 203, 174], 0.0),
                    ]
                }
            }
            Self::Dense => {
                const {
                    &[
                        stop(530.0, [179, 144, 98], 0.0),
                        stop(690.0, [222, 185, 124], 0.018),
                        stop(870.0, [247, 216, 155], 0.08),
                        stop(1190.0, [252, 235, 200], 0.20),
                        stop(1800.0, [255, 250, 236], 0.44),
                    ]
                }
            }
            Self::CtBone | Self::HighestDensity | Self::Experimental(_) => unreachable!("Windowed material has no HU stops"),
        }
    }

    pub fn table(self) -> Vec<[f32; 4]> {
        if let Some(windowed) = self.windowed() {
            return windowed.table();
        }
        let [low, high] = self.base_domain();
        let stops = self.stops();
        interpolate(stops, low, high)
    }
}
fn interpolate(stops: &[Stop], low:f32, high:f32)->Vec<[f32;4]> {
        let mut next = 0;
        (0..TABLE_SIZE)
            .map(|i| {
                let signal = low + (high - low) * i as f32 / (TABLE_SIZE - 1) as f32;
                while next + 1 < stops.len() && signal > stops[next].signal {
                    next += 1;
                }
                let a = stops[next.saturating_sub(1)];
                let b = stops[next];
                let t = if a.signal < b.signal {
                    ((signal - a.signal) / (b.signal - a.signal)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let rgb = Vec3::from_array(a.rgb).lerp(Vec3::from_array(b.rgb), t);
                [rgb.x, rgb.y, rgb.z, a.density + (b.density - a.density) * t]
            })
            .collect()
}
impl Preset {

    pub fn base_domain(self) -> [f32; 2] {
        if self == Self::Gray || self.windowed().is_some() {
            [0.0, 1.0]
        } else {
            [-1100.0, 2200.0]
        }
    }

    pub(crate) fn windowed(self) -> Option<Windowed> {
        match self {
            Self::Experimental(t) => Some(Windowed::Experimental(t)),
            Self::CtBone => Some(Windowed::CtBone),
            Self::HighestDensity => Some(Windowed::HighestDensity),
            _ => None,
        }
    }

    pub(crate) fn default_window(self) -> Option<Window> {
        match self {
            Self::CtBone => Some(Window::linear(350.0, 600.0)),
            Self::Experimental(_) | Self::HighestDensity => Some(Window::linear(40.0, 400.0)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Transfer {
    pub preset: Preset,
    pub opacity: f32,
    pub shift: f32,
    pub window: Window,
    pub curve: Curve,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Curve {
    pub points: [[f32; 4]; 5],
    pub replace: bool,
}

impl Default for Curve {
    fn default() -> Self {
        Self {
            points: [[1.0; 4]; 5],
            replace: false,
        }
    }
}

impl Curve {
    pub fn valid(self) -> bool {
        let max = if self.replace { 1.0 } else { 2.0 };
        self.points
            .iter()
            .flatten()
            .all(|v| (0.0..=max).contains(v))
    }

    pub fn apply(self, fraction: f32, color: [f32; 4]) -> [f32; 4] {
        let index = fraction.clamp(0.0, 1.0) * (self.points.len() - 1) as f32;
        let first = index as usize;
        let a = self.points[first];
        let b = self.points[(first + 1).min(self.points.len() - 1)];
        std::array::from_fn(|ch| {
            let gain = a[ch] + (b[ch] - a[ch]) * index.fract();
            let base = if self.replace { 1.0 } else { color[ch] };
            (base * gain).clamp(0.0, 1.0)
        })
    }
}

impl Transfer {
    pub fn table(self) -> Vec<[f32; 4]> {
        self.material().table()
    }

    pub(crate) fn material(self) -> MaterialCurve {
        self.preset.windowed().map_or(
            MaterialCurve::Legacy(self.preset, self.curve),
            MaterialCurve::Windowed,
        )
    }

    pub fn domain(self) -> [f32; 2] {
        if let Preset::Experimental(t) = self.preset {
            t.domain(self.window)
        } else if self.preset.windowed().is_some() {
            window_domain(self.window)
        } else if self.preset == Preset::Gray {
            let width = self.window.width.max(1.0);
            [
                self.window.center - width * 0.5,
                self.window.center + width * 0.5,
            ]
        } else {
            self.preset.base_domain().map(|bound| bound + self.shift)
        }
    }

    pub(crate) fn domain_inverse_width(self, [low, high]: [f32; 2]) -> f32 {
        let width = high - low;
        if !width.is_finite() || width <= 0.0 {
            return 0.0;
        }
        if self.preset == Preset::Gray
            && !(self.window.center.is_finite() && self.window.width.is_finite() && self.window.width > 0.0)
        {
            return 0.0;
        }
        width.max(1.0).recip()
    }
}

/// Shape of the material table. The HU domain is independent of its shape,
/// so a window drag only changes uniforms and conservative occupancy.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum MaterialCurve {
    Legacy(Preset, Curve),
    Windowed(Windowed),
}

impl MaterialCurve {
    pub fn table(self) -> Vec<[f32; 4]> {
        match self {
            Self::Legacy(preset, curve) => preset.table().into_iter().enumerate()
                .map(|(i, color)| curve.apply(i as f32 / (TABLE_SIZE - 1) as f32, color))
                .collect(),
            Self::Windowed(windowed) => windowed.table(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Windowed {
    CtBone,
    HighestDensity,
    Experimental(Tissue),
}

impl Windowed {
    fn table(self) -> Vec<[f32; 4]> {
        let (start, width, low_color, high_color) = match self {
            Self::Experimental(t) => return t.table(),
            // WW 600 / WL 350 places the two knees at 165 and 385 HU.
            Self::CtBone => (115.0 / 600.0, 220.0 / 600.0, [0.76, 0.69, 0.59], [0.98, 0.95, 0.89]),
            Self::HighestDensity => (0.68, 1.0 - 0.68, [0.94; 3], [0.94; 3]),
        };
        (0..TABLE_SIZE)
            .map(|i| {
                let x = i as f32 / (TABLE_SIZE - 1) as f32;
                let u = ((x - start) / width).clamp(0.0, 1.0);
                let sigma = u * u * (3.0 - 2.0 * u);
                let color = if self == Self::CtBone {
                    let colors = [[152u8,105,78],[195,155,119],[221,195,162],[239,224,201],[255,248,235]];
                    let x = sigma * 4.0;
                    let i = (x as usize).min(3);
                    let rgb = |j:usize| Vec3::from_array(colors[j].map(|v| v as f32 / 255.0));
                    rgb(i).lerp(rgb(i+1), x-i as f32)
                } else { Vec3::from_array(low_color).lerp(Vec3::from_array(high_color), sigma) };
                [color.x, color.y, color.z, sigma]
            })
            .collect()
    }

    pub(crate) fn light(self, detailed: bool) -> [f32; 4] {
        match self {
            Self::Experimental(_) | Self::CtBone => [0.38, 0.58, if detailed { 0.025 } else { 0.0 }, 26.0],
            Self::HighestDensity => [0.26, 0.72, if detailed { 0.065 } else { 0.0 }, 24.0],
        }
    }
}

/// A degenerate domain makes windowed rendering transparent for invalid input.
pub(crate) fn window_domain(window: Window) -> [f32; 2] {
    if !window.center.is_finite() || !window.width.is_finite() || window.width <= 0.0 {
        return [0.0; 2];
    }
    let half = window.width.max(1.0) * 0.5;
    let domain = [window.center - half, window.center + half];
    if (domain[1] - domain[0]).is_finite() { domain } else { [0.0; 2] }
}

pub(crate) fn linear_channel(srgb: f32) -> f32 {
    let v = if srgb.is_finite() { srgb.clamp(0.0, 1.0) } else { 0.0 };
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub struct Lookup {
    table: Vec<[f32; 4]>,
    low: f32,
    width: f32,
}

impl Lookup {
    pub fn new(transfer: Transfer) -> Self {
        Self::from_table(transfer.table(), transfer.domain())
    }

    pub(crate) fn from_table(table: Vec<[f32; 4]>, [low, high]: [f32; 2]) -> Self {
        Self {
            table,
            low,
            width: (high - low).max(1.0),
        }
    }

    pub fn sample(&self, value: f32) -> [f32; 4] {
        let index = ((value - self.low) / self.width).clamp(0.0, 1.0) * (TABLE_SIZE - 1) as f32;
        let i = index as usize;
        let t = index - i as f32;
        let a = self.table[i];
        let b = self.table[(i + 1).min(TABLE_SIZE - 1)];
        std::array::from_fn(|n| a[n] + (b[n] - a[n]) * t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_presets_distinguish_air_soft_tissue_and_bone() {
        let lookup = |preset| {
            Lookup::new(Transfer {
                preset,
                opacity: 1.0,
                shift: 0.0,
                window: Window::linear(40.0, 400.0),
                curve: Curve::default(),
            })
        };
        assert_eq!(lookup(Preset::Bone).sample(55.0)[3], 0.0);
        assert!(lookup(Preset::Bone).sample(650.0)[3] > 0.1);
        assert!(lookup(Preset::Tissue).sample(55.0)[3] > 0.06);
        assert_eq!(lookup(Preset::Tissue).sample(650.0)[3], 0.0);
        assert_eq!(lookup(Preset::Lung).sample(-1024.0)[3], 0.0);
        assert!(lookup(Preset::Lung).sample(-730.0)[3] > 0.08);
    }

    #[test]
    fn highest_density_is_monotone_and_windowed() {
        let table = Windowed::HighestDensity.table();
        assert!(table.windows(2).all(|p| p[0][3] <= p[1][3]));
        assert!(table.iter().all(|c| c[0] == c[1] && c[1] == c[2]));
        let sigma = |hu, ww, wl| {
            Lookup::from_table(table.clone(), window_domain(Window::linear(wl, ww))).sample(hu)[3]
        };
        assert_eq!(sigma(40.0, 400.0, 40.0), 0.0);
        assert!(sigma(180.0, 400.0, 40.0) > sigma(180.0, 2000.0, 40.0));
        assert!(sigma(65.0, 50.0, 40.0) > sigma(65.0, 400.0, 40.0));
        assert_eq!(sigma(240.0, 400.0, 500.0), 0.0);
        for ww in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
            assert_eq!(window_domain(Window::linear(0.0, ww)), [0.0; 2]);
        }
        assert_eq!(window_domain(Window::linear(f32::NAN, 1.0)), [0.0; 2]);
        assert_eq!(window_domain(Window::linear(0.0, 0.01)), [-0.5, 0.5]);
    }

    #[test]
    fn ct_bone_rejects_low_signals_without_reducing_cortical_extinction() {
        let transfer = |preset: Preset| Transfer {
            preset,
            opacity: 3.0,
            shift: 0.0,
            window: preset.default_window().unwrap(),
            curve: Curve::default(),
        };
        let bone = Lookup::new(transfer(Preset::CtBone));
        let highest = Lookup::new(transfer(Preset::HighestDensity));
        assert_eq!(bone.sample(160.0)[3], 0.0);
        assert!(bone.sample(300.0)[3] > 0.35);
        assert!(bone.sample(300.0)[3] < highest.sample(300.0)[3]);
        let [red, green, blue, cortical] = bone.sample(700.0);
        assert!(red > green && green > blue);
        assert_eq!(cortical, highest.sample(700.0)[3]);
        let mut shifted = transfer(Preset::CtBone);
        shifted.window.center += 150.0;
        assert_eq!(Lookup::new(shifted).sample(300.0)[3], 0.0);
    }

    #[test]
    fn editable_curve_controls_color_and_opacity_independently() {
        let mut curve = Curve::default();
        curve.points[2] = [0.0, 2.0, 1.0, 0.0];
        assert_eq!(curve.apply(0.5, [0.25; 4]), [0.0, 0.5, 0.25, 0.0]);
        assert_eq!(curve.apply(0.375, [0.25; 4]), [0.125, 0.375, 0.25, 0.125]);
        assert!(curve.valid());
        let absolute = Curve {
            replace: true,
            points: [[0.25, 0.5, 0.75, 0.4]; 5],
        };
        assert_eq!(absolute.apply(0.375, [0.0; 4]), [0.25, 0.5, 0.75, 0.4]);
    }
}
