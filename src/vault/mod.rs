mod container;
mod format;
pub mod ui;

pub use container::{Index, Metadata, Progress, Vault};
#[cfg(not(target_os = "android"))]
pub(crate) use format::{Key, random, seal, unseal};

use crate::{
    catalog::Source,
    dicom::{self, Library, Loader},
    pacs::CachedStudy,
    study::SeriesKey,
};
use anyhow::{Context, Result, anyhow, ensure};
use dicom_encoding::transfer_syntax::TransferSyntaxIndex;
use dicom_object::FileMetaTable;
use dicom_parser::dataset::{LazyDataToken, lazy_read::LazyDataSetReader};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
};

pub type Session = Arc<Mutex<Vault>>;

#[derive(Clone)]
pub enum Import {
    Local {
        paths: Arc<[PathBuf]>,
        study: Option<String>,
        series: Option<String>,
    },
    Pacs {
        cache: Arc<CachedStudy>,
        series: Option<String>,
    },
}

#[derive(Default)]
pub struct ImportReport {
    pub added: u64,
    pub skipped: u64,
    pub duplicates: u64,
}

impl Import {
    pub fn run(self, vault: &mut Vault, progress: &Progress) -> Result<ImportReport> {
        let (paths, study, series, pacs) = match &self {
            Self::Local {
                paths,
                study,
                series,
            } => (&**paths, study.as_deref(), series.as_deref(), None),
            Self::Pacs { cache, series } => (
                &cache.raw_paths[..],
                Some(cache.study_uid.as_str()),
                series.as_deref(),
                Some(cache),
            ),
        };
        let matches = |metadata: &Metadata| {
            study.is_none_or(|uid| metadata.study == uid)
                && series.is_none_or(|uid| metadata.series == uid)
        };
        let mut report = ImportReport::default();
        let mut touched = BTreeMap::<String, BTreeSet<String>>::new();
        vault.transaction(progress, |txn| {
            let mut add = |metadata: Metadata,
                           input: &mut dyn Read,
                           bytes: u64,
                           report: &mut ImportReport|
             -> Result<()> {
                let series = metadata.series.clone();
                let sop = metadata.sop.clone();
                progress.total.fetch_add(bytes, Relaxed);
                if txn.add(metadata, input)? {
                    report.added += 1;
                } else {
                    report.duplicates += 1;
                }
                touched.entry(series).or_default().insert(sop);
                progress.items.fetch_add(1, Relaxed);
                Ok(())
            };
            for root in paths {
                for entry in walkdir::WalkDir::new(root)
                    .follow_links(false)
                    .sort_by_file_name()
                {
                    progress.check()?;
                    let entry = entry?;
                    let path = entry.path();
                    if !entry.file_type().is_file()
                        || dicom::is_index(path)
                        || path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("vxl"))
                    {
                        continue;
                    }
                    if dicom::is_zip(path) {
                        let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
                        for index in 0..zip.len() {
                            progress.check()?;
                            let mut item = zip.by_index(index)?;
                            if !item.is_file()
                                || item.is_symlink()
                                || item.name().starts_with("__MACOSX/")
                                || dicom::is_index(Path::new(item.name()))
                            {
                                continue;
                            }
                            let metadata = match dicom::vault_metadata(&mut item) {
                                Ok(metadata) => metadata,
                                Err(_) => {
                                    report.skipped += 1;
                                    continue;
                                }
                            };
                            drop(item);
                            if matches(&metadata) {
                                validate(zip.by_index(index)?, progress)?;
                                let mut item = zip.by_index(index)?;
                                let bytes = item.size();
                                add(metadata, &mut item, bytes, &mut report)?;
                            }
                        }
                    } else {
                        let mut file = BufReader::new(File::open(path)?);
                        let before = file.get_ref().metadata()?;
                        let metadata = match dicom::vault_metadata(&mut file) {
                            Ok(metadata) => metadata,
                            Err(_) if root.is_dir() => {
                                report.skipped += 1;
                                continue;
                            }
                            Err(error) => return Err(error.context("Invalid DICOM input to Vault")),
                        };
                        if matches(&metadata) {
                            file.rewind()?;
                            validate(&mut file, progress)?;
                            file.rewind()?;
                            add(metadata, &mut file, before.len(), &mut report)?;
                            let after = file.get_ref().metadata()?;
                            ensure!(
                                after.len() == before.len()
                                    && after.modified()? == before.modified()?,
                                "Source DICOM changed during import"
                            );
                        }
                    }
                }
            }
            drop(add);
            ensure!(
                report.added + report.duplicates > 0,
                "No matching DICOM objects to archive"
            );
            if let Some(cache) = pacs {
                for (series, items) in touched {
                    let expected = cache.series_expected.get(&series).copied().or_else(|| {
                        (cache.requested_series.as_deref() == Some(&series)
                            || (cache.complete && cache.series.len() == 1))
                            .then_some(cache.expected)
                            .flatten()
                    });
                    txn.mark_remote(
                        &series,
                        expected,
                        (cache.complete || cache.ready.contains(&series))
                            && expected.is_none_or(|n| items.len() as u64 == n),
                    );
                }
            }
            Ok(())
        })?;
        Ok(report)
    }
}

