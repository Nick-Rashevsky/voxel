mod cached;
pub(crate) mod memory;

pub use cached::{DeferredPixels, import_cached};
use cached::{DiskPixels, ObjectInput, SharedArchive};
use memory::{ImageMemory, PageFrames, eager_or_paged, eager_target};

use crate::i18n::{LocalizedError, localized_format, tr};
use crate::study::{SeriesKey, Timestamp, TimestampKind};
use crate::volume::{Geometry, Plane, Volume, VoxelPlane, Window};
use anyhow::{Context, Result, ensure};
use dicom_core::header::HasLength;
use dicom_encoding::transfer_syntax::TransferSyntaxIndex;
use dicom_object::{DefaultDicomObject, InMemDicomObject, OpenFileOptions, Tag};
use dicom_pixeldata::{
    DecodedPixelData, PixelDecoder, PixelRepresentation, Rescale, VoiLutFunction,
};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use eframe::egui::Color32;
use glam::Vec3;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{BufReader, Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use walkdir::WalkDir;

const PIXEL_DATA: Tag = Tag(0x7fe0, 0x0010);

#[derive(Clone)]
pub enum Pixels {
    Gray(Arc<[f32]>),
    Rgb(Vec<Color32>),
    Deferred(DeferredPixels),
}

#[derive(Clone)]
pub struct Frame {
    pub dimensions: [usize; 2],
    pub pixels: Pixels,
    pub geometry: Option<Geometry>,
    pub spacing: Option<[f32; 2]>,
    pub thickness: Option<f32>,
    pub inverse: bool,
    pub window: Option<Window>,
    pub hu: bool,
    pub padding: Option<[f32; 2]>,
}

impl Frame {
    pub fn acquisition_plane(&self) -> Option<Plane> {
        let geometry = self.geometry?;
        let normal = geometry.column.cross(geometry.row).normalize().abs();
        Plane::ALL
            .into_iter()
            .find(|plane| normal[plane.axes().2] > 0.99)
    }

    pub fn grayscale(&self) -> bool {
        match &self.pixels {
            Pixels::Gray(_) => true,
            Pixels::Rgb(_) => false,
            Pixels::Deferred(source) => source.gray,
        }
    }

    pub fn deferred(&self) -> bool {
        matches!(self.pixels, Pixels::Deferred(_))
    }

    pub fn prefetchable(&self) -> bool {
        matches!(&self.pixels, Pixels::Deferred(source) if source.prefetchable())
    }

    pub(crate) fn materialize_shared(&self) -> Result<Arc<Self>> {
        match &self.pixels {
            Pixels::Deferred(source) => source.share(|| self.materialize()),
            _ => Ok(Arc::new(self.clone())),
        }
    }

    pub fn materialize(&self) -> Result<Self> {
        let Pixels::Deferred(source) = &self.pixels else {
            return Ok(self.clone());
        };
        let mut frame = self.clone();
        frame.pixels = source.read(self.dimensions)?;
        Ok(frame)
    }

    pub fn hu_at(&self, x: usize, y: usize) -> Option<f32> {
        match &self.pixels {
            Pixels::Gray(values) if self.hu => {
                let value = values[y * self.dimensions[0] + x];
                (!self
                    .padding
                    .is_some_and(|[low, high]| (low..=high).contains(&value)))
                .then_some(value)
            }
            _ => None,
        }
    }

    pub fn aspect(&self) -> f32 {
        let [sx, sy] = self.spacing.unwrap_or([1.0, 1.0]);
        self.dimensions[0] as f32 * sx / (self.dimensions[1] as f32 * sy)
    }
}

#[derive(Clone, Default)]
pub struct PatientInfo {
    pub name: Option<String>,
    pub id: Option<String>,
    pub born: Option<String>,
    pub sex: Option<String>,
    pub institution: Option<String>,
    pub department: Option<String>,
    pub address: Option<String>,
    pub study_date: Option<String>,
}

impl PatientInfo {
    pub(crate) fn read(object: &InMemDicomObject) -> Self {
        Self {
            name: text(object, Tag(0x0010, 0x0010)).and_then(|name| patient_name(&name)),
            id: text(object, Tag(0x0010, 0x0020)),
            born: text(object, Tag(0x0010, 0x0030)).map(|date| readable_date(&date)),
            sex: text(object, Tag(0x0010, 0x0040)),
            institution: text(object, Tag(0x0008, 0x0080)),
            department: text(object, Tag(0x0008, 0x1040)),
            address: text(object, Tag(0x0008, 0x0081)),
            study_date: text(object, Tag(0x0008, 0x0020)).map(|date| readable_date(&date)),
        }
    }

    pub fn sex_label(&self) -> Option<&str> {
        self.sex.as_deref().map(|sex| match sex {
            "M" => tr("М", "M"),
            "F" => tr("Ж", "F"),
            "O" => tr("Другой", "Other"),
            _ => sex,
        })
    }

    pub(crate) fn fill_missing(&mut self, other: Self) {
        for (current, incoming) in [
            (&mut self.name, other.name),
            (&mut self.id, other.id),
            (&mut self.born, other.born),
            (&mut self.sex, other.sex),
            (&mut self.institution, other.institution),
            (&mut self.department, other.department),
            (&mut self.address, other.address),
            (&mut self.study_date, other.study_date),
        ] {
            if current.is_none() {
                *current = incoming;
            }
        }
    }
}

pub fn patient_name(value: &str) -> Option<String> {
    value
        .split('=')
        .map(|component| {
            component
                .split('^')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .find(|value| !value.is_empty())
}

pub fn readable_date(date: &str) -> String {
    if date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("{}.{}.{}", &date[6..], &date[4..6], &date[..4])
    } else {
        date.into()
    }
}

pub struct Series {
    pub incomplete: bool,
    pub title: String,
    pub study: String,
    pub study_id: Option<String>,
    pub number: Option<i32>,
    pub key: SeriesKey,
    pub frame_of_reference: Option<String>,
    pub anatomy: String,
    pub recorded: Option<Timestamp>,
    pub patient: PatientInfo,
    pub modality: String,
    pub frames: Vec<Frame>,
    pub window: Window,
    pub fill: f32,
    pub value_magnitude: f32,
    pub frame_ms: f32,
}

impl Series {
    pub fn title_label(&self) -> &str {
        series_description(&self.title)
    }

    pub fn volume(&self) -> Result<Volume> {
        self.volume_while(|| true)
    }

    pub(crate) fn volume_while(&self, running: impl Fn() -> bool) -> Result<Volume> {
        ensure!(
            !self.incomplete,
            LocalizedError("Серия загружена не полностью", "Incomplete series")
        );
        let cancelled = LocalizedError("Реконструкция отменена", "Reconstruction cancelled");
        ensure!(running(), cancelled);
        let first = self.frames.first().context(LocalizedError(
            "В серии нет кадров",
            "This series has no frames",
        ))?;
        let mut ordered = Vec::new();
        ordered.try_reserve_exact(self.frames.len())?;
        let mut deferred = 0usize;
        for frame in &self.frames {
            ensure!(
                frame.dimensions == first.dimensions && frame.inverse == first.inverse,
                LocalizedError(
                    "Размеры или полярность кадров различаются",
                    "Frame dimensions or polarity differ"
                )
            );
            ensure!(
                frame.grayscale(),
                LocalizedError(
                    "Реконструкция доступна для монохромных пространственных серий",
                    "Reconstruction requires a grayscale spatial series"
                )
            );
            let geometry = frame.geometry.context(LocalizedError(
                "В кадрах отсутствует пространственная геометрия DICOM",
                "The frames have no DICOM spatial geometry",
            ))?;
            ordered.push((geometry, frame));
            deferred += usize::from(frame.deferred());
        }
        let delta = Volume::order_slices(first.dimensions, &mut ordered)?;
        let frame_bytes = first.dimensions[0]
            .saturating_mul(first.dimensions[1])
            .saturating_mul(size_of::<f32>());
        let check_memory = |remaining: usize| -> Result<()> {
            let needs = frame_bytes.saturating_mul(remaining.saturating_add(2));
            if remaining > 0
                && let Some(available) = memory::available_memory()
            {
                ensure!(
                    needs <= available,
                    LocalizedError(
                        "Не хватает доступной памяти для построения объёма. Исходные кадры доступны в 2D",
                        "Insufficient available memory to assemble the volume. Source frames are available in 2D."
                    )
                );
            }
            Ok(())
        };
        check_memory(deferred)?;
        let had_deferred = deferred != 0;
        let mut low = f32::INFINITY;
        let mut magnitude = self.value_magnitude;
        let mut slices = Vec::new();
        slices.try_reserve_exact(ordered.len())?;
        let origin = ordered[0].0;
        for (_, frame) in ordered {
            ensure!(running(), cancelled);
            let loaded = if frame.deferred() {
                if deferred % 32 == 0 {
                    check_memory(deferred)?;
                }
                let loaded = frame.materialize()?;
                deferred -= 1;
                Some(loaded)
            } else {
                None
            };
            let Pixels::Gray(pixels) = &loaded.as_ref().unwrap_or(frame).pixels else {
                anyhow::bail!("DICOM pixel decoder returned a different pixel format");
            };
            ensure!(
                pixels.len() == frame_bytes / size_of::<f32>(),
                LocalizedError(
                    "Размер данных среза DICOM неверен",
                    "Invalid DICOM slice data size"
                )
            );
            if had_deferred {
                let (min, max) = gray_range(pixels);
                low = low.min(min);
                magnitude = magnitude.max(min.abs().max(max.abs()));
            }
            slices.push(VoxelPlane {
                values: Arc::clone(pixels),
                hu: frame.hu,
                padding: frame.padding,
            });
        }
        let fill = if had_deferred && low.is_finite() && self.modality != "CT" {
            low
        } else {
            self.fill
        };
        Ok(Volume::from_ordered_slices(
            first.dimensions,
            origin,
            delta,
            slices,
            fill,
            magnitude,
        ))
    }
}

pub fn series_description(value: &str) -> &str {
    if value.is_empty() {
        tr("Серия без описания", "Untitled series")
    } else {
        value
    }
}

pub fn study_description(value: &str) -> &str {
    if value.is_empty() {
        tr("Исследование без описания", "Untitled study")
    } else {
        value
    }
}

#[derive(Default)]
pub struct Library {
    pub series: Vec<Arc<Series>>,
    pub skipped: usize,
    issue: Option<String>,
}

pub struct IndexedSeries<T = PathBuf> {
    pub key: SeriesKey,
    pub title: String,
    pub study: String,
    pub study_id: Option<String>,
    pub number: Option<i32>,
    pub anatomy: String,
    pub recorded: Option<Timestamp>,
    pub patient: PatientInfo,
    pub modality: String,
    pub frames: usize,
    pub decoded_bytes: usize,
    pub paths: Vec<T>,
}

// Some exporters encode File Meta Information Version (0002,0001) as ASCII.
// Normalize that exact variant for the parser while keeping the source bytes intact.
fn read_object_with(options: OpenFileOptions, mut source: impl Read) -> Result<DefaultDicomObject> {
    let mut prefix = Vec::with_capacity(160);
    source.by_ref().take(160).read_to_end(&mut prefix)?;
    let start = if prefix.get(..4) == Some(b"DICM") {
        0
    } else {
        128
    };
    if let Some(meta) = prefix.get_mut(start..start + 32)
        && meta[..12] == *b"DICM\x02\0\0\0UL\x04\0"
        && meta[16..] == *b"\x02\0\x01\0OB\0\0\x04\0\0\x000 1\0"
    {
        let group_len = u32::from_le_bytes(meta[12..16].try_into().unwrap());
        if group_len >= 16 {
            meta[12..16].copy_from_slice(&(group_len - 2).to_le_bytes());
            meta[24..30].copy_from_slice(&[2, 0, 0, 0, 0, 1]);
            prefix.drain(start + 30..start + 32);
        }
    }
    Ok(options.from_reader(Cursor::new(prefix).chain(source))?)
}

pub(crate) fn read_object(source: impl Read) -> Result<DefaultDicomObject> {
    read_object_with(OpenFileOptions::new(), source)
}

fn read_header(source: impl Read) -> Result<DefaultDicomObject> {
    read_object_with(OpenFileOptions::new().read_until(PIXEL_DATA), source)
}

fn read_file(
    path: &Path,
    read: impl FnOnce(File) -> Result<DefaultDicomObject>,
) -> Result<DefaultDicomObject> {
    File::open(path).map_err(anyhow::Error::from).and_then(read)
}

pub(crate) fn cache_identity(path: &Path, expected: &str) -> Result<(String, String)> {
    // Validate encoded lengths without materializing pixel data.
    crate::vault::validate(File::open(path)?, &crate::vault::Progress::default())?;
    let object = read_file(path, read_header)?;
    let study = required_text(&object, Tag(0x20, 0xd), "Study UID")?;
    let series = required_text(&object, Tag(0x20, 0xe), "Series UID")?;
    let sop = required_text(&object, Tag(8, 0x18), "SOP UID")?;
    ensure!(
        study == expected
            && crate::pacs::valid_uid(&series)
            && crate::pacs::valid_uid(&sop)
            && object.meta().media_storage_sop_instance_uid() == sop
            && object.meta().media_storage_sop_class_uid()
                == required_text(&object, Tag(8, 0x16), "SOP class")?,
        "Invalid cached object identity"
    );
    Ok((series, sop))
}

pub fn index_study(paths: Vec<PathBuf>, study_uid: &str) -> Result<Vec<IndexedSeries>> {
    let mut groups = BTreeMap::new();
    let mut seen = HashSet::new();
    for path in paths {
        // Stop before Pixel Data. Opening the study inventory keeps even large instances on disk.
        let object = read_file(&path, read_header)?;
        let study = required_text(&object, Tag(0x0020, 0x000d), "Study Instance UID")?;
        ensure!(
            study == study_uid,
            "{}",
            tr(
                "PACS вернул объект другого исследования",
                "PACS returned an object from a different study"
            )
        );
        if integer::<u32>(&object, Tag(0x0028, 0x0010)).unwrap_or(0) == 0
            || integer::<u32>(&object, Tag(0x0028, 0x0011)).unwrap_or(0) == 0
        {
            continue;
        }
        if !seen.insert(required_text(
            &object,
            Tag(0x0008, 0x0018),
            "SOP Instance UID",
        )?) {
            continue;
        }
        let key = SeriesKey {
            study,
            series: required_text(&object, Tag(0x0020, 0x000e), "Series Instance UID")?,
        };
        push_index(&mut groups, key, &object, path);
    }
    Ok(groups.into_values().collect())
}

fn push_index<T>(
    groups: &mut BTreeMap<SeriesKey, IndexedSeries<T>>,
    key: SeriesKey,
    object: &DefaultDicomObject,
    location: T,
) {
    let entry = groups.entry(key.clone()).or_insert_with(|| IndexedSeries {
        key,
        title: text(object, Tag(8, 0x103e)).unwrap_or_default(),
        study: text(object, Tag(8, 0x1030)).unwrap_or_default(),
        study_id: text(object, Tag(0x20, 0x10)),
        number: integer(object, Tag(0x20, 0x11)),
        anatomy: anatomy(object, None, None).unwrap_or_default(),
        recorded: None,
        patient: PatientInfo::default(),
        modality: text(object, Tag(8, 0x60)).unwrap_or_else(|| "OT".into()),
        frames: 0,
        decoded_bytes: 0,
        paths: Vec::new(),
    });
    entry.patient.fill_missing(PatientInfo::read(object));
    if let Some(stamp) = recorded(object, &[])
        && entry
            .recorded
            .as_ref()
            .is_none_or(|old| stamp.should_replace(old))
    {
        entry.recorded = Some(stamp);
    }
    let frames = integer::<usize>(object, Tag(0x28, 8)).unwrap_or(1);
    let rows = integer::<usize>(object, Tag(0x28, 0x10)).unwrap_or(0);
    let cols = integer::<usize>(object, Tag(0x28, 0x11)).unwrap_or(0);
    entry.frames = entry.frames.saturating_add(frames);
    entry.decoded_bytes = entry.decoded_bytes.saturating_add(
        rows.saturating_mul(cols)
            .saturating_mul(frames)
            .saturating_mul(4),
    );
    entry.paths.push(location);
}

pub enum ObjectLocation {
    File(PathBuf),
    Zip(Arc<PathBuf>, usize),
}

impl ObjectLocation {
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path) => path,
            Self::Zip(path, _) => path,
        }
    }
}

