use std::{
    fmt,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
const FILE_NAME: &str = "voxel.log";

pub fn init(role: &'static str) {
    let _ = PATH.set(find_path());
    event(
        "process.start",
        format_args!(
            "version={} role={role} os={} arch={}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if let Some(position) = panic.location() {
            let file = Path::new(position.file())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unknown");
            event(
                "panic",
                format_args!("source={file} line={}", position.line()),
            );
        } else {
            mark("panic");
        }
        // The panic payload can contain a DICOM path or other identifying text.
        // Leave the normal stderr behavior intact and never include it in voxel.log.
        previous(panic);
    }));
}

fn find_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|exe| {
        let path = exe.parent()?.join(FILE_NAME);
        open(&path).ok().map(|_| path)
    });
    exe.or_else(|| {
        let dir = crate::i18n::config_directory()?;
        fs::create_dir_all(&dir).ok()?;
        let path = dir.join(FILE_NAME);
        open(&path).ok().map(|_| path)
    })
}

pub fn path() -> Option<&'static Path> {
    PATH.get()?.as_deref()
}

fn open(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new().append(true).create(true).open(path)
}

pub fn mark(name: &'static str) {
    event(name, format_args!(""));
}

/// Only pass numeric diagnostics, enums or literals. Paths, study identifiers and
/// error display strings go to the UI, never to the crash log.
pub fn event(name: &'static str, fields: fmt::Arguments<'_>) {
    if let Some(path) = path() {
        let time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let pid = std::process::id();
        let line = format!("{time} pid={pid} {name} {fields}\n");
        if let Ok(mut log) = open(path) {
            let _ = log.write_all(line.as_bytes());
        }
    }
}

pub fn error(name: &'static str, error: &anyhow::Error) {
    // LocalizedError carries compile-time messages, separate from user/decoder input.
    if let Some(local) = error.downcast_ref::<crate::i18n::LocalizedError>() {
        event(name, format_args!("reason={}", local.1));
    } else if let Some(io) = error.downcast_ref::<io::Error>() {
        event(
            name,
            format_args!("io_kind={:?} os_code={:?}", io.kind(), io.raw_os_error()),
        );
    } else {
        mark(name);
    }
}
