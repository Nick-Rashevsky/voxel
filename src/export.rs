mod anon;
#[cfg(windows)]
mod optical;

use crate::{catalog::Source, dicom, i18n::tr};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};

#[derive(Clone)]
pub struct Study {
    pub uid: String,
    pub sources: Vec<Source>,
}

pub enum Destination {
    Zip(PathBuf),
    Folder(PathBuf),
    #[cfg(windows)]
    Disc(String),
}

#[derive(Default)]
pub struct Progress {
    anonymize:bool,
    pub bytes: AtomicU64,
    pub objects: AtomicU64,
    total_bytes: AtomicU64,
    pub cancel: AtomicBool,
    pub burning: AtomicBool,
    #[cfg(windows)]
    disc: std::sync::Arc<std::sync::Mutex<DiscStatus>>,
}

#[derive(Clone, Copy)]
pub enum ExportStatus {
    Scanning,
    Copying(f32),
    Finishing,
    #[cfg(windows)]
    Disc(DiscStatus),
}

#[cfg(windows)]
#[derive(Clone, Copy, Default)]
pub enum DiscStatus {
    #[default]
    Preparing,
    Writing(Option<f32>),
    Finalizing,
    Verifying,
}

impl Progress {
    pub fn for_export(anonymize:bool)->Self {Self{anonymize,..Self::default()}}
    pub fn status(&self) -> ExportStatus {
        #[cfg(windows)]
        if self.burning.load(Relaxed) {
            return ExportStatus::Disc(
                self.disc
                    .lock()
                    .map_or_else(|_| DiscStatus::Preparing, |value| *value),
            );
        }
        let total = self.total_bytes.load(Relaxed);
        let bytes = self.bytes.load(Relaxed);
        if total == 0 {
            ExportStatus::Scanning
        } else if bytes >= total {
            ExportStatus::Finishing
        } else {
            ExportStatus::Copying((bytes as f64 / total as f64) as f32)
        }
    }

