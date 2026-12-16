#[cfg(not(target_os = "android"))]
pub(crate) mod adaptation;
#[cfg(not(target_os = "android"))]
pub(crate) mod backend;
#[cfg(not(target_os = "android"))]
pub(crate) mod disk_cache;
#[cfg(not(target_os = "android"))]
pub(crate) mod governor;
#[cfg(not(target_os = "android"))]
pub(crate) mod lod;
#[cfg(not(target_os = "android"))]
pub(crate) mod re2;
#[cfg(not(target_os = "android"))]
pub(crate) mod quality;
pub mod reconstruction;
#[cfg(not(target_os = "android"))]
pub(crate) mod resolution;
pub mod ruler;
pub mod settings;
pub mod surface;
#[cfg(not(target_os = "android"))]
pub mod switching;

use serde::{Deserialize, Serialize};
use wgpu::{Adapter, Device, DeviceType, TextureFormat, TextureFormatFeatureFlags, TextureUsages};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    #[default]
    Auto,
    Basic,
    Advanced,
}

impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => crate::i18n::tr("Авто", "Auto"),
            Self::Basic => "Basic",
            Self::Advanced => "Advanced",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    advanced: bool,
    pub texture_limit: usize,
    pub budget: usize,
}

impl Capabilities {
    pub const FALLBACK: Self = Self {
        advanced: false,
        texture_limit: 0,
        budget: 0,
    };

    pub fn detect(adapter: &Adapter, device: &Device) -> Self {
        let limits = device.limits();
        let adapter_limits = adapter.limits();
        let format = adapter.get_texture_format_features(TextureFormat::Rg16Float);
        let filtered = format.flags.contains(TextureFormatFeatureFlags::FILTERABLE)
            && format
                .allowed_usages
                .contains(TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST);
        let device_type = adapter.get_info().device_type;
        let advanced = limits.max_texture_dimension_3d >= 1024
            && adapter_limits.max_buffer_size >= 128 * 1024 * 1024
            && limits.max_sampled_textures_per_shader_stage >= 3
            && adapter_limits.max_compute_invocations_per_workgroup >= 128
            && filtered
            && device_type != DeviceType::Cpu;
        let budget_mib = match device_type {
            DeviceType::DiscreteGpu if advanced => 224,
            DeviceType::Cpu => 56,
            _ => 112,
        };
        Self {
            advanced,
            texture_limit: limits.max_texture_dimension_3d as usize,
            budget: budget_mib * 1024 * 1024,
        }
    }

    pub fn profile(self, preference: Profile) -> Profile {
        if preference != Profile::Basic && self.advanced {
            Profile::Advanced
        } else {
            Profile::Basic
        }
    }

    pub fn automatic(self) -> Profile {
        if self.budget > 112 * 1024 * 1024 {
            self.profile(Profile::Auto)
        } else {
            Profile::Basic
        }
    }

    pub fn resolve(self, preference: Profile) -> Profile {
        if preference == Profile::Auto {
            self.automatic()
        } else {
            self.profile(preference)
        }
    }

    pub fn supports_advanced(self) -> bool {
        self.advanced
    }

    pub fn disable_advanced(&mut self) {
        self.advanced = false;
    }

    #[cfg(test)]
    pub fn test_device(advanced: bool) -> Self {
        Self {
            advanced,
            texture_limit: 1024,
            budget: 8 * 1024 * 1024,
        }
    }

    pub fn texture_size(self, original: [usize; 3], bytes_per_voxel: usize) -> Option<[usize; 3]> {
        let capacity = self.budget.checked_div(bytes_per_voxel)?;
        let fits = |size: [usize; 3]| {
            size.into_iter()
                .try_fold(1_usize, usize::checked_mul)
                .is_some_and(|count| count <= capacity)
        };
        if original.contains(&0) {
            return None;
        }
        let minimum = original.map(|n| n.min(2));
        if !fits(minimum) || minimum.iter().any(|n| *n > self.texture_limit) {
            return None;
        }
        let original = original.map(|n| n.min(self.texture_limit));
        if fits(original) {
            return Some(original);
        }
        let scaled = |scale: f64| {
            std::array::from_fn::<_, 3, _>(|i| {
                ((original[i] as f64 * scale) as usize).max(minimum[i])
            })
        };
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..32 {
            let middle = (low + high) * 0.5;
            if fits(scaled(middle)) {
                low = middle;
            } else {
                high = middle;
            }
        }
        Some(scaled(low))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_and_texture_budget_depend_on_capabilities() {
        assert_eq!(
            Capabilities::FALLBACK.resolve(Profile::Advanced),
            Profile::Basic
        );
        let caps = Capabilities {
            advanced: true,
            texture_limit: 1024,
            budget: 112 << 20,
        };
        assert_eq!(caps.resolve(Profile::Auto), Profile::Basic);
        assert_eq!(caps.resolve(Profile::Advanced), Profile::Advanced);
        assert_eq!(caps.resolve(Profile::Basic), Profile::Basic);
        let size = caps.texture_size([512, 512, 1900], 4).unwrap();
        assert!(size.iter().product::<usize>() * 4 <= caps.budget);
        assert!(size[2] <= 1024);
        assert_eq!(size[0], size[1]);
        assert_eq!(caps.texture_size([2, 8, 2], 4), Some([2, 8, 2]));
    }
    #[test]
    fn texture_budget_validates_zero_and_overflow_inputs() {
        let limits = Capabilities {
            advanced: false,
            texture_limit: usize::MAX,
            budget: 112 << 20,
        };
        assert_eq!(limits.texture_size([0, 2, 2], 2), None);
        assert_eq!(limits.texture_size([2, 2, 2], 0), None);
        if let Some(size) = limits.texture_size([usize::MAX; 3], 4) {
            assert!(
                size.into_iter()
                    .try_fold(4usize, usize::checked_mul)
                    .is_some_and(|bytes| bytes <= limits.budget)
            );
        }
    }
}
