use super::format::{self, BLOCK, Header, INDEX_LIMIT, Key, Keys, Kind, PAGE, Pointer, START};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub study: String,
    pub series: String,
    pub sop: String,
    pub patient_name: String,
    pub patient_id: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub time: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub birth_date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sex: String,
    pub description: String,
    pub series_description: String,
    pub modality: String,
    pub compressed_pixels: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Instance {
    pub metadata: Metadata,
    pub bytes: u64,
    pub stored: u64,
    hash: [u8; 32],
    blocks: Vec<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Index {
    pub compression: i32,
    pub instances: BTreeMap<String, Instance>,
    pub series: BTreeMap<String, SeriesStatus>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SeriesStatus {
    pub imported: String,
    pub expected: Option<u64>,
    // Confirmed by the server's successful retrieval at study or series level.
    pub complete: bool,
    // A server may report a successful transfer with an unknown instance count.
    pub remote: bool,
    #[serde(default,skip_serializing_if="Option::is_none")]
    measurements: Option<([u8;32], Vec<u8>)>,
}

impl Index {
    fn new(compression: i32) -> Self {
        Self {
            compression,
            instances: BTreeMap::new(),
            series: BTreeMap::new(),
        }
    }

    fn sound(&self, pointer: Pointer) -> bool {
        (1..=9).contains(&self.compression)
            && self.instances.iter().all(|(sop, item)| {
                sop == &item.metadata.sop
                    && item.bytes > 0
                    && item.stored > 0
                    && self.series.contains_key(&item.metadata.series)
                    && item.blocks.len() as u64 == item.bytes.div_ceil(BLOCK as u64)
                    && item.blocks.windows(2).all(|pair| pair[0] < pair[1])
                    && item
                        .blocks
                        .iter()
                        .all(|&offset| (START..pointer.index).contains(&offset))
            })
    }
}

#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub items: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Relaxed), "Vault operation cancelled");
        Ok(())
    }
}

/// A positional storage backend. Publication requires durable, ordered syncs.
trait Storage: Read + Write + Seek + Send {
    fn sync(&mut self) -> io::Result<()>;
    fn resize(&mut self, length: u64) -> io::Result<()>;
}

impl Storage for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }

    fn resize(&mut self, length: u64) -> io::Result<()> {
        self.set_len(length)
    }
}

pub struct Vault {
    pub path: PathBuf,
    pub index: Index,
    pub recovered: bool,
    pub physical: u64,
    file: Box<dyn Storage>,
    header: Header,
    master: Key,
    keys: Keys,
    pointer: Option<Pointer>,
    needs_reopen: bool,
}

fn take_lock(file: &File) -> Result<()> {
    fs2::FileExt::try_lock_exclusive(file).context("Vault is in use by another process")
}

fn parent_sync(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path.parent().context("Vault parent directory")?)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn check_level(level: i32) -> Result<()> {
    ensure!((1..=9).contains(&level), "VXL compression must be 1–9");
    Ok(())
}

impl Vault {
    fn blank(
        path: PathBuf,
        file: File,
        header: Header,
        master: Key,
        compression: i32,
    ) -> Result<Self> {
        let keys = Keys::derive(&master, &header.uuid)?;
        let mut vault = Self {
            path,
            index: Index::new(compression),
            recovered: false,
            physical: START,
            file: Box::new(file),
            header,
            master,
            keys,
            pointer: None,
            needs_reopen: false,
        };
        vault.file.resize(START)?;
        vault.header.write(&mut *vault.file)?;
        Ok(vault)
    }