struct Counted<'a, R> {
    source: R,
    count: &'a Cell<u64>,
    progress: &'a Progress,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.progress.cancel.load(Relaxed) {
            return Err(io::Error::other("Vault operation cancelled"));
        }
        let n = self.source.read(output)?;
        self.count.set(self.count.get() + n as u64);
        Ok(n)
    }
}

impl<R: Read> Seek for Counted<'_, R> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        if offset == SeekFrom::Current(0) {
            return Ok(self.count.get());
        }
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Forward-only DICOM validation",
        ))
    }
}

pub(crate) fn validate(source: impl Read, progress: &Progress) -> Result<()> {
    let mut source = BufReader::new(source);
    if !source.fill_buf()?.starts_with(b"DICM") {
        source.read_exact(&mut [0; 128])?;
    }
    let meta = FileMetaTable::from_reader(&mut source)?;
    let syntax = TransferSyntaxRegistry
        .get(meta.transfer_syntax())
        .context("Unknown DICOM transfer syntax")?;
    ensure!(
        !syntax.is_unsupported(),
        "Unsupported DICOM data set syntax"
    );
    let count = Cell::new(0);
    let mut tokens = LazyDataSetReader::new_with_ts(
        Counted {
            source,
            count: &count,
            progress,
        },
        syntax,
    )?;
    let mut depth = 0usize;
    let mut elements = 0;
    while let Some(token) = tokens.advance() {
        let token = token?;
        let length = match &token {
            LazyDataToken::LazyValue { header, .. } => u64::from(header.len.0),
            LazyDataToken::LazyItemValue { len, .. } => u64::from(*len),
            LazyDataToken::SequenceStart { .. }
            | LazyDataToken::PixelSequenceStart
            | LazyDataToken::ItemStart { .. } => {
                depth += 1;
                ensure!(depth <= 128, "DICOM nesting limit");
                0
            }
            LazyDataToken::SequenceEnd | LazyDataToken::ItemEnd => {
                depth = depth.checked_sub(1).context("Unbalanced DICOM sequence")?;
                0
            }
            _ => 0,
        };
        let start = count.get();
        token.skip()?;
        if meta.transfer_syntax() != "1.2.840.10008.1.2.1.99" {
            ensure!(count.get() - start == length, "Truncated DICOM element");
        }
        elements += 1;
    }
    ensure!(depth == 0 && elements > 0, "Incomplete DICOM data set");
    Ok(())
}