pub fn index_folder(
    path: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<IndexedSeries<ObjectLocation>>> {
    // Check the root explicitly so a missing or unreadable folder differs from an empty one.
    std::fs::read_dir(path)?;
    let mut groups = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut register = |object: DefaultDicomObject, location| {
        let uid = |tag| text(&object, tag).filter(|value| valid_uid(value));
        let (Some(study), Some(series), Some(sop), Some(class)) = (
            uid(Tag(0x20, 0xd)),
            uid(Tag(0x20, 0xe)),
            uid(Tag(8, 0x18)),
            uid(Tag(8, 0x16)),
        ) else {
            return;
        };
        if object.meta().media_storage_sop_instance_uid() != sop
            || object.meta().media_storage_sop_class_uid() != class
            || [Tag(0x28, 0x10), Tag(0x28, 0x11)]
                .iter()
                .any(|&tag| integer::<u32>(&object, tag).unwrap_or(0) == 0)
            || !TransferSyntaxRegistry
                .get(object.meta().transfer_syntax())
                .is_some_and(|syntax| syntax.can_decode_all())
        {
            return;
        }
        let key = SeriesKey { study, series };
        if seen.insert((key.clone(), sop)) {
            push_index(&mut groups, key, &object, location);
        }
    };
    for file in WalkDir::new(path)
        .follow_root_links(true)
        .follow_links(false)
        .sort_by_file_name()
    {
        if cancel.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let Ok(file) = file else { continue };
        if !file.file_type().is_file() || is_index(file.path()) {
            continue;
        }
        if is_zip(file.path()) {
            let Ok(mut archive) = open_zip(file.path()) else {
                continue;
            };
            let source = Arc::new(file.into_path());
            for index in 0..archive.len() {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Vec::new());
                }
                if let Ok(entry) = archive.by_index(index)
                    && dicom_zip_entry(&entry)
                    && let Ok(object) = read_header(entry)
                {
                    register(object, ObjectLocation::Zip(Arc::clone(&source), index));
                }
            }
        } else if let Ok(object) = read_file(file.path(), read_header) {
            register(object, ObjectLocation::File(file.into_path()));
        }
    }
    Ok(groups.into_values().collect())
}

