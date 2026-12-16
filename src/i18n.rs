use std::{cell::Cell, fmt, fs, io, path::PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Russian,
    English,
}

thread_local! {
    static LANGUAGE: Cell<Language> = const { Cell::new(Language::Russian) };
}

impl Language {
    pub fn current() -> Self {
        LANGUAGE.get()
    }

    pub fn activate(self) {
        LANGUAGE.set(self);
    }

    pub fn load() -> Self {
        let value = preference_file().and_then(|path| fs::read_to_string(path).ok());
        match value.as_deref().map(str::trim) {
            Some("en") => Self::English,
            _ => Self::Russian,
        }
    }

    pub fn save(self) -> io::Result<()> {
        let path = preference_file().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                tr("Папка настроек недоступна", "Settings folder unavailable"),
            )
        })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            path,
            match self {
                Self::Russian => "ru\n",
                Self::English => "en\n",
            },
        )
    }
}

fn preference_file() -> Option<PathBuf> {
    Some(config_directory()?.join("language"))
}

#[cfg(target_os = "android")]
pub fn config_directory() -> Option<PathBuf> {
    crate::android::config_directory()
}

#[cfg(not(target_os = "android"))]
pub fn config_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    let directory = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    Some(directory?.join("voxel-dicom"))
}

pub fn tr<'a>(ru: &'a str, en: &'a str) -> &'a str {
    match Language::current() {
        Language::Russian => ru,
        Language::English => en,
    }
}

#[derive(Debug)]
pub struct LocalizedError(pub &'static str, pub &'static str);

impl fmt::Display for LocalizedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(tr(self.0, self.1))
    }
}

impl std::error::Error for LocalizedError {}

pub fn app_name() -> &'static str {
    tr("Воксель", "Voxel")
}

pub fn window_title() -> String {
    format!(
        "{} {} · {}",
        app_name(),
        env!("CARGO_PKG_VERSION"),
        tr("Просмотр DICOM", "DICOM Viewer")
    )
}

macro_rules! localized_format {
    ($ru:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::Language::current() {
            $crate::i18n::Language::Russian => format!($ru $(, $arg)*),
            $crate::i18n::Language::English => format!($en $(, $arg)*),
        }
    };
}

pub(crate) use localized_format;
