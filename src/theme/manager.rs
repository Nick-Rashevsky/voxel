use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    palette::{Color, Error, MAX_BYTES, Palette, Theme, readable_on},
    presets,
};

const DEFAULT: &str = "voxel-dark";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    appearance: Appearance,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Appearance {
    pub theme_id: String,
    pub use_custom_accent: bool,
    pub custom_accent: Color,
    pub use_custom_rounding: bool,
    pub custom_rounding: f32,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme_id: DEFAULT.into(),
            use_custom_accent: false,
            custom_accent: Color::parse("#1793D1").unwrap(),
            use_custom_rounding: false,
            custom_rounding: 6.0,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Source {
    BuiltIn(&'static str),
    Portable,
    User(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub theme: Theme,
    pub source: Source,
    pub bytes: Vec<u8>,
}

pub(crate) enum Import {
    Installed(String),
    Confirm(Replacement),
}

pub(crate) struct Replacement {
    entry: Box<Entry>,
    expected: Option<Vec<u8>>,
    pub name: String,
}

pub(crate) struct ThemeDirectory {
    portable: Option<PathBuf>,
    pub user: Option<PathBuf>,
    config: Option<PathBuf>,
}

impl ThemeDirectory {
    fn platform() -> Self {
        let config = crate::i18n::config_directory();
        #[cfg(target_os = "android")]
        let (portable, user) = (None, crate::android::themes_directory());
        #[cfg(not(target_os = "android"))]
        let (portable, user) = {
            let program = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| std::env::current_exe().ok());
            (
                program.and_then(|path| path.parent().map(|dir| dir.join("themes"))),
                config.as_ref().map(|dir| dir.join("themes")),
            )
        };
        Self {
            portable,
            user,
            config: config.map(|dir| dir.join("appearance.toml")),
        }
    }
}

pub(crate) struct Manager {
    entries: BTreeMap<String, Entry>,
    pub preferences: Appearance,
    pub directory: ThemeDirectory,
}

impl Manager {
    pub fn load() -> Self {
        Self::new(ThemeDirectory::platform())
    }

    fn new(directory: ThemeDirectory) -> Self {
        let preferences = directory
            .config
            .as_ref()
            .and_then(|path| match read_theme(path) {
                Ok(bytes) => {
                    let parsed = std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|text| toml::from_str::<Config>(text).ok());
                    if parsed.is_none() {
                        log_skip(Error::Format);
                    }
                    parsed.map(|config| config.appearance)
                }
                Err(error) => {
                    if path.exists() {
                        log_skip(error);
                    }
                    None
                }
            })
            .unwrap_or_default();
        let mut manager = Self {
            entries: BTreeMap::new(),
            preferences,
            directory,
        };
        if !(0.0..=16.0).contains(&manager.preferences.custom_rounding) {
            manager.preferences.custom_rounding = Appearance::default().custom_rounding;
        }
        manager.refresh();
        manager
    }

    pub fn refresh(&mut self) {
        self.entries = presets::iter()
            .map(|(group, bytes)| {
                let theme = Theme::parse(bytes).expect("embedded Voxel theme");
                (
                    theme.metadata.id.clone(),
                    Entry {
                        theme,
                        source: Source::BuiltIn(group),
                        bytes: bytes.to_vec(),
                    },
                )
            })
            .collect();

        // Each directory is sorted for deterministic collisions. A user file can
        // override a portable file, while the identifiers of presets are reserved.
        for (dir, user) in [
            (self.directory.user.as_deref(), true),
            (self.directory.portable.as_deref(), false),
        ] {
            if let Some(dir) = dir {
                scan(dir, user, &mut self.entries);
            }
        }
        if !self.entries.contains_key(&self.preferences.theme_id) {
            self.preferences.theme_id = DEFAULT.into();
        }
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.get(id)
    }

    pub fn active(&self) -> &Entry {
        self.entry(&self.preferences.theme_id)
            .unwrap_or(&self.entries[DEFAULT])
    }

    pub fn effective(&self) -> Palette {
        let mut palette = self.active().theme.palette();
        if self.preferences.use_custom_accent {
            palette.accent = self.preferences.custom_accent.0;
            palette.accent_hover = palette.accent.lerp_to_gamma(palette.text, 0.16);
            palette.accent_text = readable_on(palette.accent_text, palette.accent);
        }
        if self.preferences.use_custom_rounding {
            palette.rounding = self.preferences.custom_rounding;
        }
        palette
    }

    pub fn save(&self) -> Result<(), Error> {
        let path = self.directory.config.as_deref().ok_or(Error::Unavailable)?;
        let config = Config {
            appearance: self.preferences.clone(),
        };
        let text = toml::to_string_pretty(&config).map_err(|_| Error::Format)?;
        write_file(path, text.as_bytes(), true)
    }

    pub fn begin_import(&mut self, bytes: Vec<u8>) -> Result<Import, Error> {
        let theme = Theme::parse(&bytes)?;
        let directory = self.directory.user.as_deref().ok_or(Error::Unavailable)?;
        let id = &theme.metadata.id;
        let existing = self.entries.get(id);
        let path = match existing.map(|entry| &entry.source) {
            Some(Source::BuiltIn(_)) => return Err(Error::BuiltIn),
            Some(Source::User(path)) => path.clone(),
            _ => directory.join(format!("theme-{id}.toml")),
        };
        let entry = Entry {
            theme,
            source: Source::User(path.clone()),
            bytes,
        };
        let expected = match fs::symlink_metadata(&path) {
            Ok(info) if info.is_file() => {
                let current = read_theme(&path)?;
                let valid = Theme::parse(&current).ok();
                if valid
                    .as_ref()
                    .is_some_and(|theme| theme.metadata.id != entry.theme.metadata.id)
                {
                    return Err(Error::Conflict);
                }
                Some(current)
            }
            Ok(_) => return Err(Error::Conflict),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(Error::Io),
        };
        if expected.is_some() || existing.is_some() {
            let name = existing.map_or_else(
                || entry.theme.metadata.name.clone(),
                |existing| existing.theme.metadata.name.clone(),
            );
            return Ok(Import::Confirm(Replacement {
                entry: Box::new(entry),
                expected,
                name,
            }));
        }
        self.install(entry, false).map(Import::Installed)
    }

    pub fn replace(&mut self, replacement: Replacement) -> Result<String, Error> {
        let Source::User(path) = &replacement.entry.source else {
            return Err(Error::Conflict);
        };
        let replace = if let Some(expected) = &replacement.expected {
            if !fs::symlink_metadata(path).is_ok_and(|info| info.is_file())
                || read_theme(path).as_ref() != Ok(expected)
            {
                return Err(Error::Conflict);
            }
            true
        } else {
            false
        };
        self.install(*replacement.entry, replace)
    }

    fn install(&mut self, entry: Entry, replace: bool) -> Result<String, Error> {
        let Source::User(path) = &entry.source else {
            return Err(Error::Conflict);
        };
        write_file(path, &entry.bytes, replace)?;
        let id = entry.theme.metadata.id.clone();
        self.entries.insert(id.clone(), entry);
        Ok(id)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), Error> {
        let entry = self.entry(id).ok_or(Error::Unavailable)?;
        let Source::User(path) = &entry.source else {
            return Err(Error::Conflict);
        };
        if !fs::symlink_metadata(path).is_ok_and(|info| info.is_file())
            || read_theme(path).as_ref() != Ok(&entry.bytes)
        {
            return Err(Error::Conflict);
        }
        fs::remove_file(path).map_err(|_| Error::Io)?;
        if self.preferences.theme_id == id {
            self.preferences.theme_id = DEFAULT.into();
            self.preferences.use_custom_accent = false;
            self.preferences.use_custom_rounding = false;
        }
        self.refresh();
        Ok(())
    }

    #[cfg(not(target_os = "android"))]
    pub fn export(&self, id: &str, directory: &Path) -> Result<(), Error> {
        let entry = self.entry(id).ok_or(Error::Unavailable)?;
        write_file(
            &directory.join(format!("theme-{id}.toml")),
            &entry.bytes,
            false,
        )
    }
}

fn scan(dir: &Path, user: bool, entries: &mut BTreeMap<String, Entry>) {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(_) => {
            log_skip(Error::Io);
            return;
        }
    };
    let mut paths = Vec::new();
    for file in files {
        match file {
            Ok(file) if file.file_type().is_ok_and(|kind| kind.is_file()) => {
                let path = file.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
                {
                    paths.push(path);
                }
            }
            Ok(_) => {}
            Err(_) => log_skip(Error::Io),
        }
    }
    paths.sort_unstable();
    for path in paths {
        let result = read_theme(&path).and_then(|bytes| Ok((Theme::parse(&bytes)?, bytes)));
        match result {
            Ok((theme, bytes)) => {
                let id = theme.metadata.id.clone();
                if let std::collections::btree_map::Entry::Vacant(slot) = entries.entry(id) {
                    let source = if user {
                        Source::User(path)
                    } else {
                        Source::Portable
                    };
                    slot.insert(Entry {
                        theme,
                        source,
                        bytes,
                    });
                } else {
                    log_skip(Error::Conflict);
                }
            }
            Err(error) => log_skip(error),
        }
    }
}