pub fn load_indexed<'a>(
    locations: impl Iterator<Item = &'a ObjectLocation> + Clone,
    requested: Option<SeriesKey>,
) -> Result<Library> {
    eager_or_paged(
        || load_indexed_with_mode(locations.clone(), requested.clone(), false),
        || load_indexed_with_mode(locations.clone(), requested.clone(), true),
    )
}

fn load_indexed_with_mode<'a>(
    locations: impl Iterator<Item = &'a ObjectLocation>,
    requested: Option<SeriesKey>,
    paged: bool,
) -> Result<Library> {
    let mut loader = Loader::for_source(requested, paged);
    let mut archive_cache: Option<(&PathBuf, SharedArchive)> = None;
    for location in locations {
        let result = (|| -> Result<()> {
            let source = match location {
                ObjectLocation::File(path) => ObjectInput::file(path.to_owned(), None),
                ObjectLocation::Zip(path, index) => {
                    if archive_cache
                        .as_ref()
                        .is_none_or(|(open, _)| *open != path.as_ref())
                    {
                        archive_cache = Some((path.as_ref(), shared_zip(path)?));
                    }
                    let archive = &archive_cache.as_ref().unwrap().1;
                    ObjectInput::Zip(Arc::clone(archive), *index)
                }
            };
            loader.import_object(source, paged)
        })();
        if let Err(error) = result {
            loader.skip_decode(error)?;
        }
    }
    loader.finish()
}

#[derive(Default)]
pub struct Loader {
    groups: BTreeMap<SeriesKey, SeriesBuilder>,
    objects: HashSet<String>,
    used_bytes: usize,
    eager_target: Option<usize>,
    requested: Option<SeriesKey>,
    skipped: usize,
    first_error: Option<String>,
}

struct SeriesBuilder {
    title: String,
    study: String,
    study_id: Option<String>,
    number: Option<i32>,
    key: SeriesKey,
    anatomy: String,
    recorded: Option<Timestamp>,
    patient: PatientInfo,
    modality: String,
    instances: Vec<(i32, String, Vec<Frame>)>,
    frame_of_reference: Option<String>,
    mixed_geometry: bool,
    frame_ms: f32,
}

pub fn import_paths(paths: &[PathBuf], requested: Option<SeriesKey>) -> Result<Library> {
    eager_or_paged(
        || import_paths_with_mode(paths, requested.clone(), false),
        || import_paths_with_mode(paths, requested.clone(), true),
    )
}

fn import_paths_with_mode(
    paths: &[PathBuf],
    requested: Option<SeriesKey>,
    paged: bool,
) -> Result<Library> {
    let mut loader = Loader::for_source(requested, paged);
    for path in paths {
        for entry in WalkDir::new(path).follow_links(false).sort_by_file_name() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    loader.skip(error.to_string());
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            let result = if is_zip(&path) {
                import_zip(&path, &mut loader, paged)
            } else if !is_index(&path) {
                loader.import_object(ObjectInput::file(path, None), paged)
            } else {
                continue;
            };
            if let Err(error) = result {
                loader.skip_decode(error)?;
            }
        }
    }
    loader.finish()
}

pub fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

pub fn is_index(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("DICOMDIR"))
}

pub(crate) fn open_zip(path: &Path) -> Result<zip::ZipArchive<BufReader<File>>> {
    Ok(zip::ZipArchive::new(BufReader::new(File::open(path)?))?)
}

pub(crate) fn dicom_zip_entry(entry: &zip::read::ZipFile<'_, BufReader<File>>) -> bool {
    entry.is_file()
        && !entry.is_symlink()
        && !entry.name().starts_with("__MACOSX/")
        && !is_index(Path::new(entry.name()))
}

fn shared_zip(path: &Path) -> Result<SharedArchive> {
    let archive = open_zip(path).context(LocalizedError("Ошибка ZIP", "ZIP error"))?;
    Ok(Arc::new(Mutex::new(archive)))
}

fn import_zip(path: &Path, loader: &mut Loader, paged: bool) -> Result<()> {
    let archive = shared_zip(path)?;
    let count = archive.lock().unwrap().len();
    for index in 0..count {
        let source = ObjectInput::Zip(Arc::clone(&archive), index);
        if let Err(error) = loader.import_object(source, paged) {
            loader.skip_decode(error)?;
        }
    }
    Ok(())
}

impl Loader {
    fn for_source(requested: Option<SeriesKey>, paged: bool) -> Self {
        Self {
            requested,
            eager_target: (!paged).then(eager_target),
            ..Self::default()
        }
    }

    fn import_object(&mut self, source: ObjectInput, paged: bool) -> Result<()> {
        let object = source.read(|reader, length| {
            if paged {
                read_header(reader)
            } else {
                if let Some(target) = self.eager_target
                    && length > target.saturating_sub(self.used_bytes) as u64
                {
                    return Err(PageFrames.into());
                }
                read_object(reader)
            }
        })?;
        if let Some(object) = object {
            self.push_object(object, paged.then_some(source))?;
        }
        Ok(())
    }

    pub fn object(&mut self, object: DefaultDicomObject) -> Result<()> {
        self.push_object(object, None)
    }

