use serde::{Deserialize, Serialize};

use super::re2::{GradientMethod, Lighting, LightingMode};
use super::{Profile, settings::Quality};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Preset {
    Auto,
    #[serde(rename = "performance", alias = "fast")]
    Fast,
    Balanced,
    High,
    Ultra,
    #[default]
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Interpolation {
    #[default]
    Automatic,
    Hardware,
    Manual,
    Nearest,
    Bilinear,
}

impl Interpolation {
    pub(crate) fn preference(self) -> Option<&'static str> {
        match self {
            Self::Automatic | Self::Hardware => None,
            Self::Manual => Some("manual"),
            Self::Nearest => Some("nearest"),
            Self::Bilinear => Some("bilinear"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Options {
    pub(crate) profile: Profile,
    pub(crate) step: f32,
    pub(crate) smoothing: Option<f32>,
    pub(crate) interpolation: Interpolation,
    pub(crate) gradient: GradientMethod,
    pub(crate) light: Light,
}

impl Default for Options {
    fn default() -> Self {
        Self::legacy(Quality::default())
    }
}

impl Options {
    pub(crate) fn legacy(quality: Quality) -> Self {
        Self {
            profile: quality.profile,
            step: quality.step,
            smoothing: None,
            interpolation: Interpolation::Automatic,
            gradient: GradientMethod::Central,
            light: Light::default(),
        }
    }

    pub(crate) fn sanitized(mut self) -> Self {
        self.step = finite(self.step, 1.0, 0.5, 2.5);
        self.smoothing = self.smoothing.map(|x| finite(x, 0.45, 0., 1.));
        self.light.coefficients = std::array::from_fn(|i| {
            let default = Lighting::default().coefficients[i];
            if i == 3 {
                finite(self.light.coefficients[i], default, 1., 128.)
            } else {
                finite(self.light.coefficients[i], default, 0., 1.)
            }
        });
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Light {
    pub(crate) mode: LightingMode,
    pub(crate) fixed_direction: bool,
    pub(crate) coefficients: [f32; 4],
}

impl Default for Light {
    fn default() -> Self {
        let lighting = Lighting::default();
        Self {
            mode: lighting.mode,
            fixed_direction: false,
            coefficients: lighting.coefficients,
        }
    }
}

impl Light {
    pub(crate) fn resolve(self) -> Lighting {
        let mut light = Lighting::from_environment();
        let saved_mode = std::env::var_os("VOXEL_RE2_LIGHTING").is_none();
        if saved_mode {
            light.mode = self.mode;
        }
        if std::env::var_os("VOXEL_RE2_LIGHT_DIRECTION").is_none() {
            light.direction = self.fixed_direction.then_some(-glam::Vec3::Y);
        }
        for (i, name) in ["AMBIENT", "DIFFUSE", "SPECULAR", "SHININESS"]
            .iter()
            .enumerate()
        {
            if saved_mode && std::env::var_os(format!("VOXEL_RE2_LIGHT_{name}")).is_none() {
                light.coefficients[i] = self.coefficients[i];
            }
        }
        light
    }
}

fn finite(value: f32, default: f32, low: f32, high: f32) -> f32 {
    if value.is_finite() {
        value.clamp(low, high)
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume_engine::settings::RenderQuality;

    #[test]
    fn public_presets_roundtrip_and_keep_volume_native() {
        for p in [Preset::Auto, Preset::Fast, Preset::Balanced, Preset::High, Preset::Ultra] {
            let mut q = RenderQuality::default();
            q.performance_volume = true;
            q.select_preset(p);
            assert!(!q.performance_volume && q.post.native_when_idle);
            assert_eq!(q.lod, Default::default());
            assert!(q.detail.unwrap().step <= 1.0);
            let restored: RenderQuality = serde_json::from_slice(&serde_json::to_vec(&q).unwrap()).unwrap();
            assert_eq!(q, restored);
        }
        assert_eq!(serde_json::from_str::<Preset>(r#""fast""#).unwrap(), Preset::Fast);
    }

    #[test]
    fn presets_keep_manual_settings() {
        let mut settings = RenderQuality::default();
        settings.select_preset(Preset::Fast);
        let mut detail = settings.detail.unwrap();
        detail.step = 2.0;
        settings.detail = Some(detail);
        settings.select_preset(Preset::Custom);
        assert_eq!(settings.detail.unwrap().step, 2.0);
        assert_eq!(settings.post.upscale.side(300), 200);
        assert!(settings.post.native_when_idle);
        settings.select_preset(Preset::Balanced);
        assert_eq!(settings.detail.unwrap().step, 0.9);
        assert_eq!(Upscale::Performance.side(301), 151);
        assert_eq!(Upscale::Quality.side(1), 1);
    }

    #[test]
    fn old_settings_keep_the_legacy_ray_step_without_enabling_effects() {
        let settings: RenderQuality =
            serde_json::from_str(r#"{"resolution":"p768","boost":false}"#).unwrap();
        let fallback = Quality {
            profile: Profile::Basic,
            step: 1.7,
        };
        assert_eq!(settings.options(fallback).step, 1.7);
        assert!(settings.options(fallback).smoothing.is_none());
        assert_eq!(settings.preset, Preset::Custom);
        assert!(!settings.boost);
    }
}

impl super::settings::RenderQuality {
    pub(crate) fn select_preset(&mut self, preset: Preset) {
        use super::resolution::Resolution;
        self.preset = preset;
        let (profile, resolution, step, smoothing, gradient) = match preset {
            Preset::Auto => (Profile::Auto, Resolution::P512, 0.9, 0.45, GradientMethod::Central),
            Preset::Fast => (
                Profile::Basic,
                Resolution::P256,
                1.0,
                0.45,
                GradientMethod::OneSided,
            ),
            Preset::Balanced => (
                Profile::Basic,
                Resolution::P512,
                0.9,
                0.45,
                GradientMethod::Central,
            ),
            Preset::High => (
                Profile::Advanced,
                Resolution::P768,
                0.9,
                0.45,
                GradientMethod::Central,
            ),
            Preset::Ultra => (
                Profile::Advanced,
                Resolution::Native,
                0.8,
                0.45,
                GradientMethod::Central,
            ),
            Preset::Custom => return,
        };
        self.detail = Some(Options {
            profile,
            step,
            smoothing: Some(smoothing),
            gradient,
            ..Options::default()
        });
        self.post = Post {
            upscale: match preset {
                Preset::Fast => Upscale::Quality,
                Preset::Balanced | Preset::Auto => Upscale::UltraQuality,
                _ => Upscale::Native,
            },
            native_when_idle: true,
            fxaa: false,
        };
        self.resolution = resolution;
        self.ess = Default::default();
        self.lod = Default::default();
        self.performance_volume = false;
        self.adaptive = matches!(preset, Preset::Auto | Preset::Fast | Preset::Balanced);
        self.boost = self.adaptive;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Upscale {
    #[default]
    Native,
    UltraQuality,
    Quality,
    Balanced,
    Performance,
}

impl Upscale {
    pub(crate) const OPTIONS: [Self; 5] = [
        Self::Native,
        Self::UltraQuality,
        Self::Quality,
        Self::Balanced,
        Self::Performance,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::UltraQuality => "FSR Ultra Quality",
            Self::Quality => "FSR Quality",
            Self::Balanced => "FSR Balanced",
            Self::Performance => "FSR Performance",
        }
    }

    pub(crate) fn side(self, output: u32) -> u32 {
        let factor = match self {
            Self::Native => 10,
            Self::UltraQuality => 13,
            Self::Quality => 15,
            Self::Balanced => 17,
            Self::Performance => 20,
        };
        (u64::from(output) * 10).div_ceil(factor).max(1) as u32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Post {
    pub(crate) fxaa: bool,
    pub(crate) upscale: Upscale,
    pub(crate) native_when_idle: bool,
}

impl Default for Post {
    fn default() -> Self {
        Self {
            fxaa: false,
            upscale: Upscale::Native,
            native_when_idle: true,
        }
    }
}

impl Post {
    pub(crate) fn requested(self) -> bool {
        self.fxaa || self.upscale != Upscale::Native
    }
}