pub fn load(
    session: &Session,
    study: &str,
    series: Option<&str>,
    progress: &Progress,
) -> Result<Library> {
    let mut vault = session.lock().map_err(|_| anyhow!("Vault task failed"))?;
    let selected: BTreeSet<_> = vault
        .index
        .instances
        .values()
        .filter(|item| item.metadata.study == study)
        .map(|item| item.metadata.series.as_str())
        .collect();
    let selected = selected
        .into_iter()
        .take(4)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let ids = vault
        .index
        .instances
        .values()
        .filter(|item| {
            item.metadata.study == study
                && series.map_or_else(
                    || selected.contains(&item.metadata.series),
                    |uid| item.metadata.series == uid,
                )
        })
        .map(|item| (item.metadata.sop.clone(), item.bytes))
        .collect::<Vec<_>>();
    progress
        .total
        .store(ids.iter().map(|(_, bytes)| bytes).sum(), Relaxed);
    let mut loader = Loader::default();
    for (id, bytes) in ids {
        progress.check()?;
        let mut stream = vault.open_instance(&id)?;
        let parsed = dicom::read_object(&mut stream);
        stream.drain_cancel(progress)?;
        match parsed {
            Ok(object) => {
                if let Err(error) = loader.object(object) {
                    loader.skip_decode(error)?;
                }
            }
            Err(error) => loader.skip_decode(error)?,
        }
        progress.items.fetch_add(1, Relaxed);
        progress.bytes.fetch_add(bytes, Relaxed);
    }
    let mut library = loader.finish()?;
    for series in &mut library.series {
        if let Some(status) = vault.index.series.get(&series.key.series)
            && status.remote
            && (!status.complete
                || library.skipped > 0
                || status.expected.is_some_and(|expected| {
                    vault
                        .index
                        .instances
                        .values()
                        .filter(|item| {
                            item.metadata.study == study
                                && item.metadata.series == series.key.series
                        })
                        .count() as u64
                        != expected
                }))
        {
            Arc::get_mut(series)
                .context("Shared Vault series")?
                .incomplete = true;
        }
    }
    Ok(library)
}

pub fn selected_import(source: Source, key: SeriesKey, whole: bool) -> Option<Import> {
    let series = (!whole).then_some(key.series);
    match source {
        Source::Local(paths) => Some(Import::Local {
            paths,
            study: Some(key.study),
            series,
        }),
        Source::Folder(objects) => {
            let paths: std::collections::BTreeSet<_> = objects
                .iter()
                .filter(|(key, _)| series.as_ref().is_none_or(|uid| &key.series == uid))
                .flat_map(|(_, locations)| locations.iter().map(|item| item.path().to_owned()))
                .collect();
            Some(Import::Local {
                paths: paths.into_iter().collect(),
                study: Some(key.study),
                series,
            })
        }
        Source::Cache(cache) => Some(Import::Pacs { cache, series }),
        Source::Vault { .. } => None,
    }
}