    fn push_object(
        &mut self,
        object: DefaultDicomObject,
        location: Option<ObjectInput>,
    ) -> Result<()> {
        let key = SeriesKey {
            study: required_text(&object, Tag(0x0020, 0x000d), "Study Instance UID")?,
            series: required_text(&object, Tag(0x0020, 0x000e), "Series Instance UID")?,
        };
        if self
            .requested
            .as_ref()
            .is_some_and(|requested| *requested != key)
        {
            return Ok(());
        }
        let sop = required_text(&object, Tag(0x0008, 0x0018), "SOP Instance UID")?;
        if self.objects.contains(&sop) {
            return Ok(());
        }
        let rows = integer::<usize>(&object, Tag(0x0028, 0x0010)).unwrap_or(0);
        let columns = integer::<usize>(&object, Tag(0x0028, 0x0011)).unwrap_or(0);
        let count = integer::<usize>(&object, Tag(0x0028, 0x0008)).unwrap_or(1);
        let samples = integer::<usize>(&object, Tag(0x0028, 0x0002)).unwrap_or(0);
        let bits = integer::<usize>(&object, Tag(0x0028, 0x0100)).unwrap_or(0);
        let dimensions = [columns, rows];

        let encoded = if location.is_none() {
            let pixels = object.element_opt(PIXEL_DATA)?.context(LocalizedError(
                "Объект не содержит поддерживаемых пиксельных данных",
                "The object contains no supported pixel data",
            ))?;
            pixels.value().fragments().map_or_else(
                || pixels.length().get().unwrap_or(0) as usize,
                |fragments| {
                    fragments
                        .iter()
                        .map(Vec::len)
                        .fold(0_usize, usize::saturating_add)
                },
            )
        } else {
            0
        };
        let memory = ImageMemory::estimate([columns, rows, count], samples, bits, encoded)?;
        let resident = if location.is_some() {
            count.saturating_mul(size_of::<Frame>())
        } else {
            memory.resident
        };
        let decoded = if location.is_none() {
            if self
                .eager_target
                .is_some_and(|target| memory.peak(self.used_bytes) > target)
            {
                return Err(PageFrames.into());
            }
            let decoded = object.decode_pixel_data().context(LocalizedError(
                "Не удалось декодировать пиксельные данные",
                "Could not decode pixel data",
            ))?;
            validate_decoded(&decoded, dimensions, count)?;
            Some(decoded)
        } else {
            None
        };
        let photo = match &decoded {
            Some(image) => image.photometric_interpretation().to_string(),
            None => required_text(&object, Tag(0x0028, 0x0004), "Photometric Interpretation")?,
        };
        let mono = matches!(photo.as_str(), "MONOCHROME1" | "MONOCHROME2");
        let disk = if let Some(source) = location {
            let transfer = object.meta().transfer_syntax();
            ensure!(
                TransferSyntaxRegistry
                    .get(transfer)
                    .is_some_and(|syntax| syntax.can_decode_all()),
                LocalizedError(
                    "Неподдерживаемый синтаксис передачи",
                    "Unsupported transfer syntax"
                )
            );
            Some(Arc::new(DiskPixels::open(
                source, &object, dimensions, count, mono,
            )?))
        } else {
            None
        };
        let window = decoded
            .as_ref()
            .and_then(|value| value.window().ok().flatten())
            .unwrap_or_default();
        let shared = child(&object, Tag(0x5200, 0x9229));
        let per_frame = object
            .element_opt(Tag(0x5200, 0x9230))?
            .and_then(|e| e.items())
            .unwrap_or_default();
        let functions = decoded
            .as_ref()
            .and_then(|image| image.voi_lut_function().ok().flatten())
            .unwrap_or_default();
        let modality = text(&object, Tag(0x0008, 0x0060)).unwrap_or_else(|| "OT".into());
        let classic_ct =
            text(&object, Tag(0x0008, 0x0016)).as_deref() == Some("1.2.840.10008.5.1.4.1.1.2");
        let image_type = text(&object, Tag(0x0008, 0x0008)).unwrap_or_default();
        let original_ct = classic_ct
            && image_type.split('\\').next() == Some("ORIGINAL")
            && !image_type
                .split('\\')
                .any(|value| value.eq_ignore_ascii_case("LOCALIZER"));
        let stored_padding = integer::<i32>(&object, Tag(0x0028, 0x0120)).map(|value| {
            let end = integer::<i32>(&object, Tag(0x0028, 0x0121)).unwrap_or(value);
            [value, end]
        });
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(count)
            .context("DICOM frame metadata allocation")?;
        for frame in 0..count {
            let per_frame = per_frame.get(frame);
            let transform = per_frame
                .and_then(|frame| child(frame, Tag(0x0028, 0x9145)))
                .or_else(|| shared.and_then(|group| child(group, Tag(0x0028, 0x9145))))
                .unwrap_or(&object);
            let parameter = |tag| {
                transform
                    .element_opt(tag)
                    .ok()
                    .flatten()
                    .and_then(|e| e.to_float64().ok())
                    .filter(|value| value.is_finite())
            };
            let slope = parameter(Tag(0x0028, 0x1053)).filter(|slope| *slope != 0.0);
            let intercept = parameter(Tag(0x0028, 0x1052));
            let calibration = Rescale {
                slope: slope.unwrap_or(1.0),
                intercept: intercept.unwrap_or(0.0),
            };
            let pixels = if let Some(disk) = &disk {
                Pixels::Deferred(DeferredPixels::new(disk, frame as u32, mono, calibration))
            } else {
                decoded_frame(
                    decoded.as_ref().unwrap(),
                    dimensions,
                    frame as u32,
                    mono,
                    calibration,
                )?
            };
            let spacing = frame_values::<2>(
                &object,
                per_frame,
                shared,
                Tag(0x0028, 0x9110),
                Tag(0x0028, 0x0030),
            )
            .and_then(|[row, column]| {
                ((0.0001..=200.0).contains(&row) && (0.0001..=200.0).contains(&column))
                    .then_some([column, row])
            });
            let geometry = spacing
                .and_then(|spacing| geometry(&object, per_frame, shared, spacing, count == 1));
            let window = window
                .get(frame)
                .or_else(|| window.first())
                .map(|w| Window {
                    width: w.width as f32,
                    center: w.center as f32,
                    function: functions
                        .get(frame)
                        .or_else(|| functions.first())
                        .copied()
                        .unwrap_or(VoiLutFunction::Linear),
                })
                .filter(|w| w.width > 0.0 && w.width.is_finite() && w.center.is_finite())
                .or_else(|| {
                    disk.as_ref()
                        .and_then(|_| header_window(&object, per_frame, shared))
                });
            let unit = text(transform, Tag(0x0028, 0x1054));
            let hu = mono
                && modality == "CT"
                && slope.is_some()
                && intercept.is_some()
                && unit
                    .as_ref()
                    .map_or(original_ct, |value| value.eq_ignore_ascii_case("HU"));
            let padding = stored_padding.map(|[a, b]| {
                let [a, b] = [a, b].map(|value| calibration.apply(f64::from(value)) as f32);
                [a.min(b), a.max(b)]
            });
            frames.push(Frame {
                dimensions: [columns, rows],
                pixels,
                geometry,
                spacing,
                thickness: frame_values::<1>(
                    &object,
                    per_frame,
                    shared,
                    Tag(0x0028, 0x9110),
                    Tag(0x0018, 0x0050),
                )
                .map(|[value]| value)
                .filter(|value| value.is_finite() && *value > 0.0),
                inverse: mono && (photo == "MONOCHROME1" || text(&object, Tag(0x2050, 0x0020)).as_deref() == Some("INVERSE")),
                window,
                hu,
                padding,
            });
        }
        let reference = text(&object, Tag(0x0020, 0x0052));
        let order = integer::<i32>(&object, Tag(0x0020, 0x0013)).unwrap_or(i32::MAX);
        let frame_ms = object
            .element_opt(Tag(0x0018, 0x1063))
            .ok()
            .flatten()
            .and_then(|e| e.to_float32().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(100.0);
        let group = self
            .groups
            .entry(key.clone())
            .or_insert_with(|| SeriesBuilder {
                title: text(&object, Tag(0x0008, 0x103e)).unwrap_or_default(),
                study: text(&object, Tag(0x0008, 0x1030)).unwrap_or_default(),
                study_id: None,
                number: None,
                key,
                anatomy: String::new(),
                recorded: None,
                patient: PatientInfo::default(),
                modality,
                instances: Vec::new(),
                frame_of_reference: reference.clone(),
                mixed_geometry: false,
                frame_ms,
            });
        group.patient.fill_missing(PatientInfo::read(&object));
        if group.study_id.is_none() {
            group.study_id = text(&object, Tag(0x0020, 0x0010));
        }
        group.number = group
            .number
            .or_else(|| integer(&object, Tag(0x0020, 0x0011)));
        if group.anatomy.is_empty() {
            group.anatomy = anatomy(&object, shared, per_frame.first()).unwrap_or_default();
        }
        if let Some(stamp) = recorded(&object, per_frame)
            && group
                .recorded
                .as_ref()
                .is_none_or(|old| stamp.should_replace(old))
        {
            group.recorded = Some(stamp);
        }
        group.mixed_geometry |= group.frame_of_reference != reference;
        self.objects.insert(sop.clone());
        group.instances.push((order, sop, frames));
        self.used_bytes = self.used_bytes.saturating_add(resident);
        Ok(())
    }

    pub fn skip_decode(&mut self, error: anyhow::Error) -> Result<()> {
        if error.is::<PageFrames>() {
            return Err(error);
        }
        self.skip(format!("{error:#}"));
        Ok(())
    }

    pub fn skip(&mut self, issue: impl Into<String>) {
        self.skipped += 1;
        if self.first_error.is_none() {
            self.first_error = Some(issue.into());
        }
    }

    pub fn finish(self) -> Result<Library> {
        ensure!(
            !self.groups.is_empty(),
            "{}",
            localized_format!(
                "Нет читаемых изображений DICOM. {}",
                "No readable DICOM images. {}",
                self.first_error
                    .as_deref()
                    .unwrap_or(tr("Проверьте выбранные файлы", "Check the selected files"))
            )
        );
        let series = self
            .groups
            .into_values()
            .map(SeriesBuilder::finish)
            .map(Arc::new)
            .collect::<Vec<_>>();
        let mut library = Library {
            series,
            skipped: self.skipped,
            issue: self.first_error,
        };
        for series in &mut library.series {
            let series = Arc::get_mut(series).expect("newly loaded series");
            if series.frames[0].deferred()
                && series.frames[0].window.is_none()
                && let Ok(frame) = series.frames[series.frames.len() / 2].materialize()
                && let Pixels::Gray(values) = &frame.pixels
            {
                let (low, high) = gray_range(values);
                series.window = gray_window(low, high);
            }
        }
        Ok(library)
    }
}

impl Library {
    pub fn summary(&self) -> String {
        if self.skipped == 0 {
            return localized_format!(
                "Загружено серий · {}",
                "Series loaded · {}",
                self.series.len()
            );
        }
        localized_format!(
            "Загружено серий · {}  |  Пропущено · {}  |  {}",
            "Series loaded · {}  |  Skipped · {}  |  {}",
            self.series.len(),
            self.skipped,
            self.issue.as_deref().unwrap_or_default()
        )
    }
}

impl SeriesBuilder {
    fn finish(mut self) -> Series {
        self.instances.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut frames: Vec<_> = self
            .instances
            .into_iter()
            .flat_map(|(_, _, frames)| frames)
            .collect();
        if self.mixed_geometry {
            for frame in &mut frames {
                frame.geometry = None;
            }
        }
        let mut low = f32::INFINITY;
        let mut high = f32::NEG_INFINITY;
        for frame in &frames {
            if let Pixels::Gray(values) = &frame.pixels {
                for &value in values.iter() {
                    low = low.min(value);
                    high = high.max(value);
                }
            }
        }
        let fallback = gray_window(low, high);
        let window = frames
            .first()
            .and_then(|frame| frame.window)
            .unwrap_or(fallback);
        let fill = if self.modality == "CT" {
            -1024.0
        } else if low.is_finite() {
            low
        } else {
            0.0
        };
        Series {
            incomplete: false,
            title: self.title,
            study: self.study,
            study_id: self.study_id,
            number: self.number,
            key: self.key,
            frame_of_reference: self.frame_of_reference.filter(|_| !self.mixed_geometry),
            anatomy: self.anatomy,
            recorded: self.recorded,
            patient: self.patient,
            modality: self.modality,
            frames,
            window,
            fill,
            value_magnitude: if low.is_finite() && high.is_finite() {
                low.abs().max(high.abs())
            } else {
                0.0
            },
            frame_ms: self.frame_ms,
        }
    }
}

fn stored_sample(word: u16, bits: u16, shift: u16, signed: bool) -> i32 {
    let mask = (1_i32 << bits) - 1;
    let raw = i32::from(word >> shift) & mask;
    let sign = 1_i32 << (bits - 1);
    if signed { (raw ^ sign) - sign } else { raw }
}

#[derive(Clone, Copy)]
struct GrayLayout {
    allocated: u16,
    bits: u16,
    shift: u16,
    signed: bool,
}

impl GrayLayout {
    fn new(allocated: u16, bits: u16, high: u16, samples: u16, signed: bool) -> Result<Self> {
        ensure!(
            matches!(allocated, 8 | 16)
                && bits > 0
                && high < allocated
                && high + 1 >= bits
                && samples == 1,
            LocalizedError(
                "Неподдерживаемое расположение битов DICOM",
                "Unsupported DICOM bit layout"
            )
        );
        Ok(Self {
            allocated,
            bits,
            shift: high + 1 - bits,
            signed,
        })
    }

