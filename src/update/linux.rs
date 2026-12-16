use anyhow::{Context, Result, ensure};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

const FILES: &str = include_str!("../../packaging/linux/files.txt");
const MAX_EXPANDED: u64 = 768 * 1024 * 1024;

fn private(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir()
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o722 == 0o700
    );
    Ok(())
}

fn layout(root: &Path, version: &str) -> Result<()> {
    private(root)?;
    for item in walkdir::WalkDir::new(root).min_depth(1) {
        let item = item?;
        let path = item.path();
        let name = path
            .strip_prefix(root)?
            .to_str()
            .context("unexpected file")?;
        if item.file_type().is_dir() {
            ensure!(matches!(name, "docs" | "licenses" | "themes"));
            private(path)?;
        } else {
            let local =
                name == "voxel.log" || (name.starts_with("themes/") && name.ends_with(".toml"));
            ensure!(item.file_type().is_file() && (local || FILES.lines().any(|f| f == name)));
            let m = path.symlink_metadata()?;
            ensure!(
                m.nlink() == 1
                    && m.mode() & 0o022 == 0
                    && m.uid() == rustix::process::geteuid().as_raw()
            );
        }
    }
    ensure!(FILES.lines().all(|f| root.join(f).is_file()));
    ensure!(fs::read_to_string(root.join(".universal"))?.trim() == version);
    Ok(())
}

fn eligible(root: &Path, home: &Path, version: &str) -> Result<()> {
    ensure!(root.starts_with(home) && root.file_name().is_some_and(|s| s == "Voxel"));
    ensure!(!root.starts_with("/usr") && !root.starts_with("/opt") && !root.starts_with("/var"));
    let parent = root.parent().context("parent")?;
    private(parent)?;
    layout(root, version)?;
    tempfile::tempdir_in(parent)?;
    Ok(())
}

pub(super) fn root() -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    ensure!(exe.file_name().is_some_and(|s| s == "voxel"));
    let root = exe.parent().context("directory")?;
    let home = PathBuf::from(std::env::var_os("HOME").context("home")?).canonicalize()?;
    eligible(root, &home, crate::i18n::VERSION)?;
    Ok(root.to_owned())
}

pub(super) fn extract(input: File, dest: &Path, version: &str) -> Result<()> {
    fs::create_dir(dest)?;
    fs::create_dir(dest.join("docs"))?;
    fs::create_dir(dest.join("licenses"))?;
    let mut decoder = zstd::Decoder::new(input)?;
    decoder.window_log_max(27)?;
    let mut archive = tar::Archive::new(decoder.take(MAX_EXPANDED + 1));
    let mut entries = archive.entries()?.raw(true);
    for file in FILES.lines() {
        let mut entry = entries.next().context("missing file")??;
        ensure!(
            entry.header().entry_type().is_file()
                && entry.path_bytes().as_ref() == format!("Voxel/{file}").as_bytes()
                && entry.link_name_bytes().is_none()
                && entry.size() > 0
                && entry.size() <= MAX_EXPANDED
        );
        let path = dest.join(file);
        let mut writer = File::create_new(&path)?;
        ensure!(io::copy(&mut entry, &mut writer)? == entry.size());
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if file == "voxel" { 0o755 } else { 0o644 }),
        )?;
        writer.sync_all()?;
    }
    ensure!(entries.next().is_none());
    let mut stream = archive.into_inner();
    let mut padding = Vec::new();
    stream.by_ref().take(10241).read_to_end(&mut padding)?;
    ensure!(
        (512..=10240).contains(&padding.len())
            && padding.iter().all(|&b| b == 0)
            && stream.limit() > 0
    );
    layout(dest, version)
}

fn exchange(root: &Path, stage: TempDir, probe: impl FnOnce() -> bool) -> Result<()> {
    let candidate = stage.path().join("Voxel");
    // Preserve portable theme overrides and the log created at every startup.
    // root() has already rejected links, unknown files and writable-by-other trees.
    if root.join("voxel.log").try_exists()? {
        fs::copy(root.join("voxel.log"), candidate.join("voxel.log"))?;
    }
    if root.join("themes").try_exists()? {
        fs::create_dir(candidate.join("themes"))?;
        for entry in fs::read_dir(root.join("themes"))? {
            let entry = entry?;
            ensure!(entry.file_type()?.is_file());
            fs::copy(
                entry.path(),
                candidate.join("themes").join(entry.file_name()),
            )?;
        }
    }
    // Drop must never recursively remove the previous version, even on failure.
    let backup = stage.keep().join("Voxel");
    let swap = || renameat_with(CWD, root, CWD, &backup, RenameFlags::EXCHANGE);
    swap()?;
    if !probe() {
        swap()?;
        anyhow::bail!("probe failed, previous version restored");
    }
    Ok(())
}

pub(super) fn install(stage: TempDir, version: &str) -> Result<()> {
    let root = root()?;
    let candidate = stage.path().join("Voxel");
    layout(&candidate, version)?;
    exchange(&root, stage, || {
        Command::new(root.join("voxel"))
            .arg(format!("--voxel-check={version}"))
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