pub fn automatic(enabled: bool, unlocked: bool, cache: Arc<CachedStudy>) -> Option<Import> {
    (enabled && unlocked).then_some(Import::Pacs {
        cache,
        series: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacs::{Connection, Transport};
    use crate::{pacs_log::PacsLog, pacs_progress::DownloadProgress};
    use dicom_core::{Tag, VR};
    use std::io::Write;

    fn image(sop: u32, study: &str, series: &str) -> Vec<u8> {
        let mut image = dicom::tests::ct(sop, sop as f32, sop, "1.2.3.50");
        image.put_str(Tag(0x20, 0xd), VR::UI, study);
        image.put_str(Tag(0x20, 0xe), VR::UI, series);
        image.put_str(Tag(0x10, 0x10), VR::PN, "Synthetic^Private");
        image.put_str(Tag(0x10, 0x20), VR::LO, "SYNTHETIC-VAULT-QA");
        image.put_str(Tag(8, 0x20), VR::DA, "20261123");
        let mut data = Vec::new();
        image.write_all(&mut data).unwrap();
        data
    }

    #[test]
    fn imports_dicom_files_folders_and_zip_and_opens_in_normal_decoder() {
        let temp = tempfile::tempdir().unwrap();
        let files = temp.path().join("source");
        std::fs::create_dir(&files).unwrap();
        let first = image(1, "1.2.3", "1.2.3.1");
        std::fs::write(files.join("one.dcm"), &first).unwrap();
        std::fs::write(files.join("two.dcm"), image(2, "1.2.3", "1.2.3.1")).unwrap();
        std::fs::write(files.join("README.txt"), "synthetic fixture").unwrap();
        let other = image(3, "1.2.4", "1.2.4.1");
        let zip = temp.path().join("samples.zip");
        let mut archive = zip::ZipWriter::new(File::create(&zip).unwrap());
        archive
            .start_file("deeper/3.dcm", zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(&other).unwrap();
        archive.finish().unwrap();

        let mut vault = Vault::create(&temp.path().join("archive.vxl"), b"test", 3).unwrap();
        let local = |paths: Vec<PathBuf>| Import::Local {
            paths: paths.into(),
            study: None,
            series: None,
        };
        let progress = Progress::default();
        let report = local(vec![files.join("one.dcm")])
            .run(&mut vault, &progress)
            .unwrap();
        assert_eq!(report.added, 1);
        let report = local(vec![files.clone(), zip])
            .run(&mut vault, &Progress::default())
            .unwrap();
        assert_eq!((report.added, report.duplicates, report.skipped), (2, 1, 1));
        assert_eq!(vault.index.series.len(), 2);
        std::fs::remove_dir_all(files).unwrap();
        let sop = dicom::vault_metadata(first.as_slice()).unwrap().sop;
        let mut restored = Vec::new();
        vault
            .open_instance(&sop)
            .unwrap()
            .read_to_end(&mut restored)
            .unwrap();
        assert_eq!(restored, first);
        let session = Arc::new(Mutex::new(vault));
        let library = load(&session, "1.2.3", Some("1.2.3.1"), &Progress::default()).unwrap();
        assert_eq!(library.series[0].frames.len(), 2);
        assert!(library.series[0].volume().is_ok());
        let other = load(&session, "1.2.4", None, &Progress::default()).unwrap();
        assert_eq!(other.series[0].frames.len(), 1);
    }

    #[test]
    fn truncated_dicom_is_rejected_without_publishing_any_instance() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.dcm");
        let b = temp.path().join("b.dcm");
        std::fs::write(&a, image(1, "1.2.3", "1.2.3.1")).unwrap();
        let mut short = image(2, "1.2.3", "1.2.3.1");
        short.truncate(short.len() - 5);
        std::fs::write(&b, short).unwrap();
        let mut vault = Vault::create(&temp.path().join("qa.vxl"), b"test", 3).unwrap();
        let import = Import::Local {
            paths: vec![a, b].into(),
            study: None,
            series: None,
        };
        assert!(import.run(&mut vault, &Progress::default()).is_err());
        assert!(vault.index.instances.is_empty());
    }

    #[test]
    fn pacs_series_archive_preserves_partial_status_without_followup_requests() {
        let data = image(1, "1.2.3", "1.2.3.1");
        let body = data.clone();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /studies/1.2.3/series/1.2.3.1 HTTP/"));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Type: application/dicom\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            socket.write_all(&body).unwrap();
            listener
        });
        let connection = Connection {
            transport: Transport::Web,
            name: "Synthetic PACS".into(),
            url: format!("http://{endpoint}"),
            ..Connection::default()
        };
        let temp = tempfile::tempdir().unwrap();
        let cache = Arc::new(
            connection
                .cache_study(
                    "1.2.3",
                    Some("1.2.3.1"),
                    Some(2),
                    true,
                    temp.path(),
                    &PacsLog::default(),
                    &DownloadProgress::new(Some(2)),
                )
                .unwrap(),
        );
        let listener = server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(!cache.complete);
        assert!(automatic(false, true, cache.clone()).is_none());
        assert!(automatic(true, false, cache.clone()).is_none());
        let mut vault = Vault::create(&temp.path().join("qa.vxl"), b"test", 3).unwrap();
        let report = automatic(true, true, cache.clone())
            .unwrap()
            .run(&mut vault, &Progress::default())
            .unwrap();
        assert_eq!(report.added, 1);
        let status = &vault.index.series["1.2.3.1"];
        assert_eq!(status.expected, Some(2));
        assert!(!status.complete);
        let report = automatic(true, true, cache)
            .unwrap()
            .run(&mut vault, &Progress::default())
            .unwrap();
        assert_eq!((report.added, report.duplicates), (0, 1));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let session = Arc::new(Mutex::new(vault));
        let library = load(&session, "1.2.3", Some("1.2.3.1"), &Progress::default()).unwrap();
        assert_eq!(library.series[0].frames.len(), 1);
        assert!(library.series[0].incomplete);
        let mut vault = session.lock().unwrap();
        let id = vault.index.instances.keys().next().unwrap().clone();
        let mut bytes = Vec::new();
        vault
            .open_instance(&id)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, data);
    }
}