    pub fn create(path: &Path, password: &[u8], level: i32) -> Result<Self> {
        check_level(level)?;
        ensure!(!password.is_empty(), "A vault password is required");
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent
            .canonicalize()?
            .join(path.file_name().context("Vault file name")?);
        ensure!(!path.exists(), "A file already exists at the vault path");
        let temp = NamedTempFile::new_in(path.parent().unwrap())?;
        let file = temp.reopen()?;
        take_lock(&file)?;
        let mut master = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *master)
            .map_err(|error| anyhow::anyhow!("Random generator: {error}"))?;
        let mut uuid = format::random::<16>()?;
        uuid[6] = (uuid[6] & 15) | 64;
        uuid[8] = (uuid[8] & 63) | 128;
        let header = Header::new(uuid, 1, 0, &master, password)?;
        let mut vault = Self::blank(path.clone(), file, header, master, level)?;
        vault.publish(Index::new(level), 1)?;
        temp.persist_noclobber(&path)?;
        parent_sync(&path)?;
        Ok(vault)
    }

    pub fn open(path: &Path, password: &[u8]) -> Result<Self> {
        let path = path.canonicalize()?;
        let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
        take_lock(&file)?;
        // A waiter may have opened the old inode just before compaction replaced it.
        ensure!(
            same_file::Handle::from_file(file.try_clone()?)?
                == same_file::Handle::from_path(&path)?,
            "The vault was replaced. Reopen it."
        );
        let physical = file.metadata()?.len();
        ensure!(physical >= START, "Incomplete VXL superblock");
        let header = (0..2)
            .filter_map(|slot| Header::read(&mut file, slot).ok())
            .max_by_key(|header| header.generation)
            .context("Unreadable VXL header")?;
        let master = header.unlock(password)?;
        let keys = Keys::derive(&master, &header.uuid)?;
        let mut pointers: Vec<_> = (0..2)
            .filter_map(|slot| Pointer::read(&mut file, &keys, &header.uuid, slot).ok())
            .collect();
        pointers.sort_by_key(|pointer| std::cmp::Reverse(pointer.generation));
        for (position, pointer) in pointers.into_iter().enumerate() {
            if pointer.generation == 0
                || pointer.end > physical
                || pointer.plain > INDEX_LIMIT as u64
            {
                continue;
            }
            let Ok((bytes, end)) = format::read(
                &mut file,
                &keys,
                &header.uuid,
                Kind::Index,
                pointer.index,
                pointer.end,
            ) else {
                continue;
            };
            if end != pointer.end || bytes.len() as u64 != pointer.plain {
                continue;
            }
            let Ok(index) = serde_json::from_slice::<Index>(&bytes) else {
                continue;
            };
            if index.sound(pointer) {
                return Ok(Self {
                    path,
                    index,
                    recovered: position != 0 || pointer.end != physical,
                    physical,
                    file: Box::new(file),
                    header,
                    master,
                    keys,
                    pointer: Some(pointer),
                    needs_reopen: false,
                });
            }
        }
        bail!("No authenticated VXL catalog could be recovered")
    }

    fn begin(&mut self) -> Result<u64> {
        ensure!(!self.needs_reopen, "Reopen the vault before making changes");
        let end = self.pointer.map_or(START, |pointer| pointer.end);
        self.file.resize(end)?;
        self.physical = end;
        Ok(end)
    }

    fn next(&self) -> Result<u64> {
        self.pointer
            .map_or(0, |p| p.generation)
            .checked_add(1)
            .context("VXL generation overflow")
    }

    fn publish(&mut self, index: Index, generation: u64) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(&index)?);
        let at = format::append(
            &mut *self.file,
            &self.keys,
            &self.header.uuid,
            Kind::Index,
            &bytes,
            index.compression,
        )?;
        let end = self.file.stream_position()?;
        let pointer = Pointer {
            slot: self.pointer.map_or(0, |p| 1 - p.slot),
            generation,
            index: at,
            end,
            plain: bytes.len() as u64,
        };
        self.file.sync()?;
        self.needs_reopen = true;
        pointer.write(&mut *self.file, &self.keys, &self.header.uuid)?;
        self.file.sync()?;
        self.pointer = Some(pointer);
        self.index = index;
        self.physical = end;
        self.needs_reopen = false;
        self.recovered = false;
        Ok(())
    }

    /// Changes preceding the publication point are invisible to both readers and reopen.
    pub fn transaction<T>(
        &mut self,
        progress: &Progress,
        perform: impl FnOnce(&mut Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let start = self.begin()?;
        let mut index = self.index.clone();
        let mut txn = Transaction {
            vault: self,
            index: &mut index,
            progress,
            changed: false,
        };
        let result = perform(&mut txn);
        let dirty = txn.changed;
        let result = result.and_then(|value| {
            progress.check()?;
            if dirty {
                self.publish(index, self.next()?)?;
            }
            Ok(value)
        });
        if !self.needs_reopen && (result.is_err() || !dirty) {
            self.file.resize(start)?;
        }
        Ok(result?)
    }

    // Bind annotations to the exact set of source instances, not just
    // the series UID. A partial import must not shift a saved slice index.
    pub(crate) fn measures(&self,series:&str)->Option<([u8;32],&[u8])>{
        let state=self.index.series.get(series)?;
        let mut digest=Sha256::new();
        for entry in self.index.instances.values().filter(|v|v.metadata.series==series){
            digest.update(entry.hash);
        }
        let id:[u8;32]=digest.finalize().into();
        let data=match &state.measurements {
            Some((bound,data)) if *bound==id=>data.as_slice(),
            Some(_)=>return None,
            None=>b"[]",
        };
        Some((id,data))
    }

    pub(crate) fn save_measures(&mut self,series:&str,id:[u8;32],data:Vec<u8>)->Result<()> {
        ensure!(self.measures(series).is_some_and(|(current,_)|current==id),"Series changed");
        ensure!(data.len()<=8*1024*1024,"Annotation limit exceeded");
        self.transaction(&Progress::default(),|txn|{
            let state=txn.index.series.get_mut(series).context("Unknown series")?;
            state.measurements=Some((id,data));
            txn.changed=true;
            Ok(())
        })
    }

    pub fn set_compression(&mut self, level: i32, progress: &Progress) -> Result<()> {
        check_level(level)?;
        self.transaction(progress, |txn| {
            txn.changed = txn.index.compression != level;
            txn.index.compression = level;
            Ok(())
        })
    }

    pub fn remove_study(&mut self, study: &str, progress: &Progress) -> Result<()> {
        self.transaction(progress, |txn| {
            let before = txn.index.instances.len();
            txn.index
                .instances
                .retain(|_, entry| entry.metadata.study != study);
            let present: std::collections::BTreeSet<_> = txn
                .index
                .instances
                .values()
                .map(|entry| entry.metadata.series.as_str())
                .collect();
            txn.index
                .series
                .retain(|series, _| present.contains(series.as_str()));
            txn.changed = txn.index.instances.len() != before;
            Ok(())
        })
    }

    pub fn change_password(&mut self, current: &[u8], password: &[u8]) -> Result<()> {
        ensure!(
            !self.needs_reopen && !password.is_empty(),
            "Vault must be writable and a new password supplied"
        );
        ensure!(
            self.header.unlock(current)?[..] == self.master[..],
            "Wrong current password"
        );
        let generation = self
            .header
            .generation
            .checked_add(1)
            .context("VXL password generation overflow")?;
        let next = Header::new(
            self.header.uuid,
            generation,
            1 - self.header.slot,
            &self.master,
            password,
        )?;
        self.needs_reopen = true;
        next.write(&mut *self.file)?;
        self.file.sync()?;
        let old = self.header.slot;
        self.header = next;
        format::write_at(&mut *self.file, PAGE * u64::from(old), &[0; PAGE as usize])?;
        self.file.sync()?;
        self.needs_reopen = false;
        Ok(())
    }

    pub fn open_instance(&mut self, sop: &str) -> Result<InstanceReader<'_>> {
        let item = self
            .index
            .instances
            .get(sop)
            .context("Instance is not in this vault")?;
        Ok(InstanceReader {
            file: &mut *self.file,
            keys: &self.keys,
            uuid: &self.header.uuid,
            item,
            limit: self.pointer.context("Missing VXL catalog")?.index,
            block: 0,
            cursor: 0,
            consumed: 0,
            buffer: Zeroizing::new(Vec::new()),
            hash: Some(Sha256::new()),
        })
    }

    pub fn verify(&mut self, progress: &Progress) -> Result<()> {
        let pointer = self.pointer.context("Missing committed catalog")?;
        let envelope = Header::read(&mut *self.file, self.header.slot)?;
        ensure!(
            envelope.uuid == self.header.uuid && envelope.generation == self.header.generation,
            "VXL key envelope changed"
        );
        ensure!(
            Pointer::read(&mut *self.file, &self.keys, &self.header.uuid, pointer.slot)? == pointer,
            "VXL catalog pointer changed"
        );
        let (catalog, end) = format::read(
            &mut *self.file,
            &self.keys,
            &self.header.uuid,
            Kind::Index,
            pointer.index,
            pointer.end,
        )?;
        ensure!(
            end == pointer.end && catalog.len() as u64 == pointer.plain,
            "VXL catalog length mismatch"
        );
        drop(catalog);
        let ids: Vec<_> = self.index.instances.keys().cloned().collect();
        progress.total.store(
            self.index.instances.values().map(|i| i.bytes).sum(),
            Relaxed,
        );
        let mut broken = 0u64;
        for id in ids {
            progress.check()?;
            let mut stream = self.open_instance(&id)?;
            if stream.drain(progress).is_err() {
                progress.check()?;
                broken += 1;
            }
            progress.items.fetch_add(1, Relaxed);
        }
        ensure!(
            broken == 0,
            "Vault verification failed for {broken} instance(s)"
        );
        Ok(())
    }

    pub fn compact(&mut self, progress: &Progress) -> Result<()> {
        ensure!(!self.needs_reopen, "Reopen the vault before making changes");
        let temp = NamedTempFile::new_in(self.path.parent().context("Vault parent directory")?)?;
        let file = temp.reopen()?;
        take_lock(&file)?;
        let mut destination = Self::blank(
            self.path.clone(),
            file,
            self.header.clone(),
            self.master.clone(),
            self.index.compression,
        )?;
        let ids = self.index.instances.keys().cloned().collect::<Vec<_>>();
        let level = self.index.compression;
        let mut index = Index::new(level);
        index.series = self.index.series.clone();
        progress.total.store(
            self.index
                .instances
                .values()
                .map(|i| i.bytes)
                .sum::<u64>()
                .saturating_mul(2),
            Relaxed,
        );
        for id in ids {
            let metadata = self.index.instances[&id].metadata.clone();
            let mut original = self.open_instance(&id)?;
            let copy = destination.append_instance(metadata, &mut original, level, progress)?;
            index.instances.insert(id, copy);
        }
        destination.publish(index, self.next()?)?;
        // Re-read the written catalog from disk before committing the replacement.
        let pointer = destination.pointer.context("Missing compacted index")?;
        let (bytes, end) = format::read(
            &mut *destination.file,
            &destination.keys,
            &destination.header.uuid,
            Kind::Index,
            pointer.index,
            pointer.end,
        )?;
        ensure!(
            end == pointer.end && bytes.len() as u64 == pointer.plain,
            "Compacted index length mismatch"
        );
        destination.index = serde_json::from_slice(&bytes)?;
        ensure!(
            destination.index.sound(pointer),
            "Invalid compacted catalog"
        );
        // Forward cancellation and progress during both the copy and verification phases.
        destination.verify_with(progress)?;
        progress.check()?;
        let _persisted = temp.persist(&self.path)?;
        *self = destination;
        parent_sync(&self.path)?;
        Ok(())
    }

    fn verify_with(&mut self, progress: &Progress) -> Result<()> {
        let ids = self.index.instances.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            self.open_instance(&id)?.drain(progress)?;
        }
        Ok(())
    }

    fn append_instance(
        &mut self,
        metadata: Metadata,
        reader: &mut impl Read,
        level: i32,
        progress: &Progress,
    ) -> Result<Instance> {
        let start = self.file.seek(SeekFrom::End(0))?;
        let mut buffer = Zeroizing::new(vec![0; BLOCK]);
        let mut hash = Sha256::new();
        let mut blocks = Vec::new();
        let mut bytes = 0u64;
        loop {
            progress.check()?;
            let mut used = 0;
            while used < buffer.len() {
                let read = reader.read(&mut buffer[used..])?;
                if read == 0 {
                    break;
                }
                used += read;
            }
            if used == 0 {
                break;
            }
            hash.update(&buffer[..used]);
            let sample = &buffer[used - used.min(64 * 1024)..used];
            let compress = !metadata.compressed_pixels
                || sample.len() < 4096
                || Zeroizing::new(zstd::bulk::compress(sample, 1)?).len() < sample.len() * 98 / 100;
            blocks.push(format::append(
                &mut *self.file,
                &self.keys,
                &self.header.uuid,
                Kind::Data,
                &buffer[..used],
                if compress { level } else { 0 },
            )?);
            bytes = bytes
                .checked_add(used as u64)
                .context("DICOM length overflow")?;
            progress.bytes.fetch_add(used as u64, Relaxed);
        }
        ensure!(bytes > 0, "Empty DICOM object");
        Ok(Instance {
            metadata,
            bytes,
            stored: self.file.stream_position()? - start,
            hash: hash.finalize().into(),
            blocks,
        })
    }
}