    fn from_object(object: &DefaultDicomObject) -> Result<Self> {
        let attribute = |element| integer::<u16>(object, Tag(0x28, element)).unwrap_or(0);
        Self::new(
            attribute(0x100),
            attribute(0x101),
            attribute(0x102),
            attribute(2),
            attribute(0x103) == 1,
        )
    }

    fn convert(self, data: &[u8], little_endian: bool, map: Rescale) -> Result<Vec<f32>> {
        let transform = |word| {
            let value = f64::from(stored_sample(word, self.bits, self.shift, self.signed));
            map.apply(value) as f32
        };
        let mut values = Vec::new();
        values
            .try_reserve_exact(data.len() / usize::from(self.allocated / 8))
            .context("DICOM pixel allocation")?;
        if self.allocated == 8 {
            values.extend(data.iter().map(|&byte| transform(u16::from(byte))));
        } else {
            let word = if little_endian {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            values.extend(
                data.chunks_exact(2)
                    .map(|bytes| transform(word([bytes[0], bytes[1]]))),
            );
        }
        Ok(values)
    }
}

fn validate_decoded(
    image: &DecodedPixelData<'_>,
    [columns, rows]: [usize; 2],
    frames: usize,
) -> Result<()> {
    ensure!(
        image.columns() as usize == columns
            && image.rows() as usize == rows
            && image.number_of_frames() as usize == frames,
        LocalizedError(
            "Размеры декодированных данных не совпадают с заголовком",
            "Decoded dimensions do not match the header"
        )
    );
    Ok(())
}

fn gray_pixels(values: Vec<f32>, [columns, rows]: [usize; 2]) -> Result<Pixels> {
    ensure!(
        values.len() == rows * columns && values.iter().all(|value| value.is_finite()),
        LocalizedError("Некорректные пиксельные значения", "Invalid pixel values")
    );
    Ok(Pixels::Gray(values.into()))
}

fn decoded_frame(
    image: &DecodedPixelData<'_>,
    dimensions: [usize; 2],
    frame: u32,
    mono: bool,
    calibration: Rescale,
) -> Result<Pixels> {
    if mono {
        let layout = GrayLayout::new(
            image.bits_allocated(),
            image.bits_stored(),
            image.high_bit(),
            image.samples_per_pixel(),
            image.pixel_representation() == PixelRepresentation::Signed,
        )?;
        let data = image.frame_data(frame)?;
        gray_pixels(
            layout.convert(data, cfg!(target_endian = "little"), calibration)?,
            dimensions,
        )
    } else {
        let image = image.to_dynamic_image(frame)?.into_rgb8();
        Ok(Pixels::Rgb(
            image
                .pixels()
                .map(|p| Color32::from_rgb(p[0], p[1], p[2]))
                .collect(),
        ))
    }
}

fn header_window(
    object: &InMemDicomObject,
    frame: Option<&InMemDicomObject>,
    shared: Option<&InMemDicomObject>,
) -> Option<Window> {
    let group = Tag(0x28, 0x9132);
    for attributes in [
        Some(object),
        frame.and_then(|frame| child(frame, group)),
        shared.and_then(|shared| child(shared, group)),
    ]
    .into_iter()
    .flatten()
    {
        let number = |tag| {
            attributes
                .element_opt(tag)
                .ok()??
                .to_multi_float32()
                .ok()?
                .into_iter()
                .next()
        };
        if let (Some(center), Some(width)) = (number(Tag(0x28, 0x1050)), number(Tag(0x28, 0x1051)))
            && width > 0.0
            && width.is_finite()
            && center.is_finite()
        {
            let function = text(attributes, Tag(0x28, 0x1056))
                .and_then(|value| VoiLutFunction::try_from(value.as_str()).ok())
                .unwrap_or(VoiLutFunction::Linear);
            return Some(Window {
                center,
                width,
                function,
            });
        }
    }
    None
}

fn gray_range(values: &[f32]) -> (f32, f32) {
    values
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), &value| {
            (low.min(value), high.max(value))
        })
}

