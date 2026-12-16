use crate::{
    i18n::config_directory,
    lut::{Curve, Preset},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fs, io::Read, path::PathBuf};

use super::Profile;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct UserPreset {
    pub material: Preset,
    pub curve: Curve,
    pub opacity: f32,
    pub shift: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub smoothing: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<[f32; 2]>,
}

impl UserPreset {
    pub fn load(slot: usize) -> Result<Self> {
        let preset = read::<Self>(&format!("preset-{slot}.json"))?;
        ensure!(preset.valid(), "Invalid Voxel transfer preset");
        Ok(preset)
    }

    pub fn save(self, slot: usize) -> Result<()> {
        ensure!(self.valid(), "Invalid Voxel transfer preset");
        write(&format!("preset-{slot}.json"), &self)
    }

    fn valid(self) -> bool {
        self.curve.valid()
            && (0.05..=3.0).contains(&self.opacity)
            && (-500.0..=500.0).contains(&self.shift)
            && (-0.5..=0.5).contains(&self.brightness)
            && (0.5..=2.0).contains(&self.contrast)
            && (0.0..=1.0).contains(&self.smoothing)
            && self.window.is_none_or(|[center, width]| {
                (-65536.0..=65536.0).contains(&center) && (1.0..=131072.0).contains(&width)
            })
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Quality {
    pub profile: Profile,
    pub step: f32,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            profile: Profile::Auto,
            step: 1.0,
        }
    }
}

impl Quality {
    pub fn load() -> Self {
        read::<Self>("quality.json")
            .ok()
            .filter(|prefs| (0.5..=2.5).contains(&prefs.step))
            .unwrap_or_default()
    }

    #[cfg(target_os = "android")]
    pub fn save(self) -> Result<()> {
        write("quality.json", &self)
    }
}

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderDevice {
    #[default]
    Cpu,
    Gpu,
}

#[cfg(target_os = "android")]
impl RenderDevice {
    pub fn load() -> Self {
        read("render-device.json").unwrap_or_default()
    }

    pub fn save(self) -> Result<()> {
        write("render-device.json", &self)
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineVersion {
    #[default]
    Re1,
    Re2,
}

#[cfg(not(target_os = "android"))]
impl EngineVersion {
    const FILE: &'static str = "standard-engine.json";

    pub fn load() -> Self {
        Self::load_preference(file(Self::FILE))
    }

    fn load_preference(path: Result<PathBuf>) -> Self {
        match path.and_then(|path| read_at(&path)) {
            Ok(value) => value,
            Err(error) => {
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    crate::app_log::mark("graphics.standard.preference.invalid");
                }
                Self::default()
            }
        }
    }

    pub fn save(self) -> Result<()> {
        self.save_at(&file(Self::FILE)?)
    }

    fn save_at(self, path: &std::path::Path) -> Result<()> {
        write_at(path, &self, true)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Re1 => "Basic",
            Self::Re2 => "Advanced",
        }
    }
}

#[cfg(not(target_os = "android"))]
impl super::backend::Api {
    pub(crate) fn load() -> Self {
        read("graphics-api.json").unwrap_or_default()
    }

    pub(crate) fn save(self) -> Result<()> {
        write_at(&file("graphics-api.json")?, &self, true)
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RenderQuality {
    pub(crate) resolution: super::resolution::Resolution,
    pub(crate) boost: bool,
    pub(crate) boost_fps: u8,
    pub(crate) adaptive: bool,
    pub(crate) adaptive_fps: u8,
    pub(crate) performance_volume: bool,
    pub(crate) ess: super::re2::ess::EssMode,
    pub(crate) preset: super::quality::Preset,
    pub(crate) detail: Option<super::quality::Options>,
    pub(crate) post: super::quality::Post,
    pub(crate) lod: super::lod::Settings,
}

#[cfg(not(target_os = "android"))]
impl Default for RenderQuality {
    fn default() -> Self {
        Self {
            resolution: Default::default(),
            boost: true,
            boost_fps: 30,
            adaptive: true,
            adaptive_fps: 20,
            performance_volume: false,
            ess: Default::default(),
            preset: Default::default(),
            detail: None,
            post: Default::default(),
            lod: Default::default(),
        }
    }
}

#[cfg(not(target_os = "android"))]
impl RenderQuality {
    pub(crate) fn load() -> Self {
        let mut quality: Self = match read("render-quality.json") {
            Ok(saved) => saved,
            Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && file("quality.json").is_ok_and(|path| !path.exists()) => {
                let mut defaults = Self::default();
                defaults.select_preset(super::quality::Preset::Auto);
                defaults
            }
            Err(_) => Self::default(),
        };
        quality.detail = quality.detail.map(super::quality::Options::sanitized);
        quality.lod = quality.lod.sanitized();
        quality
    }

    pub(crate) fn options(self, legacy: Quality) -> super::quality::Options {
        self.detail.unwrap_or_else(|| super::quality::Options::legacy(legacy))
    }

    pub(crate) fn save(self) -> Result<()> {
        write_at(&file("render-quality.json")?, &self, true)
    }
}

fn file(name: &str) -> Result<PathBuf> {
    Ok(config_directory()
        .context("Voxel configuration directory")?
        .join("voxelpro")
        .join(name))
}

fn read<T: DeserializeOwned>(name: &str) -> Result<T> {
    read_at(&file(name)?)
}

fn read_at<T: DeserializeOwned>(path: &std::path::Path) -> Result<T> {
    let input = fs::File::open(path)?;
    let mut bytes = Vec::new();
    input.take(65_537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65_536, "Voxel settings file size");
    Ok(serde_json::from_slice(&bytes)?)
}

fn write<T: Serialize>(name: &str, value: &T) -> Result<()> {
    write_at(&file(name)?, value, false)
}

fn write_at<T: Serialize>(path: &std::path::Path, value: &T, sync: bool) -> Result<()> {
    let directory = path.parent().context("Voxel settings directory")?;
    fs::create_dir_all(directory)?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), value)?;
    if sync {
        temp.as_file().sync_all()?;
    }
    temp.persist(path)?;
    Ok(())
}

