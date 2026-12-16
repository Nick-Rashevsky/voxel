use crate::i18n::tr;
use std::path::PathBuf;

pub struct Disk {
    pub label: String,
    pub path: PathBuf,
}

#[cfg(windows)]
pub fn local_disks() -> Vec<Disk> {
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives},
        System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    };
    // The drive mask is process-local, and GetDriveTypeW only reads the terminated root path.
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = b'A' + i;
            let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
            let kind = match unsafe { GetDriveTypeW(root.as_ptr()) } {
                DRIVE_FIXED => tr("Локальный диск", "Local drive"),
                DRIVE_REMOVABLE => tr("Съёмный диск", "Removable drive"),
                DRIVE_CDROM => "CD/DVD",
                DRIVE_RAMDISK => tr("Диск в памяти", "RAM disk"),
                _ => return None,
            };
            let name = format!("{}:\\", char::from(letter));
            Some(Disk {
                label: format!("{name}  {kind}"),
                path: name.into(),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub fn local_disks() -> Vec<Disk> {
    use std::os::unix::ffi::OsStrExt;

    let mut disks = vec![Disk {
        label: tr("Корневая папка /", "Root folder /").into(),
        path: "/".into(),
    }];
    let Ok(mounts) = std::fs::read("/proc/self/mountinfo") else {
        return disks;
    };
    for line in mounts.split(|&c| c == b'\n') {
        let mut fields = line.split(|&c| c == b' ');
        let Some(path) = fields.nth(4) else {
            continue;
        };
        let Some(_) = fields.find(|&field| field == b"-") else {
            continue;
        };
        let Some(source) = fields.nth(1) else {
            continue;
        };
        let path = decode_mount(path);
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&path));
        if !source.starts_with(b"/dev/")
            && !path.starts_with("/media")
            && !path.starts_with("/run/media")
        {
            continue;
        }
        if path.starts_with("/dev")
            || path.starts_with("/sys")
            || path.starts_with("/proc")
            || !path.is_dir()
            || disks.iter().any(|disk| disk.path == path)
        {
            continue;
        }
        let label = path.to_string_lossy().into_owned();
        disks.push(Disk { label, path });
    }
    disks.sort_by(|a, b| a.path.cmp(&b.path));
    disks
}

#[cfg(target_os = "linux")]
fn decode_mount(mut value: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(value.len());
    while let Some((&first, tail)) = value.split_first() {
        if first == b'\\' {
            if let [b'0'..=b'3', b'0'..=b'7', b'0'..=b'7', ..] = tail {
                decoded.push((tail[0] - b'0') * 64 + (tail[1] - b'0') * 8 + tail[2] - b'0');
                value = &tail[3..];
                continue;
            }
        }
        decoded.push(first);
        value = tail;
    }
    decoded
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn local_disks() -> Vec<Disk> {
    vec![Disk {
        label: tr("Корневая папка /", "Root folder /").into(),
        path: "/".into(),
    }]
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn decodes_mounts_with_spaces_and_backslashes() {
        assert_eq!(
            super::decode_mount(br"/media/CT\040archive/USB\1341"),
            b"/media/CT archive/USB\\1"
        );
    }
}