pub struct Transaction<'a> {
    vault: &'a mut Vault,
    index: &'a mut Index,
    progress: &'a Progress,
    changed: bool,
}

impl Transaction<'_> {
    pub fn add(&mut self, metadata: Metadata, mut reader: impl Read) -> Result<bool> {
        self.progress.check()?;
        if let Some(existing) = self.index.instances.get(&metadata.sop) {
            let mut hash = Sha256::new();
            let mut bytes = 0u64;
            let mut buffer = Zeroizing::new(vec![0; BLOCK]);
            loop {
                self.progress.check()?;
                let used = reader.read(&mut buffer)?;
                if used == 0 {
                    break;
                }
                hash.update(&buffer[..used]);
                bytes = bytes
                    .checked_add(used as u64)
                    .context("DICOM length overflow")?;
                self.progress.bytes.fetch_add(used as u64, Relaxed);
            }
            let digest: [u8; 32] = hash.finalize().into();
            ensure!(
                bytes == existing.bytes && digest == existing.hash,
                "SOP Instance UID collision: an object with this UID has different bytes"
            );
            let mut stored = self.vault.open_instance(&metadata.sop).ok();
            if let Some(stored) = &mut stored {
                // Refuse to report a duplicate if the only published copy is corrupt.
                stored.drain_cancel(self.progress)?;
            }
            return Ok(false);
        }
        let sop = metadata.sop.clone();
        let series = metadata.series.clone();
        let instance = self.vault.append_instance(
            metadata,
            &mut reader,
            self.index.compression,
            self.progress,
        )?;
        self.index
            .series
            .entry(series)
            .or_insert_with(|| SeriesStatus {
                imported: chrono::Utc::now().to_rfc3339(),
                ..Default::default()
            });
        self.index.instances.insert(sop, instance);
        self.changed = true;
        Ok(true)
    }

    pub fn mark_remote(&mut self, series: &str, expected: Option<u64>, complete: bool) {
        if let Some(status) = self.index.series.get_mut(series) {
            let new_expected = expected.or(status.expected);
            let new_complete = complete || status.complete;
            self.changed |= !status.remote
                || status.expected != new_expected
                || status.complete != new_complete;
            status.remote = true;
            status.expected = new_expected;
            status.complete = new_complete;
        }
    }
}