#[cfg(all(test, not(target_os = "android")))]
mod engine_version_tests {
    use super::*;

    #[test]
    fn user_preset_window_round_trips_and_old_slots_remain_valid() {
        let preset = UserPreset {
            material: Preset::CtBone,
            curve: Curve::default(),
            opacity: 3.0,
            shift: 0.0,
            brightness: 0.0,
            contrast: 1.0,
            smoothing: 0.45,
            window: Some([410.0, 720.0]),
        };
        let mut saved = serde_json::to_value(preset).unwrap();
        let restored: UserPreset = serde_json::from_value(saved.clone()).unwrap();
        assert!(restored.valid());
        assert_eq!(restored.material, Preset::CtBone);
        assert_eq!(restored.window, preset.window);
        saved["material"] = "Bone".into();
        saved.as_object_mut().unwrap().remove("window");
        let old: UserPreset = serde_json::from_value(saved).unwrap();
        assert!(old.valid());
        assert_eq!(old.material, Preset::Bone);
        assert_eq!(old.window, None);
    }

    #[test]
    fn missing_unknown_damaged_or_oversized_preference_uses_re1() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(EngineVersion::FILE);
        assert_eq!(
            EngineVersion::load_preference(Ok(path.clone())),
            EngineVersion::Re1
        );
        for bytes in [b"\"re3\"".as_slice(), b"{malformed", &vec![b' '; 65_537]] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(
                EngineVersion::load_preference(Ok(path.clone())),
                EngineVersion::Re1
            );
        }
    }

    #[test]
    fn version_round_trips_and_failed_save_preserves_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(EngineVersion::FILE);
        EngineVersion::Re2.save_at(&path).unwrap();
        assert_eq!(
            EngineVersion::load_preference(Ok(path.clone())),
            EngineVersion::Re2
        );
        // Fails deterministically on all platforms, including tests running as root.
        assert!(EngineVersion::Re1.save_at(&path.join("child")).is_err());
        assert_eq!(
            EngineVersion::load_preference(Ok(path.clone())),
            EngineVersion::Re2
        );
        EngineVersion::Re1.save_at(&path).unwrap();
        assert_eq!(EngineVersion::load_preference(Ok(path)), EngineVersion::Re1);
    }
}

#[cfg(not(target_os = "android"))]
impl super::disk_cache::DiskSettings {
    pub fn load() -> Self {
        read("render-cache.json").unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        self.parent()?;
        ensure!((1..=64).contains(&self.max_gib), "Invalid cache size");
        write_at(&file("render-cache.json")?, self, true)
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SettingsGeometry {
    pub(crate) origin: Option<[f32; 2]>,
    pub(crate) size: Option<[f32; 2]>,
}

#[cfg(not(target_os = "android"))]
impl SettingsGeometry {
    pub(crate) fn load() -> Self {
        let saved: Self = read("settings-window.json").unwrap_or_default();
        Self {
            origin: saved.origin.filter(|pair| pair.iter().all(|v| v.is_finite())),
            size: saved.size.filter(|pair| pair.iter().all(|v| v.is_finite() && *v >= 100.0)),
        }
    }

    pub(crate) fn save(self) -> Result<()> {
        write("settings-window.json", &self)
    }
}