    fn check(&self) -> Result<()> {
        ensure!(
            !self.cancel.load(Relaxed),
            "{}",
            tr("Экспорт отменён", "Export cancelled")
        );
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
pub struct Drive {
    pub id: String,
    pub label: String,
}

pub fn drives() -> Result<Vec<Drive>> {
    #[cfg(windows)]
    {
        optical::drives()
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

pub fn run(studies: &[Study], output: Destination, progress: &Progress) -> Result<u64> {
    ensure!(!studies.is_empty(), "No studies selected");
    let mut total = 0u64;
    visit(studies, progress, false, None, |_, _, bytes, _, _| {
        total = total
            .checked_add(bytes)
            .context("DICOM export size overflow")?;
        Ok(())
    })?;
    progress.total_bytes.store(total, Relaxed);
    match output {
        Destination::Zip(path) => write_zip(studies, &path, progress)?,
        Destination::Folder(path) => write_folder(studies, &path, progress)?,
        #[cfg(windows)]
        Destination::Disc(drive) => optical::write(studies, &drive, progress)?,
    }
    Ok(progress.objects.load(Relaxed))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn available(path: &Path) -> Result<()> {
    ensure!(
        !path.try_exists()?,
        "{}",
        tr(
            "Файл или папка уже существует",
            "File or folder already exists"
        )
    );
    Ok(())
}

fn write_zip(studies: &[Study], path: &Path, progress: &Progress) -> Result<()> {
    available(path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent(path))?;
    let mut zip = zip::ZipWriter::new(temporary.as_file_mut());
    visit(
        studies,
        progress,
        true,
        None,
        |directory, name, size, compressed, input| {
            let options = zip::write::SimpleFileOptions::default()
                .large_file(size >= u64::from(u32::MAX))
                .compression_method(if compressed {
                    zip::CompressionMethod::Stored
                } else {
                    zip::CompressionMethod::Deflated
                });
            zip.start_file(format!("{directory}/{name}"), options)?;
            copy(input, &mut zip, size, progress)
        },
    )?;
    zip.finish()?.sync_all()?;
    progress.check()?;
    temporary.persist_noclobber(path)?;
    Ok(())
}

fn write_folder(studies: &[Study], path: &Path, progress: &Progress) -> Result<()> {
    available(path)?;
    let stage = tempfile::Builder::new()
        .prefix(".voxel-export-")
        .tempdir_in(parent(path))?;
    let staging = stage.path().canonicalize()?;
    visit(
        studies,
        progress,
        true,
        Some(&staging),
        |directory, name, size, _, input| {
            let directory = stage.path().join(directory);
            fs::create_dir_all(&directory)?;
            let mut file = File::create_new(directory.join(name))?;
            copy(input, &mut file, size, progress)?;
            file.sync_all()?;
            Ok(())
        },
    )?;
    progress.check()?;
    // Reserve the destination with an exclusive create. Move only our generated study folders.
    let entries = fs::read_dir(stage.path())?.collect::<std::io::Result<Vec<_>>>()?;
    fs::create_dir(path)?;
    let mut moved = Vec::new();
    for entry in entries {
        let destination = path.join(entry.file_name());
        if let Err(error) = fs::rename(entry.path(), &destination) {
            for (installed, original) in moved.into_iter().rev() {
                let _ = fs::rename(installed, original);
            }
            let _ = fs::remove_dir(path);
            return Err(error.into());
        }
        moved.push((destination, entry.path()));
    }
    Ok(())
}

fn copy(
    input: &mut dyn Read,
    output: &mut dyn Write,
    expected: u64,
    progress: &Progress,
) -> Result<()> {
    let mut bytes = 0u64;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        progress.check()?;
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        bytes += read as u64;
        progress.bytes.fetch_add(read as u64, Relaxed);
    }
    ensure!(
        bytes == expected,
        "DICOM instance length changed during export"
    );
    progress.objects.fetch_add(1, Relaxed);
    Ok(())
}

fn visit(
    studies: &[Study],
    progress: &Progress,
    writing:bool,
    staging: Option<&Path>,
    mut writer: impl FnMut(&str, &str, u64, bool, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut anonymizer=anon::Deidentifier::default();
    for (index, study) in studies.iter().enumerate() {
        let directory = format!("ST{:06X}", index + 1);
        let mut seen = BTreeSet::new();
        let mut submit = |sop: String, size, compressed, input: &mut dyn Read| {
            if seen.insert(sop) {
                progress.check()?;
                let name = format!("IM{:06X}.DCM", seen.len());
                if writing && progress.anonymize {
                    let bytes=anonymizer.image(input,size).map_err(|_|anyhow::anyhow!("{}",tr(
                        "Не удалось безопасно обработать DICOM. Экспорт отменён.",
                        "Cannot safely process a DICOM object. Export cancelled.")))?;
                    progress.check()?;
                    let length=bytes.len() as u64;
                    if length>=size { progress.total_bytes.fetch_add(length-size,Relaxed); }
                    else { progress.total_bytes.fetch_sub(size-length,Relaxed); }
                    writer(&directory,&name,length,compressed,&mut bytes.as_slice())?;
                } else {
                    writer(&directory, &name, size, compressed, input)?;
                }
            }
            Ok(())
        };
        for source in &study.sources {
            progress.check()?;
            visit_source(source, &study.uid, progress, staging, &mut submit)?;
        }
        ensure!(
            !seen.is_empty(),
            "{}",
            tr(
                "Исходные объекты DICOM исследования недоступны",
                "Original DICOM objects are unavailable"
            )
        );
    }
    Ok(())
}

type InstanceVisitor<'a> = dyn FnMut(String, u64, bool, &mut dyn Read) -> Result<()> + 'a;

fn visit_source(
    source: &Source,
    uid: &str,
    progress: &Progress,
    staging: Option<&Path>,
    submit: &mut InstanceVisitor<'_>,
) -> Result<()> {
    match source {
        Source::Local(paths) => {
            for root in paths.iter() {
                let root = root.canonicalize()?;
                for entry in walkdir::WalkDir::new(root)
                    .follow_links(false)
                    .sort_by_file_name()
                    .into_iter()
                    .filter_entry(|entry| Some(entry.path()) != staging)
                {
                    progress.check()?;
                    let entry = entry?;
                    if !entry.file_type().is_file() || dicom::is_index(entry.path()) {
                        continue;
                    }
                    if dicom::is_zip(entry.path()) {
                        let mut zip = dicom::open_zip(entry.path())?;
                        for index in 0..zip.len() {
                            progress.check()?;
                            visit_zip(&mut zip, index, uid, submit)?;
                        }
                    } else {
                        visit_file(entry.path(), uid, submit)?;
                    }
                }
            }
        }
        Source::Folder(entries) => {
            let mut archive = None;
            for (_, locations) in entries.iter().filter(|(key, _)| key.study == uid) {
                for location in locations {
                    progress.check()?;
                    match location {
                        dicom::ObjectLocation::File(path) => visit_file(path, uid, submit)?,
                        dicom::ObjectLocation::Zip(path, index) => {
                            if archive
                                .as_ref()
                                .is_none_or(|(open, _)| *open != path.as_path())
                            {
                                archive = Some((path.as_path(), dicom::open_zip(path)?));
                            }
                            visit_zip(&mut archive.as_mut().unwrap().1, *index, uid, submit)?;
                        }
                    }
                }
            }
        }
        Source::Cache(study) => {
            for path in &study.raw_paths {
                progress.check()?;
                visit_file(path, uid, submit)?;
            }
        }
        Source::Vault { session, .. } => {
            let session = session
                .upgrade()
                .context(tr("Voxel Vault заблокирован", "Voxel Vault is locked"))?;
            let mut vault = session
                .lock()
                .map_err(|_| anyhow::anyhow!("Vault task failed"))?;
            let objects: Vec<_> = vault
                .index
                .instances
                .values()
                .filter(|item| item.metadata.study == uid)
                .map(|item| {
                    (
                        item.metadata.sop.clone(),
                        item.bytes,
                        item.metadata.compressed_pixels,
                    )
                })
                .collect();
            for (sop, bytes, compressed) in objects {
                progress.check()?;
                let mut stream = vault.open_instance(&sop)?;
                submit(sop, bytes, compressed, &mut stream)?;
            }
        }
    }
    Ok(())
}

fn visit_file(path: &Path, uid: &str, submit: &mut InstanceVisitor<'_>) -> Result<()> {
    let mut file = BufReader::new(File::open(path)?);
    let Ok(meta) = dicom::vault_metadata(&mut file) else {
        return Ok(());
    };
    if meta.study == uid {
        let size = file.get_ref().metadata()?.len();
        file.rewind()?;
        submit(meta.sop, size, meta.compressed_pixels, &mut file)?;
    }
    Ok(())
}

fn visit_zip(
    zip: &mut zip::ZipArchive<BufReader<File>>,
    index: usize,
    uid: &str,
    submit: &mut InstanceVisitor<'_>,
) -> Result<()> {
    let mut file = zip.by_index(index)?;
    if !dicom::dicom_zip_entry(&file) {
        return Ok(());
    }
    let Ok(meta) = dicom::vault_metadata(&mut file) else {
        return Ok(());
    };
    if meta.study == uid {
        drop(file);
        let mut file = zip.by_index(index)?;
        submit(meta.sop, file.size(), meta.compressed_pixels, &mut file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{Tag, VR};
    use std::sync::{Arc, Mutex};

    fn fixture(id: u32, study: &str, path: &Path) -> Vec<u8> {
        let mut object = dicom::tests::ct(id, 1.0, id, "1.2.3.4");
        object.put_str(Tag(0x0020, 0x000d), VR::UI, study);
        object.write_to_file(path).unwrap();
        fs::read(path).unwrap()
    }

    #[test]
    fn zip_selects_one_study_and_roundtrips_original_dicom() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "1.2.3.4.5";
        let original = fixture(1, uid, &dir.path().join("first.dcm"));
        let other = fixture(2, "1.2.3.4.6", &dir.path().join("other.dcm"));
        let archive = dir.path().join("input.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        for (name, data) in [
            ("nested/first.dcm", original.as_slice()),
            ("other.dcm", other.as_slice()),
            ("readme.txt", b"not DICOM".as_slice()),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        let studies = [Study {
            uid: uid.into(),
            sources: vec![Source::Local(vec![archive].into())],
        }];
        let path = dir.path().join("export.zip");
        let progress = Progress::default();
        assert!(matches!(progress.status(), ExportStatus::Scanning));
        let count = run(&studies, Destination::Zip(path.clone()), &progress).unwrap();
        assert_eq!(count, 1);
        assert_eq!(progress.total_bytes.load(Relaxed), original.len() as u64);
        assert_eq!(progress.bytes.load(Relaxed), original.len() as u64);
        assert!(matches!(progress.status(), ExportStatus::Finishing));
        let mut archive = dicom::open_zip(&path).unwrap();
        assert_eq!(archive.len(), 1);
        let mut entry = archive.by_index(0).unwrap();
        assert_eq!(entry.name(), "ST000001/IM000001.DCM");
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        assert_eq!(data, original);
        let saved = fs::read(&path).unwrap();
        assert!(write_zip(&studies, &path, &Progress::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), saved);
        let library = dicom::import_paths(&[path], None).unwrap();
        assert_eq!(library.series.len(), 1);
        assert_eq!(library.series[0].key.study, uid);
    }

    #[test]
    fn folder_exports_pacs_and_vault_studies() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache_path = cache_dir.path().join("instance.dcm");
        let cache_uid = "1.2.3.4.5";
        let cached = fixture(3, cache_uid, &cache_path);
        let cache = Arc::new(
            crate::pacs::CachedStudy::from_files(cache_dir, vec![cache_path], cache_uid).unwrap(),
        );
        let vault_uid = "1.2.3.4.6";
        let original = fixture(4, vault_uid, &dir.path().join("original.dcm"));
        let mut vault =
            crate::vault::Vault::create(&dir.path().join("fixture.vxl"), b"fixture", 3).unwrap();
        let metadata = dicom::vault_metadata(original.as_slice()).unwrap();
        vault
            .transaction(&crate::vault::Progress::default(), |transaction| {
                transaction.add(metadata, original.as_slice())
            })
            .unwrap();
        let session = Arc::new(Mutex::new(vault));
        let studies = [
            Study {
                uid: cache_uid.into(),
                sources: vec![Source::Cache(cache.clone()), Source::Cache(cache)],
            },
            Study {
                uid: vault_uid.into(),
                sources: vec![Source::Vault {
                    session: Arc::downgrade(&session),
                    study: vault_uid.into(),
                    progress: None,
                }],
            },
        ];
        let path = dir.path().join("destination");
        let cancelled = Progress::default();
        cancelled.cancel.store(true, Relaxed);
        assert!(write_folder(&studies, &path, &cancelled).is_err());
        assert!(!path.exists());
        let count = run(
            &studies,
            Destination::Folder(path.clone()),
            &Progress::default(),
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            fs::read(path.join("ST000001/IM000001.DCM")).unwrap(),
            cached
        );
        assert_eq!(
            fs::read(path.join("ST000002/IM000001.DCM")).unwrap(),
            original
        );
    }
}
