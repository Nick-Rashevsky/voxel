use super::Frame;
use crate::i18n::LocalizedError;
use anyhow::{Result, ensure};
use eframe::egui::Color32;

pub(super) const MIB: usize = 1024 * 1024;

pub(super) fn eager_target() -> usize {
    (512 * MIB).min(available_memory().unwrap_or(1024 * MIB) / 2)
}

pub(super) fn cached_eager_target() -> usize {
    // Reserve most of the currently available memory for other studies,
    // reconstruction, and the operating system's filesystem cache.
    available_memory().map_or_else(eager_target, |bytes| bytes / 3)
}

// This never reaches the UI. It restarts eager opening as a metadata-only load.
#[derive(Debug)]
pub(super) struct PageFrames;

impl std::fmt::Display for PageFrames {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("use deferred frame decoding")
    }
}

impl std::error::Error for PageFrames {}

pub(super) fn eager_or_paged<T>(
    eager: impl FnOnce() -> Result<T>,
    paged: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match eager() {
        Err(error) if error.is::<PageFrames>() => paged(),
        result => result,
    }
}

pub(crate) fn available_memory() -> Option<usize> {
    system_memory().1
}

pub(crate) fn system_memory() -> (Option<usize>, Option<usize>) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
            return (None, None);
        };
        let kib = |key| {
            meminfo.lines().find_map(|line| {
                line.strip_prefix(key)?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()?
                    .checked_mul(1024)
            })
        };
        let total = kib("MemTotal:");
        let available = kib("MemAvailable:");
        // Host-wide MemAvailable is not a safe bound inside a memory cgroup.
        let cgroup_value = |file| {
            std::fs::read_to_string(file)
                .ok()?
                .trim()
                .parse::<usize>()
                .ok()
        };
        let limit = cgroup_value("/sys/fs/cgroup/memory.max");
        let used = cgroup_value("/sys/fs/cgroup/memory.current");
        (
            total.map(|total| limit.map_or(total, |limit| total.min(limit))),
            available.map(|available| {
                limit.zip(used).map_or(available, |(limit, used)| {
                    available.min(limit.saturating_sub(used))
                })
            }),
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // The API writes a structure of the size supplied above.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return (None, None);
        }
        (
            usize::try_from(status.ullTotalPhys).ok(),
            usize::try_from(status.ullAvailPhys.min(status.ullAvailPageFile)).ok(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    {
        (None, None)
    }
}

pub(super) struct ImageMemory {
    pub(super) resident: usize,
    pub(super) temporary: usize,
}

impl ImageMemory {
    pub(super) fn estimate(
        [columns, rows, frames]: [usize; 3],
        samples: usize,
        bits: usize,
        encoded: usize,
    ) -> Result<Self> {
        ensure!(
            (1..=usize::from(u16::MAX)).contains(&rows)
                && (1..=usize::from(u16::MAX)).contains(&columns)
                && frames > 0
                && samples > 0
                && bits > 0,
            LocalizedError(
                "Некорректные размеры или параметры пикселей DICOM",
                "Invalid DICOM image dimensions or pixel attributes"
            )
        );
        let frame_pixels = columns.saturating_mul(rows);
        let pixels = frame_pixels.saturating_mul(frames);
        let resident = pixels
            .saturating_mul(size_of::<f32>().max(size_of::<Color32>()))
            .saturating_add(frames.saturating_mul(size_of::<Frame>()));
        let decoded = pixels
            .saturating_mul(samples)
            .saturating_mul(bits.div_ceil(8));
        // One frame may also be copied during display-format conversion.
        let frame_scratch = frame_pixels.saturating_mul(if samples == 1 { 4 } else { 8 });
        let temporary = encoded
            .saturating_add(decoded)
            .saturating_add(frame_scratch);
        Ok(Self {
            resident,
            temporary,
        })
    }

    pub(super) fn peak(&self, used: usize) -> usize {
        used.saturating_add(self.resident)
            .saturating_add(self.temporary)
    }
}
