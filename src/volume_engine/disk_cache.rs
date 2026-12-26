use crate::{
    vault,
    volume::{CachedGeometry, Volume, VoxelPlane},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};
use tempfile::{NamedTempFile, TempDir};
use zeroize::Zeroizing;

const BLOCK: usize = 1024 * 1024;
const MAGIC: &[u8; 8] = b"VXLC0001";
const SESSION: &str = "voxel-session-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DiskSettings {
    pub enabled: bool,
    pub directory: Option<PathBuf>,
    pub max_gib: u32,
}

impl Default for DiskSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: None,
            max_gib: 8,
        }
    }
}

impl DiskSettings {
    pub fn cleanup_abandoned(&self) {
        let Ok(parent) = self.parent() else { return };
        let _ = std::thread::Builder::new()
            .name("voxel-cache-cleanup".into())
            .spawn(move || {
                if parent
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    let _ = cleanup(&parent);
                }
            });
    }

    pub fn parent(&self) -> Result<PathBuf> {
        if let Some(path) = &self.directory {
            ensure!(path.is_absolute(), "Cache directory must be absolute");
            return Ok(path.join("voxel-render-cache-beta-1.1.1"));
        }
        #[cfg(windows)]
        let parent = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let parent = std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Caches"));
        #[cfg(not(any(windows, target_os = "macos")))]
        let parent = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache")));
        Ok(parent
            .filter(|p| p.is_absolute())
            .context("No application cache directory")?
            .join("voxel-dicom-beta-1.1.1")
            .join("voxel-render-cache-beta-1.1.1"))
    }
}

#[derive(Default)]
struct Stats {
    stored: AtomicU64,
    raw: AtomicU64,
    written: AtomicU64,
    read: AtomicU64,
    write_us: AtomicU64,
    read_us: AtomicU64,
    last_restore_us: AtomicU64,
    corrupt: AtomicU64,
    cleaned: AtomicU64,
}

pub(crate) struct Session {
    key: vault::Key,
    directory: TempDir,
    _lease: File,
    max: u64,
    stats: Stats,
}

impl Session {
    pub fn open(config: &DiskSettings) -> Result<Self> {
        ensure!(config.enabled, "Disk cache disabled");
        let parent = config.parent()?;
        ensure!(
            !parent
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink()),
            "Cache directory may not be a symbolic link"
        );
        fs::create_dir_all(&parent)?;
        let cleaned = cleanup(&parent)?;
        let directory = tempfile::Builder::new()
            .prefix(SESSION)
            .tempdir_in(&parent)?;
        // A live owner holds the lock for the entire lifetime of its entries.
        let mut lease = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(directory.path().join("lease"))?;
        fs2::FileExt::try_lock_exclusive(&lease)?;
        lease.write_all(MAGIC)?;
        lease.sync_all()?;
        let key = Zeroizing::new(vault::random()?);
        let stats = Stats::default();
        stats.cleaned.store(cleaned, Relaxed);
        Ok(Self {
            key,
            directory,
            _lease: lease,
            max: u64::from(config.max_gib.clamp(1, 64)) << 30,
            stats,
        })
    }

    pub fn store(self: &Arc<Self>, volume: &Volume, allowed: impl Fn() -> bool) -> Result<Ticket> {
        let start = Instant::now();
        ensure!(allowed(), "Cache migration cancelled");
        let generation = vault::random::<16>()?;
        let mut file = NamedTempFile::new_in(self.directory.path())?;
        file.write_all(MAGIC)?;
        let mut state = Writer {
            cache: self,
            file: &mut file,
            generation,
            index: 0,
            raw: 0,
            authorized: &allowed,
        };
        state.block(&serde_json::to_vec(&volume.cached_geometry())?)?;
        let mut planes = Vec::with_capacity(volume.slices.len());
        for plane in &volume.slices {
            let at = state.file.stream_position()?;
            let first = state.index;
            let mut tags = [0_u8; 10];
            tags[0] = u8::from(plane.hu);
            if let Some([low, high]) = plane.padding {
                tags[1] = 1;
                tags[2..6].copy_from_slice(&low.to_ne_bytes());
                tags[6..10].copy_from_slice(&high.to_ne_bytes());
            }
            state.block(&tags)?;
            for bytes in bytemuck::cast_slice(plane.values.as_ref()).chunks(BLOCK) {
                state.block(bytes)?;
            }
            planes.push(PlaneRecord {
                at,
                first,
                count: state.index - first,
                samples: plane.values.len(),
            });
        }
        let raw = state.raw;
        let stored = file.stream_position()?;
        ensure!(allowed(), "Cache migration cancelled");
        file.as_file().sync_all()?;
        let name: String = generation.iter().map(|n| format!("{n:02x}")).collect();
        let path = self.directory.path().join(format!("{name}.vxc"));
        file.persist_noclobber(&path)?;
        self.stats.stored.fetch_add(stored, Relaxed);
        self.stats.raw.fetch_add(raw, Relaxed);
        self.stats.written.fetch_add(stored, Relaxed);
        self.stats.write_us.fetch_add(micros(start), Relaxed);
        Ok(Ticket(Arc::new(Entry {
            cache: self.clone(),
            path,
            generation,
            planes,
            stored,
            raw,
        })))
    }

    pub fn report(&self) -> serde_json::Value {
        let s = &self.stats;
        let stored = s.stored.load(Relaxed);
        let raw = s.raw.load(Relaxed);
        let elapsed = s.read_us.load(Relaxed);
        let write_us = s.write_us.load(Relaxed);
        serde_json::json!({
            "encrypted": true, "stored_bytes": stored, "uncompressed_bytes": raw,
            "compression_ratio": (stored > 0).then(|| raw as f64 / stored as f64),
            "read_bytes_per_second": (elapsed > 0).then(|| s.read.load(Relaxed) as f64 * 1e6 / elapsed as f64),
            "write_bytes_per_second": (write_us > 0).then(|| s.written.load(Relaxed) as f64 * 1e6 / write_us as f64),
            "read_total_ms": elapsed as f64 / 1000.0,
            "last_restore_ms": (elapsed > 0).then(|| s.last_restore_us.load(Relaxed) as f64 / 1000.0),
            "corrupt_entries": s.corrupt.load(Relaxed), "abandoned_sessions_cleaned": s.cleaned.load(Relaxed),
        })
    }
}