pub struct InstanceReader<'a> {
    file: &'a mut dyn Storage,
    keys: &'a Keys,
    uuid: &'a [u8; 16],
    item: &'a Instance,
    limit: u64,
    block: usize,
    cursor: usize,
    consumed: u64,
    buffer: Zeroizing<Vec<u8>>,
    hash: Option<Sha256>,
}

impl InstanceReader<'_> {
    pub fn drain(&mut self, progress: &Progress) -> Result<()> {
        let mut buffer = Zeroizing::new(vec![0; 64 * 1024]);
        loop {
            progress.check()?;
            let n = self.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            progress.bytes.fetch_add(n as u64, Relaxed);
        }
    }

    pub fn drain_cancel(&mut self, progress: &Progress) -> Result<()> {
        let mut buffer = Zeroizing::new(vec![0; 64 * 1024]);
        loop {
            progress.check()?;
            if self.read(&mut buffer)? == 0 {
                return Ok(());
            }
        }
    }

    fn advance(&mut self) -> Result<bool> {
        let Some(&offset) = self.item.blocks.get(self.block) else {
            if let Some(hash) = self.hash.take() {
                let digest: [u8; 32] = hash.finalize().into();
                ensure!(
                    self.consumed == self.item.bytes && self.item.hash == digest,
                    "VXL instance hash mismatch"
                );
            }
            return Ok(false);
        };
        let (buffer, _) = format::read(
            self.file,
            self.keys,
            self.uuid,
            Kind::Data,
            offset,
            self.limit,
        )?;
        ensure!(
            buffer.len() as u64 == (self.item.bytes - self.consumed).min(BLOCK as u64),
            "VXL instance block length mismatch"
        );
        self.hash
            .as_mut()
            .context("Missing VXL hash state")?
            .update(&buffer);
        self.buffer = buffer;
        self.block += 1;
        self.cursor = 0;
        Ok(true)
    }
}