fn gray_window(low: f32, high: f32) -> Window {
    if low.is_finite() && high.is_finite() {
        Window::linear(low * 0.5 + high * 0.5, (high - low).clamp(1.0, f32::MAX))
    } else {
        Window::linear(128.0, 256.0)
    }
}

fn anatomy(
    object: &InMemDicomObject,
    shared: Option<&InMemDicomObject>,
    frame: Option<&InMemDicomObject>,
) -> Option<String> {
    text(object, Tag(0x0018, 0x0015)).or_else(|| {
        let anatomy_seq = Tag(0x0020, 0x9071);
        let region_seq = Tag(0x0008, 0x2218);
        let item = child(object, region_seq)
            .or_else(|| {
                frame
                    .and_then(|group| child(group, anatomy_seq))
                    .and_then(|group| child(group, region_seq))
            })
            .or_else(|| {
                shared
                    .and_then(|group| child(group, anatomy_seq))
                    .and_then(|group| child(group, region_seq))
            })?;
        text(item, Tag(0x0008, 0x0104))
    })
}

fn recorded(object: &InMemDicomObject, frame_groups: &[InMemDicomObject]) -> Option<Timestamp> {
    let enhanced = frame_groups
        .iter()
        .filter_map(|group| {
            let frame = child(group, Tag(0x0020, 0x9111))?;
            Timestamp::acquisition(&text(frame, Tag(0x0018, 0x9074))?)
        })
        .reduce(|a, b| if b.should_replace(&a) { b } else { a });
    enhanced
        .or_else(|| {
            text(object, Tag(0x0008, 0x002a)).and_then(|value| Timestamp::acquisition(&value))
        })
        .or_else(|| {
            [
                (0x0022, 0x0032, TimestampKind::Acquisition),
                (0x0021, 0x0031, TimestampKind::Series),
                (0x0020, 0x0030, TimestampKind::Study),
            ]
            .into_iter()
            .find_map(|(date, time, kind)| {
                Timestamp::new(
                    &text(object, Tag(0x0008, date))?,
                    text(object, Tag(0x0008, time)).as_deref(),
                    kind,
                )
            })
        })
}

fn integer<T>(object: &InMemDicomObject, tag: Tag) -> Option<T>
where
    T: Clone + num_traits::NumCast + std::str::FromStr<Err = std::num::ParseIntError>,
{
    object.element_opt(tag).ok()??.to_int().ok()
}

fn text(object: &InMemDicomObject, tag: Tag) -> Option<String> {
    let item = object.element_opt(tag).ok()??.to_str().ok()?;
    let item = item.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!item.is_empty()).then(|| item.to_owned())
}

fn required_text(object: &InMemDicomObject, tag: Tag, name: &str) -> Result<String> {
    text(object, tag).with_context(|| localized_format!("Отсутствует {name}", "Missing {name}"))
}

fn valid_uid(value: &str) -> bool {
    value.len() <= 64
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
}

pub fn vault_metadata(input: impl Read) -> Result<crate::vault::Metadata> {
    let object = read_header(input)?;
    let uid = |tag, label| {
        let value = required_text(&object, tag, label)?;
        ensure!(valid_uid(&value), "Invalid DICOM UID");
        Ok::<_, anyhow::Error>(value)
    };
    let field = |group, element| text(&object, Tag(group, element)).unwrap_or_default();
    let sop = uid(Tag(8, 0x18), "SOP Instance UID")?;
    let class = uid(Tag(8, 0x16), "SOP Class UID")?;
    ensure!(
        object.meta().media_storage_sop_instance_uid() == sop
            && object.meta().media_storage_sop_class_uid() == class,
        "DICOM file meta UID mismatch"
    );
    Ok(crate::vault::Metadata {
        study: uid(Tag(0x20, 0xd), "Study Instance UID")?,
        series: uid(Tag(0x20, 0xe), "Series Instance UID")?,
        sop,
        patient_name: field(0x10, 0x10),
        patient_id: field(0x10, 0x20),
        date: field(8, 0x20),
        time: field(8, 0x30),
        area: anatomy(&object, None, None).unwrap_or_default(),
        birth_date: field(0x10, 0x30),
        sex: field(0x10, 0x40),
        description: field(8, 0x1030),
        series_description: field(8, 0x103e),
        modality: field(8, 0x60),
        compressed_pixels: object
            .meta()
            .transfer_syntax()
            .starts_with("1.2.840.10008.1.2.4.")
            || object.meta().transfer_syntax() == "1.2.840.10008.1.2.5",
    })
}

fn child(object: &InMemDicomObject, seq: Tag) -> Option<&InMemDicomObject> {
    object.element_opt(seq).ok()??.items()?.first()
}

fn frame_values<const N: usize>(
    root: &InMemDicomObject,
    frame: Option<&InMemDicomObject>,
    shared: Option<&InMemDicomObject>,
    seq: Tag,
    tag: Tag,
) -> Option<[f32; N]> {
    let values = frame
        .and_then(|p| child(p, seq))
        .or_else(|| shared.and_then(|p| child(p, seq)))
        .unwrap_or(root)
        .element_opt(tag)
        .ok()??
        .to_multi_float32()
        .ok()?;
    let values: [f32; N] = values.try_into().ok()?;
    values.iter().all(|v| v.is_finite()).then_some(values)
}

