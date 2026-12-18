use super::{
    DefaultDicomObject, GrayLayout, IndexedSeries, Library, Loader, PIXEL_DATA, Pixels,
    decoded_frame, dicom_zip_entry, eager_or_paged, gray_pixels, integer,
    memory::cached_eager_target, read_object, validate_decoded,
};
use crate::i18n::LocalizedError;
use anyhow::{Context, Result, ensure};
use dicom_encoding::transfer_syntax::TransferSyntaxIndex;
use dicom_object::Tag;
use dicom_parser::{
    dataset::{LazyDataToken, lazy_read::LazyDataSetReader},
    stateful::decode::StatefulDecode,
};
use dicom_pixeldata::{PixelDecoder, Rescale};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub fn import_cached(entry: &IndexedSeries, directory: &Arc<tempfile::TempDir>) -> Result<Library> {
    let library = load_cached(entry, directory, cached_eager_target())?;
    ensure!(
        library.skipped == 0
            && library.series.len() == 1
            && library.series[0].frames.len() == entry.frames,
        LocalizedError(
            "Не все кадры PACS прочитаны",
            "Some PACS frames could not be decoded"
        )
    );
    Ok(library)
}

fn load_cached(
    entry: &IndexedSeries,
    directory: &Arc<tempfile::TempDir>,
    target: usize,
) -> Result<Library> {
    let load = |paged| {
        let mut loader = Loader::for_source(Some(entry.key.clone()), paged);
        loader.eager_target = (!paged).then_some(target);
        for path in &entry.paths {
            let source = ObjectInput::file(path.clone(), Some(Arc::clone(directory)));
            if let Err(error) = loader.import_object(source, paged) {
                loader.skip_decode(error)?;
            }
        }
        loader.finish()
    };
    if entry.decoded_bytes >= target {
        return load(true);
    }
    eager_or_paged(|| load(false), || load(true))
}

pub(super) type SharedArchive = Arc<Mutex<zip::ZipArchive<BufReader<File>>>>;

pub(super) enum ObjectInput {
    File {
        path: PathBuf,
        _cache: Option<Arc<tempfile::TempDir>>,
    },
    Zip(SharedArchive, usize),
}

impl ObjectInput {
    pub(super) fn file(path: PathBuf, cache: Option<Arc<tempfile::TempDir>>) -> Self {
        Self::File {
            path,
            _cache: cache,
        }
    }

    fn prepare_random_access(&mut self) -> Result<()> {
        let Self::Zip(archive, index) = self else {
            return Ok(());
        };
        let source = {
            let mut archive = archive.lock().unwrap();
            let mut entry = archive.by_index(*index)?;
            ensure!(dicom_zip_entry(&entry), "ZIP entry changed");
            if entry.compression() == zip::CompressionMethod::Stored {
                return Ok(());
            }
            let directory = Arc::new(tempfile::Builder::new().prefix("voxel-frames-").tempdir()?);
            let path = directory.path().join("pixels.dcm");
            let mut output = BufWriter::new(File::create(&path)?);
            let mut buffer = vec![0_u8; 512 * 1024];
            let size = entry.size();
            let mut written = 0;
            while written < size {
                let length = (size - written).min(buffer.len() as u64) as usize;
                let bytes = &mut buffer[..length];
                entry.read_exact(bytes)?;
                if bytes.iter().all(|&byte| byte == 0) {
                    output.seek(SeekFrom::Current(length as i64))?;
                } else {
                    output.write_all(bytes)?;
                }
                written += length as u64;
            }
            // Read through EOF to let the ZIP reader check its CRC.
            ensure!(entry.read(&mut buffer[..1])? == 0, "ZIP entry size changed");
            output.flush()?;
            output.get_ref().set_len(size)?;
            Self::file(path, Some(directory))
        };
        *self = source;
        Ok(())
    }