impl Read for InstanceReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty()
            || (self.cursor == self.buffer.len() && !self.advance().map_err(io::Error::other)?)
        {
            return Ok(0);
        }
        let n = out.len().min(self.buffer.len() - self.cursor);
        out[..n].copy_from_slice(&self.buffer[self.cursor..self.cursor + n]);
        self.cursor += n;
        self.consumed += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(sop: &str, study: &str) -> Metadata {
        Metadata {
            study: study.into(),
            series: format!("{study}.1"),
            sop: sop.into(),
            patient_name: "Synthetic^VaultQA".into(),
            patient_id: "SYNTHETIC-PRIVATE-ID".into(),
            date: "20261123".into(),
            time: String::new(),
            area: String::new(),
            birth_date: String::new(),
            sex: String::new(),
            description: "Synthetic scan".into(),
            series_description: "Axial".into(),
            modality: "CT".into(),
            compressed_pixels: false,
        }
    }

    fn add(vault: &mut Vault, id: &str, data: &[u8]) -> Result<bool> {
        vault.transaction(&Progress::default(), |txn| {
            txn.add(metadata(id, "1.2.3"), data)
        })
    }

    fn read(vault: &mut Vault, sop: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        vault
            .open_instance(sop)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    #[test]
    fn encrypted_measurements_follow_compaction_and_reject_shifted_series(){
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("test.vxl");
        let p=Progress::default();
        let mut vault=Vault::create(&path,b"fixture",3).unwrap();
        add(&mut vault,"1.2.31",b"fixture").unwrap();
        let id=vault.measures("1.2.3.1").unwrap().0;
        let bytes=b"SYNTHETIC_ANNOTATION";
        vault.save_measures("1.2.3.1",id,bytes.to_vec()).unwrap();
        vault.compact(&p).unwrap();
        drop(vault);
        assert!(!std::fs::read(&path).unwrap().windows(bytes.len()).any(|x|x==bytes));
        let mut vault=Vault::open(&path,b"fixture").unwrap();
        assert_eq!(vault.measures("1.2.3.1").unwrap().1,bytes);
        add(&mut vault,"1.2.32",b"extra").unwrap();
        assert!(vault.measures("1.2.3.1").is_none());
        assert!(vault.save_measures("1.2.3.1",id,bytes.to_vec()).is_err());
    }

    #[test]
    fn vault_round_trip_dedup_delete_compact_and_rewrap() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("qa.vxl");
        let p = Progress::default();
        let mut vault = Vault::create(&path, b"first secret", 3).unwrap();
        assert!(Vault::create(&path, b"other secret", 3).is_err());
        assert!(Vault::open(&path, b"first secret").is_err());
        let bytes = b"DICM/SYNTHETIC-PRIVATE-ID".repeat(BLOCK / 7);
        assert!(add(&mut vault, "1.2.31", &bytes).unwrap());
        assert!(!add(&mut vault, "1.2.31", &bytes).unwrap());
        assert!(add(&mut vault, "1.2.31", b"modified").is_err());
        vault
            .transaction(&p, |txn| {
                txn.add(metadata("1.2.32", "1.2.4"), &b"test bytes"[..])
            })
            .unwrap();
        assert_eq!(read(&mut vault, "1.2.31"), bytes);
        let file = std::fs::read(&path).unwrap();
        assert!(
            !file
                .windows(b"SYNTHETIC-PRIVATE-ID".len())
                .any(|x| x == b"SYNTHETIC-PRIVATE-ID")
        );
        assert!(!file.windows(4).any(|x| x == b"DICM"));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
        drop(vault);
        assert!(Vault::open(&path, b"wrong").is_err());
        let mut vault = Vault::open(&path, b"first secret").unwrap();
        let data_range = START as usize..file.len();
        assert!(vault.change_password(b"wrong", b"second secret").is_err());
        vault
            .change_password(b"first secret", b"second secret")
            .unwrap();
        assert_eq!(
            file[data_range.clone()],
            std::fs::read(&path).unwrap()[data_range]
        );
        vault.verify(&p).unwrap();
        vault.remove_study("1.2.3", &p).unwrap();
        assert!(vault.open_instance("1.2.31").is_err());
        let before = vault.physical;
        vault.compact(&p).unwrap();
        assert!(vault.physical < before);
        drop(vault);
        assert!(Vault::open(&path, b"first secret").is_err());
        let mut vault = Vault::open(&path, b"second secret").unwrap();
        assert_eq!(read(&mut vault, "1.2.32"), b"test bytes");
        assert!(vault.open_instance("1.2.31").is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    fn flip(path: &Path, offset: u64) {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut byte = [0];
        format::read_at(&mut file, offset, &mut byte).unwrap();
        byte[0] ^= 1;
        format::write_at(&mut file, offset, &byte).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn authenticated_records_ignore_torn_tail_and_recover_previous_catalog() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("qa.vxl");
        let mut vault = Vault::create(&path, b"secret", 1).unwrap();
        add(&mut vault, "1.2.31", b"durable").unwrap();
        add(&mut vault, "1.2.32", b"last").unwrap();
        let bad_block = vault.index.instances["1.2.32"].blocks[0];
        let catalog = vault.pointer.unwrap().index;
        drop(vault);
        flip(&path, bad_block + 44);
        let mut vault = Vault::open(&path, b"secret").unwrap();
        assert_eq!(read(&mut vault, "1.2.31"), b"durable");
        assert!(vault.verify(&Progress::default()).is_err());
        assert!(
            vault
                .open_instance("1.2.32")
                .unwrap()
                .read(&mut [0])
                .is_err()
        );
        drop(vault);
        flip(&path, catalog + 44);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"torn ciphertext")
            .unwrap();
        let mut vault = Vault::open(&path, b"secret").unwrap();
        assert!(vault.recovered);
        assert_eq!(read(&mut vault, "1.2.31"), b"durable");
        assert!(vault.open_instance("1.2.32").is_err());
        add(&mut vault, "1.2.33", b"replacement").unwrap();
        drop(vault);
        let mut vault = Vault::open(&path, b"secret").unwrap();
        assert_eq!(read(&mut vault, "1.2.33"), b"replacement");
    }

    #[test]
    fn malformed_header_and_corrupted_pointer_are_rejected_or_recovered() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("qa.vxl");
        let mut vault = Vault::create(&path, b"secret", 3).unwrap();
        add(&mut vault, "1.2.31", b"durable").unwrap();
        add(&mut vault, "1.2.32", b"last").unwrap();
        let pointer = vault.pointer.unwrap();
        drop(vault);
        flip(&path, PAGE * (2 + u64::from(pointer.slot)) + 27);
        let vault = Vault::open(&path, b"secret").unwrap();
        assert!(vault.recovered);
        assert_eq!(vault.index.instances.len(), 1);
        drop(vault);
        flip(&path, 40);
        assert!(Vault::open(&path, b"secret").is_err());
    }

    struct Fault {
        file: File,
        remaining: usize,
    }
    impl Read for Fault {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.file.read(out)
        }
    }
    impl Seek for Fault {
        fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
            self.file.seek(at)
        }
    }
    impl Write for Fault {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::Error::from_raw_os_error(28));
            }
            let n = self.file.write(&input[..input.len().min(self.remaining)])?;
            self.remaining -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }
    impl Storage for Fault {
        fn sync(&mut self) -> io::Result<()> {
            self.file.sync_all()
        }
        fn resize(&mut self, length: u64) -> io::Result<()> {
            self.file.set_len(length)
        }
    }

    #[test]
    fn cancellation_and_short_enospc_write_leave_last_commit_intact() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("qa.vxl");
        let mut vault = Vault::create(&path, b"secret", 3).unwrap();
        add(&mut vault, "1.2.31", b"durable").unwrap();
        let progress = Progress::default();
        let attempt = vault.transaction(&progress, |txn| {
            txn.add(metadata("1.2.32", "1.2.3"), &b"cancelled"[..])?;
            progress.cancel.store(true, Relaxed);
            Ok(())
        });
        assert!(attempt.is_err());
        assert!(vault.open_instance("1.2.32").is_err());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        vault.file = Box::new(Fault {
            file,
            remaining: 51,
        });
        assert!(add(&mut vault, "1.2.33", b"disk full while writing ciphertext").is_err());
        drop(vault);
        let mut vault = Vault::open(&path, b"secret").unwrap();
        assert_eq!(vault.index.instances.len(), 1);
        assert_eq!(read(&mut vault, "1.2.31"), b"durable");
    }

    #[test]
    fn retrying_same_offset_never_reuses_a_nonce() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("qa.vxl");
        let mut vault = Vault::create(&path, b"secret", 3).unwrap();
        let offset = vault.pointer.unwrap().end;
        let p = Progress::default();
        let mut first = [0; 24];
        assert!(
            vault
                .transaction(&p, |txn| -> Result<()> {
                    txn.add(metadata("1.2.31", "1.2.3"), &b"first"[..])?;
                    format::read_at(&mut *txn.vault.file, offset, &mut first)?;
                    bail!("Simulated cancellation")
                })
                .is_err()
        );
        add(&mut vault, "1.2.31", b"second").unwrap();
        let mut second = [0; 24];
        format::read_at(&mut *vault.file, offset, &mut second).unwrap();
        assert_ne!(first, second);
    }
}