fn cleanup(parent: &Path) -> Result<u64> {
    let mut cleaned = 0;
    for entry in fs::read_dir(parent)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let retired = name
            .strip_prefix("voxel-retired-")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        let session = name
            .strip_prefix(SESSION)
            .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !(retired || session) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let lease = path.join("lease");
        if !lease
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_file())
        {
            // A new directory may be between creation and acquiring its lease.
            continue;
        }
        let mut marker = [0; 8];
        if let Ok(mut lease) = OpenOptions::new().read(true).write(true).open(lease)
            && fs2::FileExt::try_lock_exclusive(&lease).is_ok()
            && lease.read_exact(&mut marker).is_ok()
            && &marker == MAGIC
        {
            // Rename under lock so another opener cannot discover this entry.
            let removed = if retired {
                Some(path)
            } else {
                let isolated = parent.join(format!(
                    "voxel-retired-{:032x}",
                    u128::from_le_bytes(vault::random()?)
                ));
                fs::rename(path, &isolated).ok().map(|()| isolated)
            };
            drop(lease);
            if removed.is_some_and(|p| fs::remove_dir_all(p).is_ok()) {
                cleaned += 1;
            }
        }
    }
    Ok(cleaned)
}

fn micros(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}
fn aad(generation: [u8; 16], index: u64, header: &[u8; 9]) -> [u8; 41] {
    let mut aad = [0; 41];
    aad[..8].copy_from_slice(MAGIC);
    aad[8..24].copy_from_slice(&generation);
    aad[24..32].copy_from_slice(&index.to_le_bytes());
    aad[32..].copy_from_slice(header);
    aad
}

struct Writer<'a> {
    cache: &'a Session,
    file: &'a mut NamedTempFile,
    generation: [u8; 16],
    index: u64,
    raw: u64,
    authorized: &'a dyn Fn() -> bool,
}

impl Writer<'_> {
    fn block(&mut self, input: &[u8]) -> Result<()> {
        ensure!((self.authorized)(), "Cache migration cancelled");
        ensure!(input.len() <= BLOCK, "Cache record too large");
        let compressed = Zeroizing::new(zstd::bulk::compress(input, 1)?);
        let use_compression = compressed.len() < input.len();
        let mut data = Zeroizing::new(if use_compression {
            compressed.to_vec()
        } else {
            input.to_vec()
        });
        let mut header = [0_u8; 9];
        header[0] = u8::from(use_compression);
        header[1..5].copy_from_slice(&(input.len() as u32).to_le_bytes());
        header[5..9].copy_from_slice(&((data.len() + 16) as u32).to_le_bytes());
        let nonce = vault::random::<24>()?;
        vault::seal(
            &self.cache.key,
            &nonce,
            &aad(self.generation, self.index, &header),
            &mut data,
        )?;
        let bytes = (header.len() + nonce.len() + data.len()) as u64;
        let total = self
            .cache
            .stats
            .stored
            .load(Relaxed)
            .saturating_add(self.file.stream_position()?)
            .saturating_add(bytes);
        ensure!(total <= self.cache.max, "Cache quota");
        if self.index % 64 == 0 {
            ensure!(
                fs2::available_space(self.cache.directory.path())? >= bytes,
                "Cache disk full"
            );
        }
        self.file.write_all(&header)?;
        self.file.write_all(&nonce)?;
        self.file.write_all(&data)?;
        self.index += 1;
        self.raw += input.len() as u64;
        Ok(())
    }
}