fn geometry(
    root: &InMemDicomObject,
    frame: Option<&InMemDicomObject>,
    shared: Option<&InMemDicomObject>,
    spacing: [f32; 2],
    single: bool,
) -> Option<Geometry> {
    let position_seq = Tag(0x0020, 0x9113);
    if !single && frame.and_then(|p| child(p, position_seq)).is_none() {
        return None;
    }
    let origin: [f32; 3] = frame_values(root, frame, shared, position_seq, Tag(0x0020, 0x0032))?;
    if origin.iter().any(|v| v.abs() > 100_000.0) {
        return None;
    }
    let [a, b, c, d, e, f] = frame_values(
        root,
        frame,
        shared,
        Tag(0x0020, 0x9116),
        Tag(0x0020, 0x0037),
    )?;
    let column = Vec3::new(a, b, c);
    let row = Vec3::new(d, e, f);
    if (column.length() - 1.0).abs() > 0.002
        || (row.length() - 1.0).abs() > 0.002
        || column.dot(row).abs() > 0.002
    {
        return None;
    }
    let column = column.normalize();
    let row = (row - column * column.dot(row)).normalize();
    Some(Geometry {
        origin: Vec3::from_array(origin),
        column,
        row,
        spacing,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dicom_core::{DataElement, PrimitiveValue, VR, dicom_value};
    use dicom_object::{FileMetaTableBuilder, mem::InMemDicomObject};

    pub(crate) fn ct(sop: u32, z: f32, order: u32, reference: &str) -> DefaultDicomObject {
        let class = "1.2.840.10008.5.1.4.1.1.2";
        let mut object = InMemDicomObject::new_empty();
        for (tag, vr, value) in [
            (Tag(0x0008, 0x0016), VR::UI, class.to_owned()),
            (
                Tag(0x0008, 0x0018),
                VR::UI,
                format!("1.2.826.0.1.3680043.8.98.{sop}"),
            ),
            (Tag(0x0008, 0x0008), VR::CS, "ORIGINAL".into()),
            (Tag(0x0008, 0x0060), VR::CS, "CT".into()),
            (Tag(0x0020, 0x000d), VR::UI, "1.2.3.4.5".into()),
            (Tag(0x0020, 0x000e), VR::UI, "1.2.3.4.5.6".into()),
            (Tag(0x0020, 0x0052), VR::UI, reference.into()),
            (Tag(0x0020, 0x0013), VR::IS, order.to_string()),
            (Tag(0x0020, 0x0032), VR::DS, format!("4\\6\\{z}")),
            (Tag(0x0020, 0x0037), VR::DS, "1\\0\\0\\0\\1\\0".into()),
            (Tag(0x0028, 0x0030), VR::DS, "1.2\\0.7".into()),
            (Tag(0x0028, 0x0004), VR::CS, "MONOCHROME2".into()),
            (Tag(0x0028, 0x1052), VR::DS, "-1024".into()),
            (Tag(0x0028, 0x1053), VR::DS, "2.5".into()),
            (Tag(0x0028, 0x1054), VR::LO, "HU".into()),
        ] {
            object.put_str(tag, vr, value);
        }
        for (element, value) in [
            (2, 1_u16),
            (16, 2),
            (17, 2),
            (256, 16),
            (257, 12),
            (258, 11),
            (259, 1),
        ] {
            object.put(DataElement::new(
                Tag(0x0028, element),
                VR::US,
                PrimitiveValue::from(value),
            ));
        }
        let stored = (z.round() as i32 + 30) as u16;
        object.put(DataElement::new(
            PIXEL_DATA,
            VR::OW,
            dicom_value!(U16, [0xBFFA, stored, 0x07FF, 0x0800]),
        ));
        let object = object
            .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.840.10008.1.2.1"))
            .unwrap();
        file_roundtrip(&object)
    }

    fn file_roundtrip(object: &DefaultDicomObject) -> DefaultDicomObject {
        let mut bytes = Vec::new();
        object.write_all(&mut bytes).unwrap();
        dicom_object::from_reader(std::io::Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn eager_estimate_defers_without_rejecting_large_geometry() {
        use super::memory::MIB;
        let memory = ImageMemory::estimate([512, 512, 1600], 1, 16, 0).unwrap();
        assert!(memory.peak(0) > 1024 * MIB);
        assert!(ImageMemory::estimate([0, 512, 1], 1, 16, 0).is_err());
        let overflow = ImageMemory::estimate(
            [usize::from(u16::MAX), usize::from(u16::MAX), usize::MAX],
            1,
            16,
            0,
        )
        .unwrap();
        assert_eq!(overflow.peak(0), usize::MAX);
    }

    #[test]
    fn archive_restarts_without_losing_previously_opened_slices() {
        use zip::{ZipWriter, write::SimpleFileOptions};
        let file = tempfile::Builder::new().suffix(".zip").tempfile().unwrap();
        let mut archive = ZipWriter::new(file.reopen().unwrap());
        let mut length = 0;
        for (sop, order) in [(301, 1), (302, 2)] {
            archive
                .start_file(format!("{sop}.dcm"), SimpleFileOptions::default())
                .unwrap();
            let mut bytes = Vec::new();
            ct(sop, order as f32, order, "1.2.3.50")
                .write_all(&mut bytes)
                .unwrap();
            length = length.max(bytes.len());
            std::io::Write::write_all(&mut archive, &bytes).unwrap();
        }
        archive.finish().unwrap();

        let loaded = eager_or_paged(
            || {
                let mut loader = Loader {
                    eager_target: Some(length),
                    ..Loader::default()
                };
                let result = import_zip(file.path(), &mut loader, false);
                assert_eq!(loader.objects.len(), 1);
                result?;
                loader.finish()
            },
            || import_paths_with_mode(&[file.path().to_owned()], None, true),
        )
        .unwrap();
        assert_eq!(loaded.skipped, 0);
        assert_eq!(loaded.series[0].frames.len(), 2);
        for frame in &loaded.series[0].frames {
            assert!(frame.deferred());
            assert!(frame.materialize().unwrap().hu_at(0, 0).is_some());
        }
    }

    #[test]
    fn zip_import_retries_as_paged_when_a_multiframe_object_exceeds_the_eager_target() {
        use std::io::Write;
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.zip");
        let count: u32 = 1200;
        let mut image = ct(301, 0.0, 1, "1.2.3.50");
        for tag in [Tag(0x28, 0x10), Tag(0x28, 0x11)] {
            image.put(DataElement::new(tag, VR::US, PrimitiveValue::from(512_u16)));
        }
        image.put_str(Tag(0x28, 8), VR::IS, count.to_string());
        image.put_str(Tag(0x28, 0x1050), VR::DS, "40");
        image.put_str(Tag(0x28, 0x1051), VR::DS, "400");
        let mut header = Vec::new();
        image.write_all(&mut header).unwrap();
        let pixel_offset = header.len() - 8;
        assert_eq!(
            &header[pixel_offset - 12..pixel_offset - 8],
            &[0xe0, 0x7f, 0x10, 0x00]
        );
        let frame_bytes: u32 = 512 * 512 * 2;
        header[pixel_offset - 4..pixel_offset]
            .copy_from_slice(&(frame_bytes * count).to_le_bytes());
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "large.dcm",
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(1)),
        )
        .unwrap();
        zip.write_all(&header[..pixel_offset]).unwrap();
        let mut zeros = vec![0; frame_bytes as usize];
        for _ in 0..count - 1 {
            zip.write_all(&zeros).unwrap();
        }
        zeros[..2].copy_from_slice(&100_u16.to_le_bytes());
        zip.write_all(&zeros).unwrap();
        zip.finish().unwrap();

        let library = import_paths(std::slice::from_ref(&path), None).unwrap();
        assert_eq!(library.series.len(), 1);
        let series = &library.series[0];
        assert_eq!(series.frames.len(), count as usize);
        assert!(series.frames[0].deferred());
        assert!(series.frames.iter().all(Frame::prefetchable));
        let last = series.frames.last().unwrap().materialize().unwrap();
        assert_eq!(last.hu_at(0, 0), Some(-774.0));
        assert_eq!(last.hu_at(1, 0), Some(-1024.0));

        let catalog = crate::catalog::Catalog::from_folder(
            index_folder(directory.path(), &AtomicBool::new(false)).unwrap(),
        );
        let same = catalog
            .source(&series.key)
            .unwrap()
            .load(Some(&series.key))
            .unwrap();
        assert_eq!(same.series[0].frames.len(), count as usize);
        assert_eq!(
            same.series[0].frames[0].materialize().unwrap().hu_at(0, 0),
            Some(-1024.0)
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_zip_error_includes_a_single_archive_context() {
        let file = tempfile::Builder::new().suffix(".zip").tempfile().unwrap();
        let error = import_paths(&[file.path().to_owned()], None).err().unwrap();
        assert_eq!(
            error
                .to_string()
                .matches(tr("Ошибка ZIP", "ZIP error"))
                .count(),
            1
        );
    }

    fn ascii_file_version(object: &DefaultDicomObject) -> Vec<u8> {
        let mut bytes = Vec::new();
        object.write_all(&mut bytes).unwrap();
        assert_eq!(&bytes[144..158], b"\x02\0\x01\0OB\0\0\x02\0\0\0\0\x01");
        let group_size = u32::from_le_bytes(bytes[140..144].try_into().unwrap());
        bytes[140..144].copy_from_slice(&(group_size + 2).to_le_bytes());
        bytes.splice(152..158, *b"\x04\0\0\x000 1\0");
        bytes
    }

    #[test]
    fn reads_ascii_file_meta_version_without_changing_source() {
        let image = ct(200, 0.0, 1, "1.2.3.50");
        let bytes = ascii_file_version(&image);
        assert!(dicom_object::from_reader(bytes.as_slice()).is_err());
        let parsed = read_object(bytes.as_slice()).unwrap();
        assert_eq!(
            parsed.element(PIXEL_DATA).unwrap(),
            image.element(PIXEL_DATA).unwrap()
        );
        assert_eq!(vault_metadata(bytes.as_slice()).unwrap().modality, "CT");
        assert_eq!(&bytes[156..160], b"0 1\0");
    }

    #[test]
    fn folder_catalog_groups_mixed_sources_and_opens_only_selected_series() {
        use std::{fs, io::Write};
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        fs::create_dir(root.join("direct")).unwrap();
        let first = ct(201, 1.0, 1, "1.2.3.50");
        first
            .write_to_file(root.join("direct/image-no-extension"))
            .unwrap();
        fs::write(root.join("document.dcm"), b"Not a DICOM object").unwrap();
        fs::write(root.join("broken.zip"), b"Not a ZIP archive").unwrap();

        let mut second = ct(202, 2.0, 2, "1.2.3.50");
        second.put_str(Tag(0x20, 0xd), VR::UI, "1.2.3.54");
        second.put_str(Tag(0x20, 0xe), VR::UI, "1.2.3.54.1");
        let third = ct(203, 3.0, 3, "1.2.3.50");
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut empty_zip = ZipWriter::new(File::create(root.join("notes.zip")).unwrap());
        empty_zip.start_file("notes.dcm", options).unwrap();
        empty_zip
            .write_all(b"This archive contains no DICOM")
            .unwrap();
        empty_zip.finish().unwrap();
        let mut mixed_zip = ZipWriter::new(File::create(root.join("images.ZIP")).unwrap());
        mixed_zip.start_file("readme.txt", options).unwrap();
        mixed_zip.write_all(b"ignored text").unwrap();
        for (name, object) in [
            ("study/slice.bin", second),
            ("duplicates/slice", first),
            ("study/another.dcm", third),
        ] {
            mixed_zip.start_file(name, options).unwrap();
            mixed_zip.write_all(&ascii_file_version(&object)).unwrap();
        }
        mixed_zip.finish().unwrap();

        let cancel = AtomicBool::new(false);
        let rows = index_folder(root, &cancel).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].frames, 2);
        assert_eq!(rows[1].frames, 1);
        assert!(matches!(rows[0].paths[0], ObjectLocation::File(_)));
        assert!(matches!(rows[0].paths[1], ObjectLocation::Zip(_, _)));
        let directory_study = rows[0].key.clone();
        let archived_study = rows[1].key.clone();
        let catalog = crate::catalog::Catalog::from_folder(rows);
        for (key, frames) in [(directory_study, 2), (archived_study, 1)] {
            let source = catalog.source(&key).unwrap();
            let decoded = source.load(Some(&key)).unwrap();
            assert_eq!(decoded.series.len(), 1);
            assert_eq!(decoded.series[0].key, key);
            assert_eq!(decoded.series[0].frames.len(), frames);
            assert_eq!(decoded.skipped, 0);
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(index_folder(root, &cancel).unwrap().is_empty());
    }

    #[test]
    fn enhanced_frames_use_individual_rescale_and_shared_orientation() {
        use dicom_core::value::DataSetSequence;

        let mut object = ct(5, 0.0, 1, "1.2.3.50");
        object.put_str(Tag(0x0028, 0x0008), VR::IS, "2");
        let sequence = |tag, items| DataElement::new(tag, VR::SQ, DataSetSequence::from(items));
        let mut orientation = InMemDicomObject::new_empty();
        orientation.put_str(Tag(0x0020, 0x0037), VR::DS, r"1\0\0\0\1\0");
        let mut shared = InMemDicomObject::new_empty();
        shared.put(sequence(Tag(0x0020, 0x9116), vec![orientation]));
        object.put(sequence(Tag(0x5200, 0x9229), vec![shared]));
        let frames = [(15, "2", "-100"), (12, "3", "-900")]
            .into_iter()
            .map(|(z, slope, offset)| {
                let mut position = InMemDicomObject::new_empty();
                position.put_str(Tag(0x0020, 0x0032), VR::DS, format!(r"4\6\{z}"));
                let mut rescale = InMemDicomObject::new_empty();
                rescale.put_str(Tag(0x0028, 0x1053), VR::DS, slope);
                rescale.put_str(Tag(0x0028, 0x1052), VR::DS, offset);
                rescale.put_str(Tag(0x0028, 0x1054), VR::LO, "HU");
                let mut frame = InMemDicomObject::new_empty();
                frame.put(sequence(Tag(0x0020, 0x9113), vec![position]));
                frame.put(sequence(Tag(0x0028, 0x9145), vec![rescale]));
                frame
            })
            .collect::<Vec<_>>();
        object.put(sequence(Tag(0x5200, 0x9230), frames));
        object.put(DataElement::new(
            PIXEL_DATA,
            VR::OW,
            dicom_value!(U16, [10, 10, 10, 10, 20, 20, 20, 20]),
        ));
        let mut loader = Loader::default();
        loader.object(file_roundtrip(&object)).unwrap();
        let library = loader.finish().unwrap();
        let series = &library.series[0];
        assert_eq!(series.frames[0].hu_at(0, 0), Some(-80.0));
        assert_eq!(series.frames[1].hu_at(0, 0), Some(-840.0));
        let volume = series.volume().unwrap();
        assert_eq!(volume.slices[0].values[0], -840.0);
        assert_eq!(volume.slices[1].values[0], -80.0);
        assert_eq!(volume.spacing().z, 3.0);
    }

    #[test]
    fn signed_bits_and_rescale_survive_end_to_end_spatial_sorting() {
        let mut loader = Loader::default();
        for (sop, z, order) in [(1, 14.0, 1), (2, 10.0, 3), (3, 12.0, 2)] {
            loader.object(ct(sop, z, order, "1.2.3.50")).unwrap();
        }
        let library = loader.finish().unwrap();
        let series = &library.series[0];
        assert_eq!(series.frames[0].hu_at(0, 0), Some(-1039.0));
        assert_eq!(series.frames[0].hu_at(0, 1), Some(4093.5));
        assert_eq!(series.frames[0].hu_at(1, 1), Some(-6144.0));
        let volume = series.volume().unwrap();
        assert_eq!(volume.size, [2, 2, 3]);
        assert_eq!(volume.voxel_position(Vec3::new(4.0, 6.0, 10.0)), Vec3::ZERO);
        assert_eq!(volume.slices[0].values[1], -924.0);
        assert_eq!(volume.slices[2].values[1], -914.0);
    }

    #[test]
    fn rejects_mixed_frame_references_and_missing_interior_plane() {
        for (cases, common) in [
            (
                [(0.0, "1.2.3.50"), (2.0, "1.2.3.51"), (4.0, "1.2.3.50")],
                false,
            ),
            (
                [(0.0, "1.2.3.50"), (2.0, "1.2.3.50"), (6.0, "1.2.3.50")],
                true,
            ),
            (
                [(0.0, "1.2.3.50"), (0.0, "1.2.3.50"), (2.0, "1.2.3.50")],
                true,
            ),
        ] {
            let mut loader = Loader::default();
            for (i, (z, reference)) in cases.into_iter().enumerate() {
                loader
                    .object(ct(i as u32 + 1, z, i as u32, reference))
                    .unwrap();
            }
            let library = loader.finish().unwrap();
            let series = &library.series[0];
            assert_eq!(series.frame_of_reference.is_some(), common);
            assert_eq!(series.frames.len(), 3);
            assert!(series.volume().is_err());
        }
    }
}