fn log_skip(error: Error) {
    crate::app_log::event("theme.skip", format_args!("reason={}", error.reason()));
}

pub(crate) fn read_theme(path: &Path) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    if !fs::metadata(path).map_err(|_| Error::Io)?.is_file() {
        return Err(Error::Io);
    }
    let file = File::open(path).map_err(|_| Error::Io)?;
    if !file.metadata().map_err(|_| Error::Io)?.is_file() {
        return Err(Error::Io);
    }
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Io)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(bytes)
}

fn write_file(path: &Path, bytes: &[u8], replace: bool) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::Unavailable)?;
    fs::create_dir_all(parent).map_err(|_| Error::Io)?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
    file.write_all(bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| Error::Io)?;
    if replace {
        file.persist(path).map_err(|_| Error::Io)?;
    } else {
        file.persist_noclobber(path).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                Error::Conflict
            } else {
                Error::Io
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette::contrast;
    use eframe::egui::Color32;

    const EXAMPLE: &[u8] = include_bytes!("../../docs/custom-theme-example.toml");

    fn directory(root: &Path) -> ThemeDirectory {
        ThemeDirectory {
            portable: Some(root.join("portable")),
            user: Some(root.join("themes")),
            config: Some(root.join("appearance.toml")),
        }
    }

    fn edited(old: &str, new: &str) -> Vec<u8> {
        std::str::from_utf8(EXAMPLE)
            .unwrap()
            .replace(old, new)
            .into_bytes()
    }

    #[test]
    fn v1_parses_utf8_and_supplies_defaults_for_omitted_roles() {
        let theme = Theme::parse(EXAMPLE).unwrap();
        assert_eq!(theme.metadata.name, "Контрастный индиго");
        let p = theme.palette();
        assert_eq!(p.accent, Color::parse("#A5B4FC").unwrap().0);
        assert_eq!(p.info, p.text_secondary);
        assert_eq!(p.border_width, 1.0);
        assert!(contrast(p.accent_text, p.accent) >= 4.5);
    }

    #[test]
    fn invalid_theme_files_are_rejected() {
        for (original, edited_value, expected) in [
            ("#A5B4FC", "#z00000", Error::Format),
            ("#A5B4FC", "A5B4FC", Error::Format),
            ("accent =", "other =", Error::Format),
            ("version = 1", "version = 7", Error::Version),
            ("contrast-indigo", "../outside", Error::Metadata),
            ("rounding = 7.0", "rounding = nan", Error::Style),
            ("rounding = 7.0", "rounding = 17.0", Error::Style),
        ] {
            assert_eq!(
                Theme::parse(&edited(original, edited_value)).unwrap_err(),
                expected
            );
        }
        assert_eq!(Theme::parse(&[255]).unwrap_err(), Error::Utf8);
        assert_eq!(
            Theme::parse(&vec![0; MAX_BYTES + 1]).unwrap_err(),
            Error::TooLarge
        );
    }

    #[test]
    fn presets_have_unique_ids_and_readable_text() {
        let mut ids = std::collections::BTreeSet::new();
        for (_, bytes) in presets::iter() {
            let theme = Theme::parse(bytes).unwrap();
            let palette = theme.palette();
            assert!(ids.insert(theme.metadata.id.clone()));
            for fill in [palette.background, palette.surface, palette.surface_alt] {
                assert!(contrast(palette.text, fill) >= 4.5, "{}", theme.metadata.id);
            }
            assert!(contrast(palette.accent_text, palette.accent) >= 4.5);
            assert!(contrast(palette.selection_text, palette.selection) >= 4.5);
            assert!(
                contrast(
                    palette.accent_foreground(palette.accent_hover),
                    palette.accent_hover
                ) >= 4.5
            );
        }
        assert_eq!(ids.len(), 19);
    }

    #[test]
    fn scan_resolves_duplicates_and_skips_invalid_documents() {
        let root = tempfile::tempdir().unwrap();
        let paths = directory(root.path());
        let portable = paths.portable.as_ref().unwrap();
        let user = paths.user.as_ref().unwrap();
        write_file(&portable.join("indigo.toml"), EXAMPLE, false).unwrap();
        write_file(
            &user.join("a.TOML"),
            &edited("Контрастный индиго", "User theme"),
            false,
        )
        .unwrap();
        write_file(&user.join("b.toml"), EXAMPLE, false).unwrap();
        write_file(
            &user.join("reserved.toml"),
            &edited("contrast-indigo", DEFAULT),
            false,
        )
        .unwrap();
        write_file(&user.join("broken.toml"), b"broken", false).unwrap();
        let manager = Manager::new(paths);
        assert_eq!(manager.entries().count(), 20);
        assert_eq!(
            manager
                .entry("contrast-indigo")
                .unwrap()
                .theme
                .metadata
                .name,
            "User theme"
        );
        assert!(matches!(
            manager.entry(DEFAULT).unwrap().source,
            Source::BuiltIn(_)
        ));
    }

    #[test]
    fn import_is_byte_preserving_and_replacement_requires_confirmation() {
        let root = tempfile::tempdir().unwrap();
        let mut manager = Manager::new(directory(root.path()));
        assert!(
            matches!(manager.begin_import(EXAMPLE.to_vec()), Ok(Import::Installed(id)) if id == "contrast-indigo")
        );
        let entry = manager.entry("contrast-indigo").unwrap();
        let Source::User(path) = &entry.source else {
            panic!("import must use the user directory")
        };
        let path = path.clone();
        let changed = edited("Контрастный индиго", "Updated");
        let Ok(Import::Confirm(replacement)) = manager.begin_import(changed.clone()) else {
            panic!("existing theme needs confirmation");
        };
        assert_eq!(fs::read(&path).unwrap(), EXAMPLE);
        manager.replace(replacement).unwrap();
        assert_eq!(fs::read(&path).unwrap(), changed);
        #[cfg(not(target_os = "android"))]
        {
            manager
                .export("contrast-indigo", &root.path().join("export"))
                .unwrap();
            assert_eq!(
                fs::read(root.path().join("export/theme-contrast-indigo.toml")).unwrap(),
                changed
            );
        }
        assert!(matches!(
            manager.begin_import(edited("contrast-indigo", DEFAULT)),
            Err(Error::BuiltIn)
        ));
        let Ok(Import::Confirm(obsolete)) = manager.begin_import(EXAMPLE.to_vec()) else {
            panic!("expected confirmation");
        };
        fs::write(&path, edited("Контрастный индиго", "Changed elsewhere")).unwrap();
        assert_eq!(manager.replace(obsolete), Err(Error::Conflict));
    }

    #[test]
    fn preferences_reload_and_fall_back_after_removal_or_damage() {
        let root = tempfile::tempdir().unwrap();
        let mut manager = Manager::new(directory(root.path()));
        manager.begin_import(EXAMPLE.to_vec()).unwrap();
        manager.preferences.theme_id = "contrast-indigo".into();
        manager.preferences.use_custom_accent = true;
        manager.preferences.custom_accent = Color(Color32::WHITE);
        manager.preferences.use_custom_rounding = true;
        manager.preferences.custom_rounding = 15.0;
        manager.save().unwrap();

        let manager = Manager::new(directory(root.path()));
        assert_eq!(manager.active().theme.metadata.id, "contrast-indigo");
        assert_eq!(manager.effective().accent, Color32::WHITE);
        assert!(contrast(manager.effective().accent_text, Color32::WHITE) >= 4.5);
        assert_eq!(manager.effective().rounding, 15.0);
        let path = match &manager.active().source {
            Source::User(path) => path.clone(),
            _ => panic!("custom theme should be active"),
        };
        fs::write(&path, b"broken").unwrap();
        let mut restored = Manager::new(directory(root.path()));
        assert_eq!(restored.active().theme.metadata.id, DEFAULT);
        assert_eq!(restored.effective().rounding, 15.0);
        let Ok(Import::Confirm(replacement)) = restored.begin_import(EXAMPLE.to_vec()) else {
            panic!("the damaged file should need confirmation");
        };
        restored.replace(replacement).unwrap();
        restored.preferences.theme_id = "contrast-indigo".into();
        restored.delete("contrast-indigo").unwrap();
        assert_eq!(restored.active().theme.metadata.id, DEFAULT);
        assert!(!restored.preferences.use_custom_accent);
        assert!(!restored.preferences.use_custom_rounding);
        assert_eq!(restored.delete(DEFAULT), Err(Error::Conflict));
    }
}