struct PlaneRecord {
    at: u64,
    first: u64,
    count: u64,
    samples: usize,
}

#[derive(Clone)]
pub(crate) struct Ticket(Arc<Entry>);

struct Entry {
    cache: Arc<Session>,
    path: PathBuf,
    generation: [u8; 16],
    planes: Vec<PlaneRecord>,
    stored: u64,
    raw: u64,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if fs::remove_file(&self.path).is_ok() {
            self.cache.stats.stored.fetch_sub(self.stored, Relaxed);
            self.cache.stats.raw.fetch_sub(self.raw, Relaxed);
        }
    }
}

impl Ticket {
    pub fn stored(&self) -> u64 {
        self.0.stored
    }

    fn read_block(&self, file: &mut File, index: u64) -> Result<Zeroizing<Vec<u8>>> {
        let mut header = [0_u8; 9];
        let mut nonce = [0_u8; 24];
        file.read_exact(&mut header)?;
        file.read_exact(&mut nonce)?;
        let plain = u32::from_le_bytes(header[1..5].try_into()?) as usize;
        let cipher = u32::from_le_bytes(header[5..9].try_into()?) as usize;
        ensure!(
            header[0] <= 1 && plain <= BLOCK && (16..=BLOCK + 16).contains(&cipher),
            "Cache block header"
        );
        let mut data = Zeroizing::new(vec![0; cipher]);
        file.read_exact(&mut data)?;
        vault::unseal(
            &self.0.cache.key,
            &nonce,
            &aad(self.0.generation, index, &header),
            &mut data,
        )?;
        if header[0] == 1 {
            data = Zeroizing::new(zstd::bulk::decompress(&data, plain)?);
        }
        ensure!(data.len() == plain, "Cache block size");
        Ok(data)
    }

    fn load_plane(
        &self,
        file: &mut File,
        record: &PlaneRecord,
        allowed: &impl Fn() -> bool,
    ) -> Result<VoxelPlane> {
        file.seek(SeekFrom::Start(record.at))?;
        let tags = self.read_block(file, record.first)?;
        ensure!(
            tags.len() == 10 && tags[0] <= 1 && tags[1] <= 1,
            "Cache slice metadata"
        );
        let mut values = Vec::new();
        values.try_reserve_exact(record.samples)?;
        for index in record.first + 1..record.first + record.count {
            ensure!(allowed(), "Cache restore cancelled");
            let bytes = self.read_block(file, index)?;
            ensure!(
                bytes.len() % 4 == 0 && values.len() + bytes.len() / 4 <= record.samples,
                "Cache slice size"
            );
            values.extend(
                bytes
                    .chunks_exact(4)
                    .map(|p| f32::from_ne_bytes(p.try_into().expect("f32"))),
            );
        }
        ensure!(values.len() == record.samples, "Incomplete cache slice");
        Ok(VoxelPlane {
            values: values.into(),
            hu: tags[0] != 0,
            padding: (tags[1] == 1).then(|| {
                [
                    f32::from_ne_bytes(tags[2..6].try_into().unwrap()),
                    f32::from_ne_bytes(tags[6..10].try_into().unwrap()),
                ]
            }),
        })
    }