    pub(super) fn read<T>(
        &self,
        decode: impl FnOnce(&mut dyn Read, u64) -> Result<T>,
    ) -> Result<Option<T>> {
        match self {
            Self::File { path, .. } => {
                let mut file = File::open(path)?;
                let len = file.metadata()?.len();
                Ok(Some(decode(&mut file, len)?))
            }
            Self::Zip(archive, index) => {
                let mut archive = archive.lock().unwrap();
                let mut entry = archive.by_index(*index)?;
                if !dicom_zip_entry(&entry) {
                    return Ok(None);
                }
                let length = entry.size();
                Ok(Some(decode(&mut entry, length)?))
            }
        }
    }

    fn seek<T>(&self, decode: impl FnOnce(&mut dyn ReadSeek, u64) -> Result<T>) -> Result<T> {
        match self {
            Self::File { path, .. } => {
                let file = File::open(path)?;
                let length = file.metadata()?.len();
                decode(&mut BufReader::new(file), length)
            }
            Self::Zip(archive, index) => {
                let mut archive = archive.lock().unwrap();
                let entry = archive.by_index(*index)?;
                ensure!(dicom_zip_entry(&entry), "ZIP entry changed");
                let length = entry.size();
                if entry.compression() == zip::CompressionMethod::Stored {
                    drop(entry);
                    decode(&mut BufReader::new(archive.by_index_seek(*index)?), length)
                } else {
                    decode(
                        &mut ForwardReader {
                            source: BufReader::new(entry),
                            position: 0,
                        },
                        length,
                    )
                }
            }
        }
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

struct ForwardReader<R> {
    source: R,
    position: u64,
}

impl<R: Read> Read for ForwardReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(bytes)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read> Seek for ForwardReader<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(_) => None,
        };
        let remaining = target
            .and_then(|target| target.checked_sub(self.position))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "ZIP stream only supports forward seeking",
                )
            })?;
        if io::copy(&mut self.by_ref().take(remaining), &mut io::sink())? != remaining {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "ZIP entry truncated",
            ));
        }
        Ok(self.position)
    }
}

pub(super) struct DiskPixels {
    source: ObjectInput,
    native: Option<NativeSamples>,
    prefetchable: bool,
}

impl DiskPixels {
    pub(super) fn open(
        mut source: ObjectInput,
        object: &DefaultDicomObject,
        dimensions: [usize; 2],
        count: usize,
        mono: bool,
    ) -> Result<Self> {
        let transfer = object.meta().transfer_syntax();
        let bits = integer::<usize>(object, Tag(0x28, 0x100)).unwrap_or(0);
        // A classic CT series typically stores one image per file. Index those
        // native pixel ranges too, so revisiting a cached frame skips DICOM parsing.
        let native = if mono
            && matches!(bits, 8 | 16)
            && matches!(
                transfer,
                "1.2.840.10008.1.2" | "1.2.840.10008.1.2.1" | "1.2.840.10008.1.2.2"
            )
            && (count > 1 || matches!(source, ObjectInput::File { .. }))
        {
            let index = GrayLayout::from_object(object).and_then(|layout| {
                source.seek(|file, len| {
                    NativeSamples::open(file, len, transfer, dimensions, count, layout)
                })
            });
            if count == 1 {
                // Unusual file metadata can still be handled by the general decoder.
                index.ok().flatten()
            } else {
                index?
            }
        } else {
            None
        };
        // Unpack compressed native pixels once, before the first frame is displayed.
        // If temporary storage is unavailable, the original ZIP remains readable.
        let prefetchable =
            count == 1 || (native.is_some() && source.prepare_random_access().is_ok());
        Ok(Self {
            source,
            native,
            prefetchable,
        })
    }
}

#[derive(Clone)]
pub struct DeferredPixels {
    disk: Arc<DiskPixels>,
    frame: u32,
    pub(super) gray: bool,
    calibration: Rescale,
    decoded: Arc<std::sync::Mutex<std::sync::Weak<super::Frame>>>,
}