    pub fn restore(&self, allowed: impl Fn() -> bool) -> Result<Volume> {
        let start = Instant::now();
        let restore = || {
            crate::dicom::memory::available_memory()
                .is_none_or(|bytes| bytes as u64 >= self.0.raw.saturating_add(2 * BLOCK as u64))
        };
        ensure!(
            allowed() && restore(),
            "Insufficient RAM or cancelled cache restore"
        );
        let result = (|| {
            let mut file = File::open(&self.0.path)?;
            let mut magic = [0; 8];
            file.read_exact(&mut magic)?;
            ensure!(&magic == MAGIC, "Cache format version");
            let metadata: CachedGeometry = serde_json::from_slice(&self.read_block(&mut file, 0)?)?;
            let mut slices = Vec::with_capacity(self.0.planes.len());
            for record in &self.0.planes {
                slices.push(self.load_plane(&mut file, record, &allowed)?);
            }
            Volume::from_cached_geometry(metadata, slices)
        })();
        if result.is_ok() {
            self.0.cache.stats.read.fetch_add(self.0.stored, Relaxed);
            let elapsed = micros(start);
            self.0.cache.stats.read_us.fetch_add(elapsed, Relaxed);
            self.0.cache.stats.last_restore_us.store(elapsed, Relaxed);
        } else if allowed() {
            self.0.cache.stats.corrupt.fetch_add(1, Relaxed);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Geometry;
    use glam::Vec3;

    fn fixture() -> Volume {
        let planes = (0..3)
            .map(|z| VoxelPlane {
                values: (0..20)
                    .map(|i| (z * 20 + i) as f32 * -14.125)
                    .collect::<Vec<_>>()
                    .into(),
                hu: true,
                padding: Some([-14.125; 2]),
            })
            .collect();
        Volume::from_ordered_slices(
            [5, 4],
            Geometry {
                origin: Vec3::new(0.5, -1.25, 9.0),
                row: Vec3::Y,
                column: Vec3::X,
                spacing: [0.7, 1.3],
            },
            Vec3::new(0.125, 0.0, 2.0),
            planes,
            -1000.0,
            900.0,
        )
    }

    fn session(path: &Path) -> Arc<Session> {
        Arc::new(
            Session::open(&DiskSettings {
                directory: Some(path.to_owned()),
                ..Default::default()
            })
            .unwrap(),
        )
    }

    #[test]
    fn encrypted_roundtrip_preserves_scalar_bits_affine_and_partial_plane() {
        let path = tempfile::tempdir().unwrap();
        let cache = session(path.path());
        let volume = fixture();
        let stored = cache.store(&volume, || true).unwrap();
        let bytes = fs::read(&stored.0.path).unwrap();
        assert!(
            !bytes
                .windows(80)
                .any(|p| p == bytemuck::cast_slice::<f32, u8>(volume.slices[0].values.as_ref()))
        );
        let mut file = File::open(&stored.0.path).unwrap();
        let plane = stored
            .load_plane(&mut file, &stored.0.planes[1], &|| true)
            .unwrap();
        assert_eq!(plane.values, volume.slices[1].values);
        let restored = stored.restore(|| true).unwrap();
        assert_eq!(restored.voxel_affine(), volume.voxel_affine());
        for (a, b) in restored.slices.iter().zip(volume.slices) {
            assert_eq!(a.padding, b.padding);
            assert_eq!(a.hu, b.hu);
            assert_eq!(
                bytemuck::cast_slice::<f32, u8>(&a.values),
                bytemuck::cast_slice::<f32, u8>(&b.values)
            );
        }
        let other = session(path.path());
        assert_ne!(*other.key, *cache.key);
        let name = stored.0.path.clone();
        drop(stored);
        assert!(!name.exists());
        assert_eq!(cache.stats.stored.load(Relaxed), 0);
    }

    #[test]
    fn cleanup_preserves_active_sessions_and_unrecognized_directories() {
        let path = tempfile::tempdir().unwrap();
        let active = session(path.path());
        let parent = active.directory.path().parent().unwrap();
        let orphan = parent.join("voxel-session-orphan");
        let unrelated = parent.join("voxel-session-others");
        fs::create_dir(&orphan).unwrap();
        fs::create_dir(&unrelated).unwrap();
        fs::write(orphan.join("lease"), MAGIC).unwrap();
        fs::write(unrelated.join("lease"), b"unrelated").unwrap();
        assert_eq!(cleanup(parent).unwrap(), 1);
        assert!(active.directory.path().is_dir() && unrelated.is_dir());
        assert!(!orphan.exists());
    }

    #[test]
    fn corruption_cancellation_capacity_and_unavailable_path_do_not_publish() {
        let path = tempfile::tempdir().unwrap();
        let mut cache = session(path.path());
        let volume = fixture();
        let ticket = cache.store(&volume, || true).unwrap();
        assert!(ticket.restore(|| false).is_err());
        let mut data = fs::read(&ticket.0.path).unwrap();
        *data.last_mut().unwrap() ^= 8;
        fs::write(&ticket.0.path, data).unwrap();
        assert!(ticket.restore(|| true).is_err());
        assert_eq!(cache.stats.corrupt.load(Relaxed), 1);
        drop(ticket);
        let calls = std::cell::Cell::new(0);
        assert!(
            cache
                .store(&volume, || {
                    calls.set(calls.get() + 1);
                    calls.get() < 4
                })
                .is_err()
        );
        assert_eq!(cache.stats.stored.load(Relaxed), 0);
        Arc::get_mut(&mut cache).unwrap().max = 32;
        assert!(cache.store(&volume, || true).is_err());
        let bad = path.path().join("not-a-directory");
        fs::write(&bad, vec![1]).unwrap();
        assert!(
            Session::open(&DiskSettings {
                directory: Some(bad),
                ..Default::default()
            })
            .is_err()
        );
        assert_eq!(fs::read_dir(cache.directory.path()).unwrap().count(), 1);
    }
}