impl DeferredPixels {
    pub(super) fn new(
        disk: &Arc<DiskPixels>,
        frame: u32,
        gray: bool,
        calibration: Rescale,
    ) -> Self {
        Self {
            disk: Arc::clone(disk),
            frame,
            gray,
            calibration,
            decoded: Arc::default(),
        }
    }

    pub(super) fn share(&self, decode: impl FnOnce() -> Result<super::Frame>) -> Result<Arc<super::Frame>> {
        let mut saved = self.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(frame) = saved.upgrade() {
            return Ok(frame);
        }
        let result = Arc::new(decode()?);
        *saved = Arc::downgrade(&result);
        Ok(result)
    }

    pub(super) fn prefetchable(&self) -> bool {
        self.disk.prefetchable
    }

    pub(super) fn read(&self, dimensions: [usize; 2]) -> Result<Pixels> {
        if let Some(native) = &self.disk.native {
            let bytes = self
                .disk
                .source
                .seek(|file, _| native.read(file, self.frame))?;
            return gray_pixels(
                native
                    .layout
                    .convert(&bytes, native.little_endian, self.calibration)?,
                dimensions,
            );
        }
        let object = self
            .disk
            .source
            .read(|entry, _| read_object(entry))?
            .context("ZIP entry changed")?;
        let image = object
            .decode_pixel_data_frame(self.frame)
            .context(LocalizedError(
                "Не удалось декодировать кадр DICOM",
                "Could not decode the DICOM frame",
            ))?;
        validate_decoded(&image, dimensions, 1)?;
        decoded_frame(&image, dimensions, 0, self.gray, self.calibration)
    }
}

struct NativeSamples {
    start: u64,
    frame_bytes: usize,
    little_endian: bool,
    layout: GrayLayout,
}

impl NativeSamples {
    fn open(
        mut file: &mut dyn ReadSeek,
        file_len: u64,
        transfer: &str,
        [columns, rows]: [usize; 2],
        count: usize,
        layout: GrayLayout,
    ) -> Result<Option<Self>> {
        let little_endian = match transfer {
            "1.2.840.10008.1.2" | "1.2.840.10008.1.2.1" => true,
            "1.2.840.10008.1.2.2" => false,
            _ => return Ok(None),
        };
        let Some(syntax) = TransferSyntaxRegistry.get(transfer) else {
            return Ok(None);
        };
        let mut meta = [0; 16];
        file.read_exact(&mut meta[..4])?;
        let magic = if &meta[..4] == b"DICM" {
            file.read_exact(&mut meta[4..])?;
            0
        } else {
            file.seek(SeekFrom::Start(128))?;
            file.read_exact(&mut meta)?;
            128
        };
        if &meta[..12] != b"DICM\x02\0\0\0UL\x04\0" {
            return Ok(None);
        }
        // The File Meta Information Group Length always uses Explicit VR Little Endian.
        let dataset = magic + 16 + u64::from(u32::from_le_bytes(meta[12..].try_into().unwrap()));
        file.seek(SeekFrom::Start(dataset))?;
        let mut reader = LazyDataSetReader::new_with_ts(&mut file, syntax)?;
        let mut depth = 0_usize;
        while let Some(token) = reader.advance() {
            let token = token?;
            match token {
                LazyDataToken::SequenceStart { .. } => depth += 1,
                LazyDataToken::SequenceEnd => depth = depth.saturating_sub(1),
                LazyDataToken::LazyValue { header, decoder }
                    if header.tag == PIXEL_DATA && depth == 0 =>
                {
                    let start = decoder.position();
                    let frame_bytes = columns
                        .checked_mul(rows)
                        .and_then(|pixels| pixels.checked_mul(usize::from(layout.allocated / 8)))
                        .context(LocalizedError(
                            "Недопустимый размер кадра DICOM",
                            "Invalid DICOM frame size",
                        ))?;
                    let required = (frame_bytes as u64).saturating_mul(count as u64);
                    ensure!(
                        required <= header.len.get().map_or(0, u64::from)
                            && required <= file_len.saturating_sub(start),
                        LocalizedError(
                            "Пиксельные данные DICOM усечены",
                            "DICOM pixel data is truncated"
                        )
                    );
                    return Ok(Some(Self {
                        start,
                        frame_bytes,
                        little_endian,
                        layout,
                    }));
                }
                _ => token.skip()?,
            }
        }
        Ok(None)
    }

    fn read(&self, file: &mut dyn ReadSeek, frame: u32) -> Result<Vec<u8>> {
        file.seek(SeekFrom::Start(
            self.start + u64::from(frame) * self.frame_bytes as u64,
        ))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.frame_bytes)
            .context("DICOM frame allocation")?;
        bytes.resize(self.frame_bytes, 0);
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dicom::tests::ct, pacs::CachedStudy};
    use dicom_core::{DataElement, PrimitiveValue, VR};

    #[test]
    fn loads_cached_bone_eagerly_when_the_available_budget_covers_it() {
        let directory = Arc::new(tempfile::tempdir().unwrap());
        let path = directory.path().join("bone.dcm");
        ct(379, 0.0, 1, "1.2.3.100").write_to_file(&path).unwrap();
        let mut series = super::super::index_study(vec![path], "1.2.3.4.5").unwrap();
        // Exercise policy with the indexed size of a 634-frame CT stack.
        series[0].decoded_bytes = 634 * super::super::memory::MIB;
        let eager = load_cached(&series[0], &directory, 768 * super::super::memory::MIB).unwrap();
        assert!(!eager.series[0].frames[0].deferred());
        let paged = load_cached(&series[0], &directory, 384 * super::super::memory::MIB).unwrap();
        assert!(paged.series[0].frames[0].deferred());
        assert_eq!(
            eager.series[0].frames[0].hu_at(0, 0),
            paged.series[0].frames[0].materialize().unwrap().hu_at(0, 0)
        );
    }

    #[test]
    fn paged_classic_pacs_frames_match_eager_pixels_at_an_odd_stride() {
        let directory = tempfile::tempdir().unwrap();
        let [width, height] = [73, 57];
        let mut paths = Vec::new();
        for index in 0..12 {
            let mut object = ct(380 + index, index as f32, index + 1, "1.2.3.100");
            for (tag, size) in [(Tag(0x28, 0x10), height), (Tag(0x28, 0x11), width)] {
                object.put(DataElement::new(
                    tag,
                    VR::US,
                    PrimitiveValue::from(size as u16),
                ));
            }
            let values: Vec<u16> = (0..width * height)
                .map(|pixel| ((19 * pixel + index as usize * 37) & 4095) as u16)
                .collect();
            object.put(DataElement::new(
                PIXEL_DATA,
                VR::OW,
                PrimitiveValue::U16(values.into()),
            ));
            let path = directory.path().join(format!("{index:02}.dcm"));
            object.write_to_file(&path).unwrap();
            paths.push(path);
        }
        let mut cache = CachedStudy::from_files(directory, paths, "1.2.3.4.5").unwrap();
        let eager = cache.load(None).unwrap();
        cache.series[0].decoded_bytes = usize::MAX;
        let paged = cache.load(None).unwrap();
        for index in [6, 7, 11, 0, 10, 1] {
            let frame = &paged.series[0].frames[index];
            assert!(
                matches!(&frame.pixels, Pixels::Deferred(source) if source.disk.native.is_some())
            );
            let materialized = frame.materialize().unwrap();
            let Pixels::Gray(expected) = &eager.series[0].frames[index].pixels else {
                panic!("expected grayscale")
            };
            let Pixels::Gray(actual) = materialized.pixels else {
                panic!("expected grayscale")
            };
            assert_eq!(frame.dimensions, [width, height]);
            assert_eq!(actual.as_ref(), expected.as_ref());
        }
    }
}
