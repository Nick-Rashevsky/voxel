mod appearance;
#[cfg(not(target_os = "android"))]
mod nav_trace;
#[cfg(not(target_os = "android"))]
mod settings_ui;
#[cfg(not(target_os = "android"))]
mod residency;
mod edit;
mod workflow;
mod export_ui;
mod vault;

use crate::i18n::{Language, app_name, localized_format, tr, window_title};
#[cfg(target_os = "android")]
use crate::volume_engine::settings::RenderDevice;
#[cfg(not(target_os = "android"))]
use crate::volume_engine::{
    backend::{Api, Session},
    settings::{EngineVersion, RenderQuality},
    switching::{Failure as EngineFailure, Startup, Status as EngineStatus},
};
use crate::{
    app_log,
    catalog::{Catalog, ROW_HEIGHT, Source, StudyAction, StudyRow, StudyTable, table_row},
    compare::{ComparisonPane, Grid, ImageTransform, Link, MAX_VIEWPORTS, SlicePosition, SliceView},
    dicom::{self, Library, PatientInfo, Pixels, Series},
    dimse::Retrieval,
    disks::{self, Disk},
    image_view::{ImageView, fit_size, turn},
    lut::{Curve, Preset, Transfer},
    measure::{self, Annotation, Drawing, Mark, Slice, Tool},
    mouse::{self, Gesture, MouseTools},
    oblique::{ObliqueField, ObliquePlanes, orientation_label},
    pacs::{
        self, CachedStudy, Connection, DatePreset, Field, RemoteSeries, RemoteStudy, Search,
        Transport,
    },
    pacs_log::PacsLog,
    pacs_progress::DownloadProgress,
    study::SeriesKey,
    theme,
    touch::{self, Gesture as TouchGesture},
    volume::{Camera, Crop, Plane, Projection, RenderStyle, Volume, Window},
    volume_engine::{
        Capabilities, Profile,
        reconstruction::Slab,
        ruler::RulerView,
        settings::{Quality, UserPreset},
        surface::{SegmentMask, SegmentOverlay, Surface},
    },
    volume_gl, volume_wgpu,
};
use anyhow::Result;
use eframe::egui::{self, epaint::StrokeKind, *};
use glam::Vec3;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    mem::size_of,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

// Diagnostic canvas and overlay colors are independent of the UI theme.
const SURFACE: Color32 = Color32::from_rgb(24, 35, 49);
const CANVAS: Color32 = Color32::from_rgb(3, 8, 13);
const TEXT: Color32 = Color32::from_rgb(231, 239, 247);
const MUTED: Color32 = Color32::from_rgb(148, 167, 186);
const ACCENT: Color32 = Color32::from_rgb(98, 226, 213);
const BLUE: Color32 = Color32::from_rgb(98, 168, 247);
const AMBER: Color32 = Color32::from_rgb(229, 174, 117);
const ERROR: Color32 = Color32::from_rgb(244, 156, 149);
const SLIDER_PREVIEW_SIDE: usize = 320;
const REDUCE_RESOLUTION_WHILE_SCROLLING: bool = cfg!(target_os = "android");
const PRESET_KEYS: [Key; 9] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Source,
    Mpr,
    Plane(Plane),
    Volume,
    Combined,
}

impl Layout {
    fn mpr(self) -> bool {
        matches!(self, Self::Mpr | Self::Combined | Self::Plane(_))
    }

    fn volume(self) -> bool {
        matches!(self, Self::Volume | Self::Combined)
    }
}

#[derive(Clone, Copy)]
enum ObliqueDrag {
    Rotate,
    Move,
}

#[derive(Clone, Copy, PartialEq)]
struct RenderKey {
    series: u64,
    projection: Projection,
}

#[derive(Clone, Copy, PartialEq)]
struct MprKey {
    slice: Slice,
    window: Window,
    thickness: f32,
    slab: Slab,
    moving: bool,
    overlay: u64,
    inverted: bool,
}

#[derive(Clone, Copy)]
struct MprRequest {
    key: MprKey,
    cross: Vec3,
    field: Option<ObliqueField>,
    planes: ObliquePlanes,
}

impl MprRequest {
    fn patient_point(self, volume: &Volume, plane: Plane, x: f32, y: f32) -> Vec3 {
        self.field.map_or_else(
            || volume.mpr_point(plane, self.cross[plane.axes().2], x, y),
            |field| field.point(self.cross, x, y),
        )
    }
}

struct MprFrame {
    request: MprRequest,
    texture: TextureHandle,
}

#[derive(Default)]
struct MprPane {
    frame: Option<MprFrame>,
    pending: bool,
    requested: Option<MprKey>,
}

impl MprPane {
    fn ready(&self, key: MprKey) -> bool {
        self.frame
            .as_ref()
            .is_some_and(|frame| frame.request.key == key)
    }

    fn start(&mut self, key: MprKey) -> bool {
        self.requested = Some(key);
        if self.pending || self.ready(key) {
            return false;
        }
        self.pending = true;
        true
    }

    fn publish(&mut self, ctx: &Context, plane: Plane, request: MprRequest, image: ColorImage) {
        self.pending = false;
        if self
            .requested
            .is_some_and(|key| key != request.key && self.ready(key))
        {
            return;
        }
        // There is one job per pane. Present it even if scrolling has already requested
        // another position; the next job will use the most recent position.
        if let Some(frame) = &mut self.frame {
            if frame.texture.size() == image.size {
                frame
                    .texture
                    .set_partial([0, 0], image, TextureOptions::LINEAR);
            } else {
                frame.texture.set(image, TextureOptions::LINEAR);
            }
            frame.request = request;
        } else {
            self.frame = Some(MprFrame {
                request,
                texture: ctx.load_texture(plane.name(), image, TextureOptions::LINEAR),
            });
        }
    }
}

struct VolumeJob {
    slot: usize,
    series: SeriesKey,
    cancel: Arc<AtomicBool>,
}

impl Drop for VolumeJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum SurfaceUpdate {
    Mask(SegmentMask),
    Mesh(Surface),
}

struct SurfaceTask {
    cancel: Arc<AtomicBool>,
    importing: bool,
}

enum Message {
    SeriesReady(usize, CachedStudy),
    ExportDrives(Result<Vec<crate::export::Drive>>),
    Exported(Result<u64>),
    Library {
        result: Result<Library>,
        source: Option<Source>,
        selection: Option<SeriesKey>,
        dialog: LoadDialog,
    },
    FolderIndexed(Arc<AtomicBool>, Result<Catalog>),
    Volume(u64, Result<Volume>, f32),
    SupportPrepared(u64),
    Surface(Arc<AtomicBool>, Result<SurfaceUpdate>),
    MprImage(u64, usize, Plane, MprRequest, ColorImage),
    Comparison(usize, Result<Arc<Series>>),
    Render(RenderKey, ColorImage),
    Studies(Result<Vec<RemoteStudy>>),
    Cached(usize, String, Option<String>, Result<CachedStudy>),
    RemoteSeries(usize, String, Result<Vec<RemoteSeries>>),
    VaultAccess(Result<(crate::vault::Session, crate::vault::ui::Inventory, String)>),
    VaultDone(Option<crate::vault::ui::Inventory>, Result<String>, bool),
    PacsConnected {
        index: Option<usize>,
        profile: Connection,
        save: bool,
        result: Result<()>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadDialog {
    Reconstruct(Layout),
    None,
    Catalog,
    Pacs,
    PacsBatch,
    PacsRecent,
    Vault,
    Series,
    Grid,
}

#[derive(Clone, Copy)]
enum VaultPicker {
    Path(bool),
    Import,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BrowserSource {
    #[default]
    Local,
    Pacs,
}

#[derive(Default)]
struct PacsDialog {
    servers: Vec<Connection>,
    active: Option<usize>,
    profile_selection: Option<usize>,
    editor: Option<(Option<usize>, Connection)>,
    search: Search,
    date_preset: Option<DatePreset>,
    table: StudyTable,
    log: PacsLog,
    progressive: bool,
    transfer: Option<PacsTransfer>,
    batch: Option<PacsBatch>,
    log_export: Option<LogExport>,
    notice: String,
    studies: Vec<RemoteStudy>,
    selected: BTreeSet<String>,
    cache_directory: Option<tempfile::TempDir>,
    cache: BTreeMap<(usize, String, Option<String>), Arc<CachedStudy>>,
    remote_series: Option<(usize, String, Vec<RemoteSeries>)>,
    busy: bool,
    searched: bool,
    error: String,
}

struct PacsBatch {
    queued: VecDeque<String>,
    active: BTreeMap<String, PacsTransfer>,
    total: usize,
    complete: usize,
    partial: usize,
    failed: usize,
    first_error: String,
    ready: VecDeque<Arc<CachedStudy>>,
    opening: bool,
    opened: bool,
    open_error: String,
}

impl PacsBatch {
    fn progress_label(&self) -> String {
        let total = self.total;
        let done = self.complete + self.partial + self.failed;
        localized_format!(
            "Загрузка в кэш · обработано {done} из {total}",
            "Downloading to cache · {done} of {total} processed"
        )
    }

    fn ui(&mut self, ui: &mut Ui) {
        ui.label(self.progress_label());
        for transfer in self.active.values_mut() {
            transfer.ui(ui);
        }
    }

    fn summary(&self) -> String {
        let Self {
            complete,
            partial,
            failed,
            ..
        } = self;
        localized_format!(
            "В кэше {complete} · неполных {partial} · ошибок {failed}",
            "Cached {complete} · partial {partial} · errors {failed}"
        )
    }
}

struct PacsTransfer {
    progress: Arc<DownloadProgress>,
    sample_time: Instant,
    sample_bytes: u64,
    rate: f64,
}

impl PacsTransfer {
    fn new(progress: Arc<DownloadProgress>) -> Self {
        Self {
            progress,
            sample_time: Instant::now(),
            sample_bytes: 0,
            rate: 0.0,
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        let snapshot = self.progress.snapshot();
        let elapsed = self.sample_time.elapsed();
        if elapsed >= Duration::from_millis(350) {
            self.rate =
                snapshot.bytes.saturating_sub(self.sample_bytes) as f64 / elapsed.as_secs_f64();
            self.sample_bytes = snapshot.bytes;
            self.sample_time = Instant::now();
        }
        let fraction = snapshot.fraction();
        if !snapshot.complete && ui.small_button(tr("Отменить", "Cancel")).clicked() {
            self.progress.cancel();
        }
        let stage = if self.progress.cancelled() {
            tr("Отмена…", "Cancelling…")
        } else if self.progress.retry.load(Ordering::Relaxed) > 0 {
            tr("Повторное подключение", "Reconnecting")
        } else if snapshot.bytes == 0 {
            tr("Ожидание первых данных", "Waiting for first data")
        } else if snapshot.complete {
            tr("Подготовка снимков", "Preparing images")
        } else if fraction == Some(1.0) {
            tr(
                "Ожидаем итоговый ответ PACS",
                "Waiting for final PACS status",
            )
        } else {
            tr("Загрузка исследования", "Downloading study")
        };
        let (index, total) = self.progress.series();
        if total > 1 {
            ui.label(localized_format!(
                "Серия {index} из {total}",
                "Series {index} of {total}"
            ));
        }
        let count = if snapshot.expected > 0 {
            format!("{} / {}", snapshot.received, snapshot.expected)
        } else {
            snapshot.received.to_string()
        };
        let rate = if snapshot.complete {
            0.0
        } else {
            self.rate / 1024.0
        };
        let (rate, rate_unit) = if rate >= 1024.0 {
            (rate / 1024.0, tr("МиБ/с", "MiB/s"))
        } else {
            (rate, tr("КиБ/с", "KiB/s"))
        };
        let percent = fraction.map_or_else(
            || {
                tr(
                    "Общее число объектов неизвестно",
                    "Total instance count unavailable",
                )
                .into()
            },
            |fraction| format!("{:.0}%", fraction * 100.0),
        );
        ui.horizontal_wrapped(|ui| {
            ui.strong(percent);
            ui.small(format!(
                "{stage} · {count} {} · {rate:.1} {rate_unit}",
                tr("объектов", "instances")
            ));
        });
        ui.add(
            ProgressBar::new(fraction.unwrap_or_default())
                .desired_height(10.0)
                .corner_radius(theme::chrome(ui.ctx()).rounding)
                .fill(theme::chrome(ui.ctx()).accent),
        );
        ui.ctx().request_repaint_after(Duration::from_millis(175));
    }
}

struct LogExport {
    path: String,
    error: String,
    saved: bool,
}

impl LogExport {
    fn new() -> Self {
        let file_name = format!(
            "voxel-pacs-{}.log",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let path = FilePicker::home()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
            .join(file_name);
        Self {
            path: path.to_string_lossy().into_owned(),
            error: String::new(),
            saved: false,
        }
    }
}

impl PacsDialog {
    fn load() -> Self {
        match pacs::load_profiles() {
            Ok(servers) => Self {
                servers,
                ..Self::default()
            },
            Err(error) => Self {
                error: localized_format!(
                    "Не удалось прочитать профили PACS: {error}",
                    "Could not read PACS profiles: {error}"
                ),
                ..Self::default()
            },
        }
    }

    fn current(&self) -> Option<&Connection> {
        self.servers.get(self.active?)
    }

    fn clear_results(&mut self) {
        self.studies.clear();
        self.selected.clear();
        self.remote_series = None;
        self.searched = false;
        self.error.clear();
        self.notice.clear();
    }

    fn effective_date_preset(&self) -> DatePreset {
        self.date_preset
            .unwrap_or_else(|| self.search.default_date_preset())
    }

    fn apply_search_dates(&mut self) {
        self.search.apply_date_preset(self.effective_date_preset());
    }

    fn select_study(&mut self, uid: &str, extend: bool) {
        if !extend {
            self.selected.clear();
        }
        if !extend || !self.selected.remove(uid) {
            self.selected.insert(uid.into());
        }
    }

    fn single_study(&self) -> Option<&str> {
        (self.selected.len() == 1).then(|| self.selected.first().unwrap().as_str())
    }

    fn edit(&mut self, selected: Option<usize>) {
        let draft = selected
            .and_then(|i| self.servers.get(i))
            .cloned()
            .unwrap_or_default();
        self.editor = Some((selected, draft));
        self.error.clear();
        self.notice.clear();
    }
}

const RECENT_STUDY_LIMIT: usize = 5;
const RECENT_PIXEL_LIMIT: usize = 768 * 1024 * 1024;

struct RecentStudy {
    series: SeriesKey,
    patient: PatientInfo,
    title: String,
    date: Option<String>,
    expanded: bool,
}

#[derive(Clone, Copy)]
struct ReconstructionPosition {
    layout: Layout,
    cross: Vec3,
    camera: Camera,
    style: RenderStyle,
    crop: Crop,
    crop_open: bool,
    lut_preset: Preset,
    volume_window: Window,
    projection_window: Window,
    lut_opacity: f32,
    lut_shift: f32,
    hide_support: bool,
    smoothing: f32,
    curve: Curve,
    brightness: f32,
    contrast: f32,
    slab: Slab,
    projection_depth: f32,
    mpr_transform: [ImageTransform; 3],
    mpr_rotation: [f32; 3],
    mpr_inverted: [bool; 3],
    mpr_planes: [Plane; 3],
    oblique_enabled: bool,
    oblique: ObliquePlanes,
    show_cross: bool,
    focused: usize,
}

#[derive(Default)]
struct RecentStudies {
    studies: Vec<RecentStudy>,
    batch_studies: BTreeSet<String>,
    decoded: Vec<(Arc<Series>, usize)>,
    slices: BTreeMap<SeriesKey, SlicePosition>,
    reconstructions: BTreeMap<SeriesKey, ReconstructionPosition>,
}

impl RecentStudies {
    fn visit(&mut self, series: Arc<Series>) {
        self.remember(
            &series.key,
            &series.patient,
            &series.study,
            series.recorded.as_ref(),
            true,
        );
        self.cache(series);
    }

    fn set_pacs_batch(&mut self, studies: &[String]) {
        self.batch_studies = studies.iter().cloned().collect();
        self.trim();
    }

    fn remember_cached(&mut self, study: &CachedStudy) {
        if let Some(series) = study.series.first() {
            self.remember(
                &series.key,
                &series.patient,
                &series.study,
                series.recorded.as_ref(),
                false,
            );
        }
    }

    fn remember(
        &mut self,
        key: &SeriesKey,
        patient: &PatientInfo,
        title: &str,
        stamp: Option<&crate::study::Timestamp>,
        select: bool,
    ) {
        let entry = self
            .studies
            .iter()
            .position(|entry| entry.series.study == key.study);
        let mut entry = entry.map_or_else(
            || RecentStudy {
                series: key.clone(),
                patient: patient.clone(),
                title: title.into(),
                date: patient
                    .study_date
                    .clone()
                    .or_else(|| stamp.map(|stamp| dicom::readable_date(&stamp.date))),
                expanded: true,
            },
            |index| self.studies.remove(index),
        );
        if select {
            entry.series.clone_from(key);
        }
        entry.patient.fill_missing(patient.clone());
        self.studies.insert(0, entry);
        self.trim();
    }

    fn trim(&mut self) {
        let before = self.studies.len();
        let mut index = 0;
        self.studies.retain(|entry| {
            let keep =
                index < RECENT_STUDY_LIMIT || self.batch_studies.contains(&entry.series.study);
            index += 1;
            keep
        });
        if self.studies.len() == before {
            return;
        }
        let visible: BTreeSet<_> = self
            .studies
            .iter()
            .map(|entry| entry.series.study.as_str())
            .collect();
        self.decoded
            .retain(|(series, _)| visible.contains(series.key.study.as_str()));
        self.slices
            .retain(|key, _| visible.contains(key.study.as_str()));
        self.reconstructions
            .retain(|key, _| visible.contains(key.study.as_str()));
    }

    fn cache(&mut self, series: Arc<Series>) {
        if !self
            .studies
            .iter()
            .any(|entry| entry.series.study == series.key.study)
        {
            return;
        }
        let bytes = series
            .frames
            .iter()
            .map(|frame| match &frame.pixels {
                Pixels::Gray(values) => std::mem::size_of_val(values.as_ref()),
                Pixels::Rgb(values) => std::mem::size_of_val(values.as_slice()),
                Pixels::Deferred(_) => size_of::<dicom::Frame>(),
            })
            .sum::<usize>();
        self.decoded.retain(|(cached, _)| cached.key != series.key);
        if bytes <= RECENT_PIXEL_LIMIT {
            let mut remaining = RECENT_PIXEL_LIMIT - bytes;
            self.decoded.retain(|(_, size)| {
                if *size > remaining {
                    return false;
                }
                remaining -= *size;
                true
            });
            self.decoded.insert(0, (series, bytes));
        }
    }

    fn find(&self, key: &SeriesKey) -> Option<Arc<Series>> {
        self.decoded
            .iter()
            .find(|(series, _)| series.key == *key)
            .map(|(series, _)| Arc::clone(series))
    }
}

#[derive(Clone)]
enum VolumeRenderer {
    Wgpu {
        backend: &'static str,
        software: bool,
        state: eframe::egui_wgpu::RenderState,
        caps: Capabilities,
    },
    OpenGl {
        renderer: volume_gl::Gpu,
        software: bool,
    },
}

impl VolumeRenderer {
    fn attach_wgpu(
        ctx: &Context,
        state: &eframe::egui_wgpu::RenderState,
        device_lost: &Arc<AtomicBool>,
    ) -> Option<Self> {
        let info = state.adapter.get_info();
        app_log::event(
            "graphics.adapter",
            format_args!(
                "backend={:?} device_type={:?} vendor=0x{:04x} device=0x{:04x}",
                info.backend, info.device_type, info.vendor, info.device
            ),
        );
        let backend = match info.backend {
            wgpu::Backend::Vulkan => "wgpu/Vulkan",
            wgpu::Backend::Dx12 => "wgpu/DX12",
            wgpu::Backend::Gl => "wgpu/OpenGL",
            wgpu::Backend::Metal => "wgpu/Metal",
            _ => "wgpu",
        };
        let software = info.device_type == wgpu::DeviceType::Cpu;
        let lost = Arc::clone(device_lost);
        let repaint = ctx.clone();
        state
            .device
            .set_device_lost_callback(move |reason, message| {
                app_log::event("graphics.device_lost", format_args!("reason={reason:?}"));
                eprintln!("Voxel GPU device lost: {reason:?}: {message}");
                lost.store(true, Ordering::Release);
                repaint.request_repaint();
            });
        volume_wgpu::Renderer::attach(
            state,
            software,
            #[cfg(not(target_os = "android"))]
            Arc::clone(device_lost),
        )
        .map(|caps| VolumeRenderer::Wgpu {
            backend,
            software,
            state: state.clone(),
            caps,
        })
        .map_err(|error| {
            app_log::error("graphics.volume.wgpu_attach_failed", &error);
            eprintln!("wgpu volume renderer: {error:#}");
        })
        .ok()
    }

    fn label(&self) -> String {
        let (backend, software) = match self {
            Self::Wgpu {
                backend, software, ..
            } => (*backend, *software),
            Self::OpenGl { software, .. } => ("OpenGL", *software),
        };
        if software {
            localized_format!(
                "{backend} · программный рендеринг",
                "{backend} · software rendering"
            )
        } else {
            format!("GPU · {backend}")
        }
    }
}

struct SeriesDrag {
    key: SeriesKey,
    title: String,
    details: String,
    size: Vec2,
    grip: Vec2,
}

pub struct Viewer {
    language: Language,
    settings_open: bool,
    #[cfg(not(target_os = "android"))]
    settings_layout: settings_ui::LayoutState,
    appearance: appearance::AppearancePanel,
    export: Option<export_ui::ExportPanel>,
    settings_error: String,
    primary: Option<Arc<Series>>,
    catalog: Catalog,
    cached_catalog: Catalog,
    folder_catalog: Catalog,
    folder_path: Option<PathBuf>,
    folder_input: String,
    folder_scan: Option<Arc<AtomicBool>>,
    browser_source: BrowserSource,
    primary_from_pacs: bool,
    recent: RecentStudies,
    mouse: MouseTools,
    touch: touch::Input,
    touch_ui: bool,
    touch_repaint: Option<Duration>,
    show_series: bool,
    series_drag: Option<SeriesDrag>,
    shortcuts_open: bool,
    confirm_clear: bool,
    partial_series: BTreeSet<SeriesKey>,
    generation: u64,
    volume: Option<Arc<Volume>>,
    #[cfg(not(target_os = "android"))]
    residency: residency::Residency,
    volume_pending: Option<VolumeJob>,
    volume_assembly: Arc<Mutex<()>>,
    reconstruction_origin: Option<(usize, bool)>,
    requested_layout: Option<Layout>,
    restore_reconstruction: Option<ReconstructionPosition>,
    volume_error: Option<anyhow::Error>,
    source: SliceView,
    #[cfg(not(target_os = "android"))]
    source_pixels: Arc<crate::compare::SourcePixels>,
    comparison: [Option<ComparisonPane>; MAX_VIEWPORTS - 1],
    compare_picker: Option<usize>,
    comparison_table: StudyTable,
    compare_filter: String,
    compare_error: String,
    grid: Grid,
    link: Option<Link>,
    source_focus: usize,
    enlarged: Option<usize>,
    cross: Vec3,
    camera: Camera,
    style: RenderStyle,
    legacy_lut: bool,
    volume_window: Window,
    projection_window: Window,
    lut_preset: Preset,
    lut_opacity: f32,
    lut_shift: f32,
    hide_support: bool,
    smoothing: f32,
    curve: Curve,
    brightness: f32,
    contrast: f32,
    quality: Quality,
    preset_slot: usize,
    engine_status: String,
    slab: Slab,
    projection_depth: f32,
    surface: Option<Arc<Surface>>,
    surface_pending: Option<SurfaceTask>,
    segment_mask: Option<Arc<SegmentMask>>,
    segment_selection: BTreeSet<u16>,
    segment_filter: String,
    show_segment_overlay: bool,
    segment_overlay: Option<Arc<SegmentOverlay>>,
    segment_revision: u64,
    volume_build_ms: f32,
    support_pending: bool,
    lut_dragging: bool,
    calibrated_volume: bool,
    layout: Layout,
    mpr_transform: [ImageTransform; 3],
    mpr_rotation: [f32; 3],
    mpr_inverted: [bool; 3],
    mpr_planes: [Plane; 3],
    mpr_slider: Option<Id>,
    plane_drag_steps: i32,
    oblique_enabled: bool,
    oblique: ObliquePlanes,
    oblique_drag: Option<(usize, ObliqueDrag)>,
    show_cross: bool,
    focused: usize,
    mpr: [MprPane; 3],
    volume_settings_open: bool,
    logged_volume: Option<(u64, RenderStyle, bool)>,
    vr_texture: Option<TextureHandle>,
    vr_rendered: Option<RenderKey>,
    rendering: bool,
    dragging_volume: bool,
    volume_motion: Option<Instant>,
    crop_open: bool,
    crop_dragging: bool,
    crop: Crop,
    gpu: Option<VolumeRenderer>,
    #[cfg(not(target_os = "android"))]
    startup: Startup,
    #[cfg(not(target_os = "android"))]
    engine_version: EngineVersion,
    #[cfg(not(target_os = "android"))]
    render_quality: RenderQuality,
    #[cfg(not(target_os = "android"))]
    graphics_session: Session,
    #[cfg(not(target_os = "android"))]
    graphics_preference: Api,
    #[cfg(not(target_os = "android"))]
    graphics_active: &'static str,
    #[cfg(not(target_os = "android"))]
    graphics_gpu: String,
    #[cfg(target_os = "android")]
    render_device: crate::volume_engine::settings::RenderDevice,
    #[cfg(target_os = "android")]
    android_import: bool,
    #[cfg(target_os = "android")]
    android_picking: bool,
    #[cfg(target_os = "android")]
    touch_window_open: bool,
    gpu_failed: Arc<AtomicBool>,
    device_lost: Arc<AtomicBool>,
    measurements: Measurements,
    status: String,
    status_error: bool,
    loading: bool,
    picker: Option<FilePicker>,
    last_directory: Option<PathBuf>,
    vault: crate::vault::ui::Panel,
    vault_picker: Option<VaultPicker>,
    vault_opened: BTreeMap<SeriesKey, Source>,
    pacs: PacsDialog,
    playing: bool,
    tick: Instant,
    sender: mpsc::Sender<Message>,
    receiver: mpsc::Receiver<Message>,
}

impl Viewer {
    #[cfg(target_os = "android")]
    pub fn new(cc: &eframe::CreationContext<'_>, paths: Vec<PathBuf>) -> Self {
        Self::create(cc, paths)
    }

    #[cfg(all(test, not(target_os = "android")))]
    pub fn new(cc: &eframe::CreationContext<'_>, paths: Vec<PathBuf>) -> Self {
        Self::new_desktop(cc, paths, Startup::Normal, Session::default())
    }

    #[cfg(not(target_os = "android"))]
    pub fn new_desktop(
        cc: &eframe::CreationContext<'_>,
        paths: Vec<PathBuf>,
        startup: Startup,
        graphics_session: Session,
    ) -> Self {
        Self::create(cc, paths, startup, graphics_session)
    }

    fn create(
        cc: &eframe::CreationContext<'_>,
        paths: Vec<PathBuf>,
        #[cfg(not(target_os = "android"))] startup: Startup,
        #[cfg(not(target_os = "android"))] graphics_session: Session,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        let appearance = appearance::AppearancePanel::load(ctx);
        let device_lost = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "android")]
        let gpu = None;
        #[cfg(not(target_os = "android"))]
        let gpu = if let Some(state) = &cc.wgpu_render_state {
            VolumeRenderer::attach_wgpu(ctx, state, &device_lost)
        } else {
            cc.gl.as_ref().and_then(|gl| {
                volume_gl::Renderer::new(gl)
                    .map(|renderer| VolumeRenderer::OpenGl {
                        renderer,
                        software: volume_gl::Renderer::uses_software(gl),
                    })
                    .map_err(|error| {
                        app_log::error("graphics.volume.opengl_attach_failed", &error);
                        eprintln!("OpenGL volume renderer: {error:#}");
                    })
                    .ok()
            })
        };
            #[cfg(not(target_os = "android"))]
        let engine_version = EngineVersion::load();
        let (sender, receiver) = mpsc::channel();
        let mut viewer = Self {
            language: Language::current(),
            settings_open: false,
            #[cfg(not(target_os = "android"))]
            settings_layout: settings_ui::LayoutState::load(),
            appearance,
            export: None,
            settings_error: String::new(),
            primary: None,
            catalog: Catalog::default(),
            cached_catalog: Catalog::default(),
            folder_catalog: Catalog::default(),
            folder_path: None,
            folder_input: String::new(),
            folder_scan: None,
            browser_source: BrowserSource::Local,
            primary_from_pacs: false,
            recent: Default::default(),
            mouse: MouseTools::new(ctx),
            touch: touch::Input::load(),
            touch_ui: false,
            touch_repaint: None,
            show_series: true,
            series_drag: None,
            shortcuts_open: false,
            confirm_clear: false,
            partial_series: Default::default(),
            generation: 0,
            volume: None,
            #[cfg(not(target_os = "android"))]
            residency: residency::Residency::default(),
            volume_pending: None,
            volume_assembly: Arc::new(Mutex::new(())),
            reconstruction_origin: None,
            requested_layout: None,
            restore_reconstruction: None,
            volume_error: None,
            source: SliceView::default(),
            #[cfg(not(target_os = "android"))]
            source_pixels: Default::default(),
            comparison: Default::default(),
            compare_picker: None,
            comparison_table: StudyTable::default(),
            compare_filter: String::new(),
            compare_error: String::new(),
            grid: Grid::Single,
            link: None,
            source_focus: 0,
            enlarged: None,
            cross: Vec3::ZERO,
            camera: Camera::default(),
            style: RenderStyle::Vr,
            legacy_lut: false,
            volume_window: Window::linear(350.0, 600.0),
            projection_window: Window::linear(40.0, 400.0),
            lut_preset: Preset::Bone,
            lut_opacity: 3.0,
            lut_shift: 0.0,
            hide_support: true,
            smoothing: 0.45,
            curve: Curve::default(),
            brightness: 0.0,
            contrast: 1.0,
            quality: Quality::load(),
            preset_slot: 1,
            engine_status: String::new(),
            slab: Slab::Average,
            projection_depth: 0.0,
            surface: None,
            surface_pending: None,
            segment_mask: None,
            segment_selection: BTreeSet::new(),
            segment_filter: String::new(),
            show_segment_overlay: false,
            segment_overlay: None,
            segment_revision: 0,
            volume_build_ms: 0.0,
            support_pending: false,
            lut_dragging: false,
            calibrated_volume: false,
            layout: Layout::Source,
            mpr_transform: Default::default(),
            mpr_rotation: [0.; 3],
            mpr_inverted: [false; 3],
            mpr_planes: Plane::ALL,
            mpr_slider: None,
            plane_drag_steps: 0,
            oblique_enabled: true,
            oblique: Default::default(),
            oblique_drag: None,
            show_cross: true,
            focused: 0,
            mpr: Default::default(),
            volume_settings_open: false,
            logged_volume: None,
            vr_texture: None,
            vr_rendered: None,
            rendering: false,
            dragging_volume: false,
            volume_motion: None,
            crop_open: false,
            crop_dragging: false,
            crop: Crop::default(),
            gpu,
            #[cfg(not(target_os = "android"))]
            startup,
            #[cfg(not(target_os = "android"))]
            engine_version,
                    #[cfg(not(target_os = "android"))]
            render_quality: RenderQuality::load(),
            #[cfg(not(target_os = "android"))]
            graphics_session,
            #[cfg(not(target_os = "android"))]
            graphics_preference: graphics_session.saved,
            #[cfg(not(target_os = "android"))]
            graphics_gpu: cc.wgpu_render_state.as_ref().map(|state| state.adapter.get_info().name)
                .or_else(|| cc.gl.as_ref().map(|gl| {
                    use eframe::glow::HasContext;
                    // CreationContext holds the current GL context on this thread.
                    unsafe { gl.get_parameter_string(eframe::glow::RENDERER) }
                })).unwrap_or_else(|| "CPU".into()),
            #[cfg(not(target_os = "android"))]
            graphics_active: cc.wgpu_render_state.as_ref().map_or_else(
                || if cc.gl.is_some() { "OpenGL" } else { "CPU" },
                |state| Api::from_backend(state.adapter.get_info().backend),
            ),
            #[cfg(target_os = "android")]
            render_device: crate::volume_engine::settings::RenderDevice::load(),
            #[cfg(target_os = "android")]
            android_import: false,
            #[cfg(target_os = "android")]
            android_picking: false,
            #[cfg(target_os = "android")]
            touch_window_open: false,
            gpu_failed: Arc::new(AtomicBool::new(false)),
            device_lost,
            measurements: Measurements::default(),
            status: String::new(),
            status_error: false,
            loading: false,
            picker: None,
            last_directory: None,
            vault: crate::vault::ui::Panel::new(),
            vault_picker: None,
            vault_opened: BTreeMap::new(),
            pacs: PacsDialog::load(),
            playing: false,
            tick: Instant::now(),
            sender,
            receiver,
        };
        viewer.open_paths(ctx, paths);
        viewer
    }

    fn task(&self, ctx: &Context, run: impl FnOnce() -> Message + Send + 'static) {
        let sender = self.sender.clone();
        let ctx = ctx.clone();
        let language = self.language;
        std::thread::spawn(move || {
            language.activate();
            let _ = sender.send(run());
            ctx.request_repaint();
        });
    }

    fn start_loading(&mut self, text: &str) {
        self.loading = true;
        self.status_error = false;
        self.status = text.into();
    }

    fn open_paths(&mut self, ctx: &Context, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.load(
                ctx,
                Source::Local(paths.into()),
                None,
                LoadDialog::None,
                tr("Читаем файлы DICOM…", "Reading DICOM files…"),
            );
        }
    }

    fn load(
        &mut self,
        ctx: &Context,
        source: Source,
        selection: Option<SeriesKey>,
        dialog: LoadDialog,
        status: &str,
    ) {
        if self.loading {
            return;
        }
        app_log::event("dicom.open.start", format_args!("source={dialog:?}"));
        self.start_loading(status);
        if dialog == LoadDialog::Catalog {
            self.browser_catalog_mut().error.clear();
        }
        let from_folder = matches!(source, Source::Folder(_));
        let initial = selection.as_ref().and_then(|key| {
            (!from_folder
                && !matches!(source, Source::Vault { .. })
                && !self.vault_opened.contains_key(key)
                && (dialog != LoadDialog::Catalog || !self.primary_from_pacs))
                .then(|| self.loaded_series(key))
                .flatten()
        });
        let keys = match (&source, dialog) {
            (
                Source::Cache(study),
                LoadDialog::Pacs | LoadDialog::PacsBatch | LoadDialog::PacsRecent,
            ) => study
                .series
                .iter()
                .map(|series| series.key.clone())
                .collect::<Vec<_>>(),
            (_, LoadDialog::Catalog) => selection
                .as_ref()
                .map(|key| {
                    self.browser_catalog()
                        .series_in(&key.study)
                        .into_iter()
                        .map(|(key, _)| key.clone())
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let candidates: Vec<_> = keys
            .into_iter()
            .map(|key| {
                let cached = (!from_folder).then(|| self.loaded_series(&key)).flatten();
                (key, cached)
            })
            .collect();
        let log = self.pacs.log.clone();
        self.task(ctx, move || {
            let load = || {
                let mut library = if let Some(series) = initial {
                    let mut library = Library::default();
                    library.series.push(series);
                    library
                } else if dialog == LoadDialog::PacsRecent && selection.is_some() {
                    source
                        .load(selection.as_ref())
                        .or_else(|_| source.load(None))?
                } else {
                    source.load(selection.as_ref())?
                };
                for (key, cached) in candidates {
                    if library.series.len() >= 4 {
                        break;
                    }
                    if library.series.iter().any(|series| series.key == key) {
                        continue;
                    }
                    if let Some(series) = cached {
                        library.series.push(series);
                    } else if let Ok(extra) = source.load(Some(&key)) {
                        library.series.extend(extra.series);
                    }
                }
                Ok(library)
            };
            let result = if matches!(
                dialog,
                LoadDialog::Pacs | LoadDialog::PacsBatch | LoadDialog::PacsRecent
            ) {
                log.run("CACHE-OPEN", |trace| {
                    trace.check("load_cached_study", load())
                })
            } else {
                load()
            };
            Message::Library {
                result,
                source: Some(source),
                selection,
                dialog,
            }
        });
    }

    fn choose_dicom(&mut self) {
        #[cfg(not(target_os = "android"))]
        self.choose(ImportSource::Files);
        #[cfg(target_os = "android")]
        if !self.loading && !self.android_picking {
            self.android_import = true;
        }
    }

    #[cfg(target_os = "android")]
    fn android_import_modal(&mut self, ctx: &Context) {
        if self.android_picking {
            self.poll_android_picker(ctx);
        }
        if !self.android_import {
            return;
        }
        let dialog = viewer_modal("android-import")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(300.0);
                dialog_title(ui, tr("Импорт DICOM", "Import DICOM"), "");
                if ui
                    .button(tr("Файлы DICOM или ZIP", "DICOM files or ZIP"))
                    .clicked()
                {
                    Some(0)
                } else if ui.button(tr("Папка DICOM", "DICOM folder")).clicked() {
                    Some(1)
                } else {
                    None
                }
            });
        if let Some(mode) = dialog.inner {
            self.android_import = false;
            if crate::android::pick(mode).is_ok() {
                self.android_picking = true;
                ctx.request_repaint_after(Duration::from_millis(160));
            } else {
                self.android_import_error();
            }
        } else if dialog.should_close() {
            self.android_import = false;
        }
    }

    #[cfg(target_os = "android")]
    fn android_import_error(&mut self) {
        self.status = tr(
            "Не удалось прочитать выбранные файлы",
            "Could not read the selected files",
        )
        .into();
        self.status_error = true;
    }

    #[cfg(target_os = "android")]
    fn poll_android_picker(&mut self, ctx: &Context) {
        if !self.android_picking {
            return;
        }
        match crate::android::poll_picker() {
            Ok(crate::android::Pick::Pending) => {
                ctx.request_repaint_after(Duration::from_millis(160));
                return;
            }
            Ok(crate::android::Pick::Folder(path)) => self.open_paths(ctx, vec![path]),
            Ok(crate::android::Pick::Cancelled) => {}
            Err(_) => self.android_import_error(),
        }
        self.android_picking = false;
    }

    fn choose(&mut self, source: ImportSource) {
        if !self.loading {
            self.picker = Some(FilePicker::new(self.last_directory.clone(), source));
        }
    }

    fn series(&self) -> Option<&Series> {
        self.primary.as_deref()
    }

    fn grid_storage_slot(&self, slot: usize) -> usize {
        match self.reconstruction_origin {
            Some((origin, _)) if slot == origin => 0,
            Some((origin, _)) if slot == 0 => origin,
            _ => slot,
        }
    }

    fn slot_series(&self, slot: usize) -> Option<&Arc<Series>> {
        let slot = self.grid_storage_slot(slot);
        if slot == 0 {
            self.primary.as_ref()
        } else {
            self.comparison[slot - 1].as_ref().map(|pane| &pane.series)
        }
    }

    fn slot_view(&self, slot: usize) -> Option<&SliceView> {
        let slot = self.grid_storage_slot(slot);
        if slot == 0 {
            Some(&self.source)
        } else {
            self.comparison[slot - 1].as_ref().map(|pane| &pane.view)
        }
    }

    fn inspected_slot(&self) -> usize {
        if self.layout == Layout::Source {
            self.source_focus
        } else {
            0
        }
    }

    fn inspected_series(&self) -> Option<&Series> {
        self.inspected_series_handle().map(Arc::as_ref)
    }

    fn inspected_series_handle(&self) -> Option<&Arc<Series>> {
        if self.layout == Layout::Source {
            self.slot_series(self.source_focus)
        } else {
            self.primary.as_ref()
        }
    }

    fn inspected_view(&self) -> &SliceView {
        if self.layout == Layout::Source {
            self.slot_view(self.source_focus).unwrap_or(&self.source)
        } else {
            &self.source
        }
    }

    fn loaded_series(&self, key: &SeriesKey) -> Option<Arc<Series>> {
        (0..MAX_VIEWPORTS)
            .filter_map(|slot| self.slot_series(slot))
            .find(|series| series.key == *key)
            .cloned()
            .or_else(|| self.recent.find(key))
    }

    fn series_position(&self, key: &SeriesKey) -> Option<SlicePosition> {
        (0..MAX_VIEWPORTS)
            .find(|&slot| {
                self.slot_series(slot)
                    .is_some_and(|series| series.key == *key)
            })
            .and_then(|slot| self.slot_view(slot))
            .map(SliceView::position)
            .or_else(|| self.recent.slices.get(key).copied())
    }

    fn save_comparison(&mut self, slot: usize) {
        if let Some(pane) = &self.comparison[slot - 1]
            && self
                .recent
                .studies
                .iter()
                .any(|study| study.series.study == pane.series.key.study)
        {
            self.recent
                .slices
                .insert(pane.series.key.clone(), pane.view.position());
        }
    }

    fn set_comparison(&mut self, slot: usize, series: Arc<Series>) {
        if self
            .slot_series(slot)
            .is_some_and(|current| current.key == series.key)
        {
            self.source_focus = slot;
            return;
        }
        self.save_comparison(slot);
        let position = self.series_position(&series.key);
        self.recent.visit(series.clone());
        let mut pane = ComparisonPane::new(series);
        if let Some(position) = position {
            pane.view.restore(position, pane.series.frames.len());
        }
        self.comparison[slot - 1] = Some(pane);
        self.source_focus = slot;
        self.playing = false;
        self.refresh_automatic_link();
        self.compare_error.clear();
        self.measurements.cancel();
    }

    fn open_comparison(&mut self, ctx: &Context, slot: usize, key: SeriesKey) {
        if self.loading {
            return;
        }
        if let Some(series) = self.loaded_series(&key) {
            self.set_comparison(slot, series);
        } else if let Some(source) = self.series_source(&key) {
            self.start_loading(tr(
                "Читаем серию для сравнения…",
                "Reading series for comparison…",
            ));
            self.task(ctx, move || {
                let result = source.load(Some(&key)).and_then(|library| {
                    library
                        .series
                        .into_iter()
                        .find(|series| series.key == key)
                        .ok_or_else(|| {
                            anyhow::anyhow!("{}", tr("Серия недоступна", "Series unavailable"))
                        })
                });
                Message::Comparison(slot, result)
            });
        }
    }

    fn open_in_grid(&mut self, ctx: &Context, slot: usize, key: SeriesKey) {
        if slot == 0 {
            self.open_series(ctx, key, LoadDialog::Grid);
        } else {
            self.open_comparison(ctx, slot, key);
        }
    }

    fn choose_comparison(&mut self, slot: usize) {
        if !self.loading {
            self.compare_filter.clear();
            self.compare_error.clear();
            self.compare_picker = Some(slot);
        }
    }

    fn set_grid(&mut self, grid: Grid) {
        self.playing = false;
        if self.grid.len() != grid.len() {
            self.link = None;
            self.source_focus = self.source_focus.min(grid.len() - 1);
            for slot in grid.len()..=self.comparison.len() {
                self.save_comparison(slot);
                self.comparison[slot - 1] = None;
            }
            if self.slot_series(self.source_focus).is_none() {
                self.source_focus = 0;
            }
        }
        self.grid = grid;
    }

    fn propagate_link(&mut self, slot: usize, frame: usize) {
        let Some(link) = &self.link else { return };
        let mut targets = link.frames(slot, frame).into_iter();
        if let Some(Some(frame)) = targets.next() {
            self.source.set_frame(frame);
        }
        for (target, frame) in self.comparison.iter_mut().zip(targets) {
            if let (Some(target), Some(frame)) = (target, frame) {
                target.view.set_frame(frame);
            }
        }
    }

    fn toggle_link(&mut self) {
        if self.link.take().is_some() {
            self.compare_error.clear();
            return;
        }
        if !self.can_link() {
            return;
        }
        let slots: [Option<(&Series, usize)>; MAX_VIEWPORTS] = std::array::from_fn(|slot| {
            Some((
                self.slot_series(slot)?.as_ref(),
                self.slot_view(slot)?.frame,
            ))
        });
        match Link::new(slots) {
            Ok(link) => {
                self.link = Some(link);
                self.propagate_link(self.source_focus, self.inspected_view().frame);
                self.compare_error.clear();
            }
            Err(error) => self.compare_error = error.into(),
        }
    }

    fn can_link(&self) -> bool {
        self.layout == Layout::Source
            && (0..self.grid.len())
                .filter(|&slot| {
                    self.slot_series(slot)
                        .is_some_and(|series| series.frames.len() > 1)
                })
                .count()
                >= 2
    }

    fn open_automatic_grid(&mut self, study_series: &[Arc<Series>]) {
        let Some(primary) = self.primary.clone() else {
            return;
        };
        let mut candidates: Vec<_> = study_series
            .iter()
            .filter(|series| series.key.study == primary.key.study && series.key != primary.key)
            .collect();
        candidates.sort_by_key(|other| {
            let can_align = Link::automatic([
                Some((&primary, self.source.frame)),
                Some((other, other.frames.len() / 2)),
                None,
                None,
            ])
            .is_some();
            (!can_align, other.number.is_none(), other.number)
        });
        candidates.dedup_by(|a, b| a.key == b.key);
        for slot in 1..=self.comparison.len() {
            self.save_comparison(slot);
        }
        self.comparison = Default::default();
        self.grid = match candidates.len() {
            0 => Grid::Single,
            1 => Grid::SideBySide,
            _ => Grid::Quad,
        };
        for (index, series) in candidates.into_iter().take(3).enumerate() {
            let mut pane = ComparisonPane::new(series.clone());
            if let Some(position) = self.recent.slices.get(&series.key).copied() {
                pane.view.restore(position, series.frames.len());
            }
            self.comparison[index] = Some(pane);
        }
        self.refresh_automatic_link();
    }

    fn refresh_automatic_link(&mut self) {
        let slots: [Option<(&Series, usize)>; MAX_VIEWPORTS] = std::array::from_fn(|slot| {
            Some((
                self.slot_series(slot)?.as_ref(),
                self.slot_view(slot)?.frame,
            ))
        });
        self.link = Link::automatic(slots);
        if let Some(link) = &self.link {
            let reference_frames: [Option<usize>; MAX_VIEWPORTS] =
                std::array::from_fn(|slot| self.slot_view(slot).map(|view| view.frame));
            for (index, pane) in self.comparison.iter_mut().enumerate() {
                if let Some(pane) = pane
                    && let Some(reference) = link.reference_slot(index + 1)
                    && let Some(frame) = reference_frames[reference]
                    && let Some(target) = link.frames(reference, frame)[index + 1]
                {
                    pane.view.set_frame(target);
                }
            }
        }
    }

    fn toggle_enlargement(&mut self, slot: usize) {
        self.enlarged = (self.enlarged != Some(slot)).then_some(slot);
        self.measurements.cancel();
    }

    fn series_source(&self, key: &SeriesKey) -> Option<Source> {
        if let Some(source) = self.vault_opened.get(key) {
            return Some(source.clone());
        }
        if self.primary_from_pacs
            && self
                .series()
                .is_some_and(|series| series.key.study == key.study)
            && let Some(source) = self.cached_catalog.source(key)
        {
            return Some(source);
        }
        self.folder_catalog
            .source(key)
            .or_else(|| self.catalog.source(key))
            .or_else(|| self.cached_catalog.source(key))
    }

    fn open_series(&mut self, ctx: &Context, key: SeriesKey, dialog: LoadDialog) {
        if self.loading {
            return;
        }
        if dialog == LoadDialog::Series
            && let Some(slot) = (0..self.grid.len()).find(|&slot| {
                self.slot_series(slot)
                    .is_some_and(|series| series.key == key)
            })
        {
            if self.layout == Layout::Source
                || self
                    .reconstruction_origin
                    .is_some_and(|(origin, _)| slot != origin)
            {
                if self.layout != Layout::Source || self.source_focus != slot {
                    self.request_layout(ctx, Layout::Source);
                }
                self.source_focus = slot;
                ctx.request_repaint();
                return;
            }
        }
        let source = if dialog == LoadDialog::Catalog {
            self.browser_catalog().source(&key)
        } else {
            self.series_source(&key)
        };
        let from_pacs = matches!(&source, Some(Source::Cache(_)));
        if dialog == LoadDialog::Catalog {
            if let Some(source) = source {
                self.load(
                    ctx,
                    source,
                    Some(key),
                    dialog,
                    tr("Открываем исследование…", "Opening study…"),
                );
            }
            return;
        }
        if self.series().is_some_and(|series| series.key == key)
            && from_pacs == self.primary_from_pacs
        {
            self.recent.visit(self.primary.as_ref().unwrap().clone());
            self.source_focus = 0;
            if dialog == LoadDialog::Grid {
                self.request_layout(ctx, Layout::Source);
            }
            if dialog == LoadDialog::Catalog {
                self.catalog.open = false;
            }
        } else if let Some(series) = self.loaded_series(&key)
            && (dialog != LoadDialog::Catalog || !self.primary_from_pacs)
        {
            let switches_study = dialog == LoadDialog::Series
                && self
                    .series()
                    .is_some_and(|current| current.key.study != series.key.study);
            self.present_primary(ctx, series, from_pacs, dialog != LoadDialog::Grid);
            if switches_study {
                let series: Vec<_> = self
                    .recent
                    .decoded
                    .iter()
                    .map(|(series, _)| series.clone())
                    .collect();
                self.open_automatic_grid(&series);
            } else if dialog == LoadDialog::Grid {
                self.refresh_automatic_link();
            }
            if dialog == LoadDialog::Catalog {
                self.catalog.open = false;
            }
        } else if let Some(source) = source {
            self.load(
                ctx,
                source,
                Some(key),
                dialog,
                tr("Читаем выбранную серию…", "Reading the selected series…"),
            );
        }
    }

    fn save_primary(&mut self) {
        let Some(series) = &self.primary else { return };
        let key = &series.key;
        if !self
            .recent
            .studies
            .iter()
            .any(|study| study.series.study == key.study)
        {
            return;
        }
        self.recent
            .slices
            .insert(key.clone(), self.source.position());
        let reconstruction = self.restore_reconstruction.or_else(|| {
            (self.layout != Layout::Source).then_some(ReconstructionPosition {
                layout: self.layout,
                cross: self.cross,
                camera: self.camera,
                style: if self.style == RenderStyle::Surface {
                    RenderStyle::Vr
                } else {
                    self.style
                },
                crop: self.crop,
                crop_open: self.crop_open,
                lut_preset: self.lut_preset,
                volume_window: self.volume_window,
                projection_window: self.projection_window,
                lut_opacity: self.lut_opacity,
                lut_shift: self.lut_shift,
                hide_support: self.hide_support,
                smoothing: self.smoothing,
                curve: self.curve,
                brightness: self.brightness,
                contrast: self.contrast,
                slab: self.slab,
                projection_depth: self.projection_depth,
                mpr_transform: self.mpr_transform,
                mpr_rotation: self.mpr_rotation,
                mpr_inverted: self.mpr_inverted,
                mpr_planes: self.mpr_planes,
                oblique_enabled: self.oblique_enabled,
                oblique: self.oblique,
                show_cross: self.show_cross,
                focused: self.focused,
            })
        });
        if let Some(reconstruction) = reconstruction {
            self.recent
                .reconstructions
                .insert(key.clone(), reconstruction);
        } else {
            self.recent.reconstructions.remove(key);
        }
    }

    fn present_primary(
        &mut self,
        ctx: &Context,
        series: Arc<Series>,
        from_pacs: bool,
        restore_layout: bool,
    ) {
        self.restore_grid_series(ctx);
        self.save_primary();
        let position = self.series_position(&series.key);
        let reconstruction = restore_layout
            .then(|| self.recent.reconstructions.get(&series.key).copied())
            .flatten();
        #[cfg(not(target_os = "android"))]
        let cacheable = self.primary.as_ref().is_some_and(|previous| {
            self.recent
                .studies
                .iter()
                .any(|e| e.series.study == previous.key.study)
                && !matches!(
                    self.series_source(&previous.key),
                    Some(Source::Vault { .. })
                )
        });
        #[cfg(not(target_os = "android"))]
        if cacheable
            && let (Some(previous), Some(volume)) = (self.primary.as_ref(), self.volume.take())
        {
            self.residency.park(self.generation, previous, volume, self.volume_build_ms);
        }
        self.recent.visit(series.clone());
        self.primary = Some(series.clone());
        #[cfg(not(target_os = "android"))]
        { self.source_pixels = Default::default(); }
        self.primary_from_pacs = from_pacs;
        self.generation += 1;
        if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
            #[cfg(not(target_os = "android"))]
            if cacheable {
                volume_wgpu::Renderer::park(state);
            } else {
                volume_wgpu::Renderer::release(state);
            }
            #[cfg(target_os = "android")]
            volume_wgpu::Renderer::release(state);
        }
        self.volume = None;
        self.clear_segment_mask();
        self.volume_build_ms = 0.0;
        self.mpr = Default::default();
        self.volume_settings_open = false;
        self.volume_pending = None;
        self.requested_layout = None;
        self.restore_reconstruction = None;
        self.volume_error = None;
        self.layout = Layout::Source;
        self.enlarged = None;
        self.source_focus = 0;
        self.link = None;
        self.compare_error.clear();
        self.vr_texture = None;
        self.vr_rendered = None;
        self.gpu_failed.store(false, Ordering::Relaxed);
        self.focused = 0;
        self.camera = Camera::default();
        self.style = RenderStyle::Vr;
        self.mpr_transform = Default::default();
        self.mpr_rotation = [0.; 3];
        self.mpr_inverted = [false; 3];
        self.mpr_planes = Plane::ALL;
        self.oblique_enabled = true;
        self.oblique.reset();
        self.oblique_drag = None;
        self.playing = false;
        self.dragging_volume = false;
        self.volume_motion = None;
        self.crop = Crop::default();
        self.crop_open = false;
        self.measurements.cancel();
        self.calibrated_volume = series.frames.iter().all(|frame| frame.hu);
        self.lut_preset = if !self.calibrated_volume {
            Preset::Gray
        } else {
            clinical_preset(Preset::Bone)
        };
        self.legacy_lut = false;
        self.lut_opacity = 3.0;
        self.lut_shift = 0.0;
        self.hide_support = true;
        self.smoothing = 0.45;
        self.curve = Curve::default();
        self.brightness = 0.0;
        self.contrast = 1.0;
        self.slab = Slab::Average;
        self.projection_depth = 0.0;
        self.support_pending = false;
        self.lut_dragging = false;
        self.source = SliceView::new(&series);
        if let Some(position) = position {
            self.source.restore(position, series.frames.len());
        }
        self.volume_window = self.lut_preset.default_window().unwrap_or(self.source.window);
        self.projection_window = self.source.window;
        self.status = self.series_status();
        self.status_error = false;
        if let Some(reconstruction) = reconstruction {
            self.restore_reconstruction = Some(reconstruction);
            self.request_layout(ctx, reconstruction.layout);
        }
    }

    fn series_status(&self) -> String {
        self.series().map_or_else(String::new, |series| {
            let title = series.title_label();
            let frames = series.frames.len();
            localized_format!("{title} · {frames} кадр.", "{title} · {frames} frames")
        })
    }

    fn request_layout(&mut self, ctx: &Context, layout: Layout) {
        if layout == Layout::Source {
            self.requested_layout = None;
            self.restore_reconstruction = None;
            self.volume_pending = None;
            self.select_layout(layout);
            self.restore_grid_series(ctx);
            return;
        }

        app_log::event("reconstruction.request", format_args!("layout={layout:?}"));
        let slot = self.inspected_slot();
        if self
            .inspected_series()
            .is_some_and(|s| s.incomplete || self.partial_series.contains(&s.key))
        {
            self.status = tr(
                "Неполная серия PACS · реконструкция недоступна",
                "Incomplete PACS series · reconstruction unavailable",
            )
            .into();
            self.status_error = true;
            return;
        }
        if slot == 0 && self.volume.is_some() {
            self.requested_layout = None;
            self.volume_pending = None;
            self.restore_reconstruction = None;
            self.select_layout(layout);
            return;
        }
        let series = if slot == 0 {
            self.primary.clone()
        } else {
            self.slot_series(slot).cloned()
        };
        let Some(series) = series else { return };
        #[cfg(not(target_os = "android"))]
        if let Some((volume, elapsed)) = self.residency.take(&series) {
            let restore = self.restore_reconstruction.take();
            if slot > 0 {
                self.activate_comparison_reconstruction(ctx, slot);
            }
            self.volume_build_ms = elapsed;
            self.volume_error = None;
            self.volume_pending = None;
            self.requested_layout = None;
            self.cross = volume.center();
            self.volume = Some(volume);
            self.set_cross(self.cross);
            self.select_layout(layout);
            if let Some(position) = restore {
                self.restore_reconstruction_position(position);
            }
            return;
        }
        #[cfg(not(target_os = "android"))]
        self.residency.before_reconstruction(series.frames.first().map_or(0, |frame| {
            frame.dimensions.into_iter().try_fold(size_of::<f32>(), usize::checked_mul)
                .unwrap_or(usize::MAX).saturating_mul(series.frames.len())
        }));
        self.requested_layout = Some(layout);
        if self
            .volume_pending
            .as_ref()
            .is_some_and(|job| job.slot == slot && job.series == series.key)
        {
            return;
        }
        self.generation += 1;
        // Replies from the previous generation are ignored by pump. A cancelled
        // comparison can return to this same primary volume and its cached panes.
        for pane in &mut self.mpr {
            pane.pending = false;
        }
        self.support_pending = false;
        let generation = self.generation;
        self.playing = false;
        self.volume_error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.volume_pending = Some(VolumeJob {
            slot,
            series: series.key.clone(),
            cancel: cancel.clone(),
        });
        let assembly = self.volume_assembly.clone();
        #[cfg(not(target_os = "android"))]
        let cache_ticket = self.residency.take_disk(&series);
        self.task(ctx, move || {
            let start = Instant::now();
            let [width, height] = series.frames.first().map_or([0, 0], |frame| frame.dimensions);
            let frames = series.frames.len();
            let deferred = series.frames.iter().filter(|frame| frame.deferred()).count();
            app_log::event("reconstruction.assemble.start", format_args!(
                "job={generation} layout={layout:?} width={width} height={height} frames={frames} deferred={deferred}"
            ));
            let volume = match assembly.lock() {
                Ok(_assembly) => {
                    let allowed = || !cancel.load(Ordering::Relaxed);
                    #[cfg(not(target_os = "android"))]
                    if let Some(ticket) = cache_ticket && let Ok(volume) = ticket.restore(allowed) {
                        return Message::Volume(generation, Ok(volume), start.elapsed().as_secs_f32() * 1000.0);
                    }
                    series.volume_while(allowed)
                },
                Err(_) => Err(anyhow::anyhow!(
                    "{}",
                    tr(
                        "Не удалось построить объём DICOM",
                        "Could not assemble the DICOM volume"
                    )
                )),
            };
            let elapsed = start.elapsed();
            match &volume {
                Ok(_) => app_log::event("reconstruction.assemble.ready", format_args!(
                    "job={generation} elapsed_ms={}", elapsed.as_millis()
                )),
                Err(error) if !cancel.load(Ordering::Relaxed) => {
                    app_log::error("reconstruction.assemble.failed", error);
                }
                Err(_) => app_log::event("reconstruction.assemble.cancelled", format_args!("job={generation}")),
            }
            Message::Volume(generation, volume, elapsed.as_secs_f32() * 1000.0)
        });
    }

    fn activate_comparison_reconstruction(&mut self, ctx: &Context, slot: usize) {
        let index = slot - 1;
        let selected = self.comparison[index].take().unwrap();
        self.save_primary();
        let previous_series = self.primary.take().unwrap();
        let previous_view = std::mem::take(&mut self.source);
        let previous_pacs = self.primary_from_pacs;
        let linked = self.link.take();
        let from_pacs = matches!(
            self.series_source(&selected.series.key),
            Some(Source::Cache(_))
        );
        self.present_primary(ctx, selected.series, from_pacs, false);
        self.comparison[index] = Some(ComparisonPane {
            series: previous_series,
            view: previous_view,
        });
        self.source = selected.view;
        self.reconstruction_origin = Some((slot, previous_pacs));
        self.source_focus = slot;
        self.link = linked;
    }

    fn restore_grid_series(&mut self, ctx: &Context) {
        let Some((slot, from_pacs)) = self.reconstruction_origin.take() else {
            return;
        };
        let index = slot - 1;
        let original = self.comparison[index].take().unwrap();
        self.save_primary();
        let selected = ComparisonPane {
            series: self.primary.take().unwrap(),
            view: std::mem::take(&mut self.source),
        };
        let linked = self.link.take();
        self.present_primary(ctx, original.series, from_pacs, false);
        self.source = original.view;
        self.comparison[index] = Some(selected);
        self.source_focus = slot;
        self.link = linked;
    }

    fn pump(&mut self, ctx: &Context) {
        #[cfg(not(target_os = "android"))]
        self.residency.poll();
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                Message::ExportDrives(result) => {
                    if let Some(panel) = &mut self.export {
                        panel.set_drives(result);
                    }
                }
                Message::Exported(result) => {
                    if let Some(panel) = &mut self.export {
                        panel.finish(result);
                    }
                }
                Message::FolderIndexed(scan, result) => {
                    if self
                        .folder_scan
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &scan))
                    {
                        self.folder_scan = None;
                        match result {
                            Ok(catalog) => self.folder_catalog = catalog,
                            Err(error) => {
                                self.folder_catalog.error = localized_format!(
                                    "Не удалось просканировать папку · {error:#}",
                                    "Could not scan the folder · {error:#}"
                                );
                            }
                        }
                    }
                }
                Message::Library {
                    result,
                    source,
                    selection,
                    dialog,
                } => {
                    self.loading = false;
                    if dialog == LoadDialog::Pacs {
                        self.pacs.busy = false;
                        self.pacs.transfer = None;
                    }
                    if dialog == LoadDialog::Vault {
                        self.vault.progress = None;
                    }
                    let opened = result
                        .as_ref()
                        .is_ok_and(|library| !library.series.is_empty());
                    match result {
                        Ok(library) => {
                            app_log::event(
                                "dicom.open.ready",
                                format_args!(
                                    "source={dialog:?} series={} skipped={}",
                                    library.series.len(),
                                    library.skipped
                                ),
                            );
                            let summary = library.summary();
                            if let Some(Source::Vault { session, study, .. }) = &source {
                                for series in &library.series {
                                    if let Some(active)=session.upgrade() {self.measurements.restore_marks(&active,&series.key);}
                                    self.vault_opened.insert(
                                        series.key.clone(),
                                        Source::Vault {
                                            session: session.clone(),
                                            study: study.clone(),
                                            progress: None,
                                        },
                                    );
                                }
                                self.vault.open = false;
                            }
                            if let Some(source @ Source::Local(_)) = &source {
                                self.catalog.register(&library, source);
                            }
                            let next = selection
                                .as_ref()
                                .and_then(|key| library.series.iter().find(|s| &s.key == key))
                                .or_else(|| {
                                    library.series.iter().find(|series| {
                                        series.frames.len() > 1
                                            && series.frames[0].geometry.is_some()
                                    })
                                })
                                .or_else(|| library.series.first());
                            if let Some(next) = next {
                                if matches!(source, Some(Source::Folder(_)))
                                    && dialog == LoadDialog::Catalog
                                {
                                    self.catalog
                                        .remember_study(&self.folder_catalog, &next.key.study);
                                }
                                self.save_primary();
                                if dialog == LoadDialog::None {
                                    let mut seen = BTreeSet::from([next.key.study.as_str()]);
                                    let other_studies: Vec<_> = library
                                        .series
                                        .iter()
                                        .filter(|series| seen.insert(series.key.study.as_str()))
                                        .take(RECENT_STUDY_LIMIT - 1)
                                        .collect();
                                    for series in other_studies.into_iter().rev() {
                                        self.recent.visit(series.clone());
                                    }
                                }
                                let opens_study = matches!(
                                    dialog,
                                    LoadDialog::None
                                        | LoadDialog::Catalog
                                        | LoadDialog::Pacs
                                        | LoadDialog::PacsBatch
                                        | LoadDialog::PacsRecent
                                        | LoadDialog::Vault
                                );
                                let switches_study = dialog == LoadDialog::Series
                                    && self
                                        .series()
                                        .is_some_and(|series| series.key.study != next.key.study);
                                self.present_primary(
                                    ctx,
                                    next.clone(),
                                    matches!(source, Some(Source::Cache(_))),
                                    matches!(dialog, LoadDialog::Series | LoadDialog::PacsRecent),
                                );
                                for series in library.series.iter().rev() {
                                    self.recent.cache(series.clone());
                                }
                                self.recent.cache(next.clone());
                                if let LoadDialog::Reconstruct(layout) = dialog {
                                    self.resume_layout(ctx, layout);
                                } else if opens_study || switches_study {
                                    self.open_automatic_grid(&library.series);
                                } else if dialog == LoadDialog::Grid {
                                    self.refresh_automatic_link();
                                }
                            }
                            self.status = if matches!(&source, Some(Source::Cache(cache)) if !cache.complete)
                            {
                                format!(
                                    "{} · {summary}",
                                    tr("Неполная загрузка PACS", "Partial PACS delivery")
                                )
                            } else {
                                summary
                            };
                            self.status_error = false;
                            if matches!(
                                dialog,
                                LoadDialog::Catalog | LoadDialog::Pacs | LoadDialog::PacsBatch
                            ) {
                                self.catalog.open = false;
                            }
                        }
                        Err(error) => {
                            app_log::error("dicom.open.failed", &error);
                            self.status = format!("{error:#}");
                            self.status_error = true;
                            match dialog {
                                LoadDialog::Catalog => {
                                    let status = self.status.clone();
                                    self.browser_catalog_mut().error = status;
                                }
                                LoadDialog::Pacs => self.pacs.error.clone_from(&self.status),
                                LoadDialog::PacsBatch => {
                                    if let Some(batch) = &mut self.pacs.batch {
                                        batch.open_error.clone_from(&self.status);
                                    }
                                }
                                LoadDialog::Vault => self.vault.status.clone_from(&self.status),
                                LoadDialog::None
                                | LoadDialog::Series
                                | LoadDialog::PacsRecent
                                | LoadDialog::Reconstruct(_)
                                | LoadDialog::Grid => {}
                            }
                        }
                    }
                    if dialog == LoadDialog::PacsBatch
                        && let Some(batch) = &mut self.pacs.batch
                        && let Some(server) = self.pacs.active
                    {
                        batch.opening = false;
                        batch.opened = opened;
                        if opened {
                            batch.ready.clear();
                        }
                        self.advance_pacs_batch(ctx, server);
                    }
                }
                Message::Volume(id, result, elapsed) if id == self.generation => {
                    let Some(job) = self.volume_pending.take() else {
                        continue;
                    };
                    let slot = job.slot;
                    let requested = self.requested_layout.take();
                    let restore = self.restore_reconstruction.take();
                    if slot > 0
                        && (requested.is_none()
                            || self
                                .slot_series(slot)
                                .is_none_or(|series| series.key != job.series))
                    {
                        continue;
                    }
                    match result {
                        Ok(volume) => {
                            if slot > 0 {
                                self.activate_comparison_reconstruction(ctx, slot);
                            }
                            self.volume_build_ms = elapsed;
                            self.cross = volume.center();
                            self.volume = Some(Arc::new(volume));
                            self.set_cross(self.cross);
                            if let Some(layout) = requested {
                                self.select_layout(layout);
                                if let Some(position) = restore {
                                    self.restore_reconstruction_position(position);
                                }
                            }
                        }
                        Err(error) => {
                            self.volume_error = Some(error);
                        }
                    }
                }
                Message::Volume(..) => {}
                Message::MprImage(id, index, plane, request, image) if id == self.generation => {
                    if self.mpr_plane(index) == Some(plane) {
                        self.mpr[index].publish(ctx, plane, request, image);
                    } else {
                        self.mpr[index].pending = false;
                    }
                }
                Message::MprImage(..) => {}
                Message::Surface(cancel, result) => {
                    if self
                        .surface_pending
                        .as_ref()
                        .is_some_and(|pending| Arc::ptr_eq(&pending.cancel, &cancel))
                    {
                        self.surface_pending = None;
                        match result {
                            Ok(SurfaceUpdate::Mask(mask)) => {
                                self.clear_segment_mask();
                                if let [segment] = mask.segments.as_slice() {
                                    self.segment_selection.insert(segment.key);
                                }
                                self.segment_mask = Some(Arc::new(mask));
                                self.show_segment_overlay = true;
                                self.apply_segment_selection(ctx);
                            }
                            Ok(SurfaceUpdate::Mesh(surface)) => {
                                let triangles = surface.vertices.len() / 3;
                                let [x, y, z] = surface.sampling;
                                self.engine_status = if surface.sampling == [1; 3] {
                                    localized_format!(
                                        "Поверхность · {triangles} треугольников",
                                        "Surface · {triangles} triangles"
                                    )
                                } else {
                                    localized_format!(
                                        "Упрощённая поверхность · шаг сетки {x} × {y} × {z} вокс. · {triangles} треугольников",
                                        "Simplified surface · {x} × {y} × {z} voxel spacing · {triangles} triangles"
                                    )
                                };
                                self.surface = Some(Arc::new(surface));
                            }
                            Err(error) => self.engine_status = format!("{error:#}"),
                        }
                    }
                }
                Message::SupportPrepared(id) if id == self.generation => {
                    self.support_pending = false
                }
                Message::SupportPrepared(_) => {}
                Message::Comparison(slot, result) => {
                    self.loading = false;
                    match result {
                        Ok(series) => {
                            if slot < self.grid.len() {
                                self.set_comparison(slot, series);
                            }
                            self.status = self.series_status();
                        }
                        Err(error) => {
                            self.compare_error = format!("{error:#}");
                            self.status.clone_from(&self.compare_error);
                            self.status_error = true;
                        }
                    }
                }
                Message::Render(key, image) => {
                    self.rendering = false;
                    if key.series == self.generation {
                        self.vr_texture =
                            Some(ctx.load_texture("volume", image, TextureOptions::LINEAR));
                        self.vr_rendered = Some(key);
                    }
                }
                Message::Studies(result) => {
                    self.pacs.busy = false;
                    match result {
                        Ok(studies) => {
                            self.pacs.studies = studies;
                            let visible: BTreeSet<_> =
                                self.pacs.studies.iter().map(|study| &study.uid).collect();
                            self.pacs.selected.retain(|uid| visible.contains(uid));
                            self.pacs.searched = true;
                        }
                        Err(error) => self.pacs.error = format!("{error:#}"),
                    }
                }
                Message::PacsConnected {
                    index,
                    profile,
                    save,
                    result,
                } => {
                    self.pacs.busy = false;
                    match result {
                        Ok(()) => {
                            let id = index.unwrap_or(self.pacs.servers.len());
                            if save {
                                if let Some(previous) = self.pacs.servers.get_mut(id) {
                                    if *previous != profile {
                                        self.pacs.cache.retain(|(server, _, _), _| *server != id);
                                    }
                                    *previous = profile;
                                } else {
                                    self.pacs.servers.push(profile);
                                }
                            }
                            self.pacs.active = Some(id);
                            self.pacs.profile_selection = Some(id);
                            self.pacs.editor = None;
                            self.pacs.clear_results();
                            self.pacs.notice = if save {
                                tr("Подключено. Профиль сохранён.", "Connected. Profile saved.")
                            } else {
                                tr("Подключено к PACS.", "Connected to PACS.")
                            }
                            .into();
                            if save && let Err(error) = pacs::save_profiles(&self.pacs.servers) {
                                self.pacs.error = localized_format!(
                                    "Подключено. Не удалось записать профиль на диск: {error}",
                                    "Connected. Could not write the profile to disk: {error}"
                                );
                                self.pacs.apply_search_dates();
                            } else {
                                self.search_pacs(ctx, false);
                            }
                        }
                        Err(error) => self.pacs.error = format!("{error:#}"),
                    }
                }
                Message::VaultAccess(result) => {
                    self.vault.loading = false;
                    match result {
                        Ok((session, inventory, path)) => {
                            self.vault.session = Some(session);
                            self.vault.path = path;
                            self.vault.accept_inventory(inventory);
                        }
                        Err(error) => self.vault.status = format!("{error:#}"),
                    }
                }
                Message::VaultDone(inventory, result, automatic) => {
                    self.vault.progress = None;
                    if let Some(inventory) = inventory {
                        self.vault.accept_inventory(inventory);
                    }
                    match result {
                        Ok(message) => self.vault.status = message,
                        Err(error) => {
                            self.vault.status = format!("Voxel Vault · {error:#}");
                            if automatic {
                                self.status.clone_from(&self.vault.status);
                                self.status_error = true;
                            }
                        }
                    }
                }
                Message::RemoteSeries(server, study, result) => {
                    self.pacs.busy = false;
                    match result {
                        Ok(series) => self.pacs.remote_series = Some((server, study, series)),
                        Err(error) => self.pacs.error = format!("{error:#}"),
                    }
                }
                Message::SeriesReady(server, study) => {
                    for entry in &study.series {
                        self.partial_series.remove(&entry.key);
                    }
                    let study = Arc::new(study);
                    self.cached_catalog.register_cache(&study);
                    self.recent.remember_cached(&study);
                    self.pacs.cache.insert(
                        (
                            server,
                            study.study_uid.clone(),
                            study.requested_series.clone(),
                        ),
                        study.clone(),
                    );
                    self.show_series = true;
                    if let Some(batch) = &mut self.pacs.batch {
                        if !batch.opened && !batch.opening {
                            batch.ready.push_back(study);
                            self.advance_pacs_batch(ctx, server);
                        }
                    } else if !self.pacs.progressive {
                        self.pacs.progressive = true;
                        self.loading = false;
                        self.catalog.open = false;
                        let key = study.series[0].key.clone();
                        self.load(
                            ctx,
                            Source::Cache(study),
                            Some(key),
                            LoadDialog::Series,
                            tr("Открываем готовую серию", "Opening complete series"),
                        );
                    }
                }
                Message::Cached(server, uid, series, result) => {
                    if let Ok(cache) = &result {
                        for entry in &cache.series {
                            if cache.complete || cache.ready.contains(&entry.key.series) {
                                self.partial_series.remove(&entry.key);
                            } else {
                                self.partial_series.insert(entry.key.clone());
                            }
                        }
                    }
                    let background = std::mem::take(&mut self.pacs.progressive);
                    if background
                        || self
                            .pacs
                            .transfer
                            .as_ref()
                            .is_some_and(|t| t.progress.cancelled())
                    {
                        if !background {
                            self.loading = false;
                        }
                        self.pacs.busy = false;
                        self.pacs.transfer = None;
                        if let Ok(study) = result {
                            let study = Arc::new(study);
                            self.register_batch_study(&study);
                            self.pacs.cache.insert((server, uid, series), study.clone());
                            self.status = if study.complete {
                                tr("Загрузка завершена", "Download complete")
                            } else {
                                tr("Неполная загрузка PACS", "Partial PACS delivery")
                            }
                            .into();
                        } else {
                            self.status = tr("Загрузка остановлена", "Download stopped").into();
                        }
                        continue;
                    }
                    if self.pacs.batch.is_some() {
                        self.pacs_batch_result(ctx, server, uid, result);
                        continue;
                    }
                    self.loading = false;
                    self.pacs.busy = false;
                    match result {
                        Ok(study) => {
                            let study = Arc::new(study);
                            self.pacs
                                .cache
                                .insert((server, uid, series.clone()), study.clone());
                            self.open_cached_study(ctx, study, series);
                        }
                        Err(error) => {
                            self.pacs.transfer = None;
                            self.status = format!("{error:#}");
                            self.status_error = true;
                            self.pacs.error.clone_from(&self.status);
                        }
                    }
                }
            }
        }

        if self.playing {
            let interval = Duration::from_millis(
                self.series()
                    .map(|s| s.frame_ms)
                    .unwrap_or(100.0)
                    .clamp(20.0, 2_000.0) as u64,
            );
            let elapsed = self.tick.elapsed();
            let waiting = self.series().is_some_and(|series| {
                self.source
                    .waiting_for_frame(&series.frames[self.source.frame])
            });
            if waiting {
                ctx.request_repaint_after(interval);
            } else if elapsed >= interval {
                let frames = self.series().map(|s| s.frames.len()).unwrap_or(1);
                self.set_frame((self.source.frame + 1) % frames);
                self.tick = Instant::now();
                ctx.request_repaint_after(interval);
            } else {
                ctx.request_repaint_after(interval - elapsed);
            }
        }
    }

    #[cfg(target_os = "android")]
    fn prepare_mobile_gpu(&mut self, ctx: &Context, frame: &eframe::Frame) {
        // Compile the volume pipeline only after the user selects GPU and opens a volume.
        if self.render_device != RenderDevice::Gpu
            || !self.layout.volume()
            || self.volume.is_none()
            || self.gpu.is_some()
            || self.gpu_failed.load(Ordering::Relaxed)
            || self.device_lost.load(Ordering::Relaxed)
        {
            return;
        }
        self.gpu = frame
            .wgpu_render_state()
            .and_then(|state| VolumeRenderer::attach_wgpu(ctx, state, &self.device_lost));
        self.gpu_failed.store(self.gpu.is_none(), Ordering::Relaxed);
    }

    fn gpu_available(&self) -> bool {
        #[cfg(target_os = "android")]
        if self.render_device != RenderDevice::Gpu {
            return false;
        }
        self.gpu.is_some()
            && !self.gpu_failed.load(Ordering::Relaxed)
            && !self.device_lost.load(Ordering::Acquire)
    }

    #[cfg(not(target_os = "android"))]
    fn sync_volume_engine(&self, closing: bool) {
        if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
            let draw = (!closing
                && self.gpu_available()
                && self.series().is_some()
                && self.volume.is_some()
                && self.layout.volume()
                && (self.layout != Layout::Combined || self.enlarged.is_none_or(|pane| pane == 3)))
            .then_some(self.generation);
            let request = if self.volume_pending.is_none()
                && self.style != RenderStyle::Surface
            {
                self.startup.request(self.engine_version, draw)
            } else {
                None
            };
            volume_wgpu::Renderer::sync_desktop(state, draw, request);
        }
    }

    #[cfg(not(target_os = "android"))]
    fn set_engine_version(
        &mut self,
        version: EngineVersion,
        save: impl FnOnce(EngineVersion) -> Result<()>,
    ) {
        if self.startup == Startup::Safe || self.engine_version == version {
            return;
        }
        match save(version) {
            Ok(()) => {
                self.engine_version = version;
                self.settings_error.clear();
                app_log::event(
                    "graphics.standard.preference",
                    format_args!("selected={version:?}"),
                );
                if version == EngineVersion::Re2 {
                    self.retry_experimental();
                }
            }
            Err(error) => {
                app_log::error("graphics.standard.preference.write_failed", &error);
                self.settings_error = localized_format!(
                    "Не удалось сохранить версию движка · {error}",
                    "Could not save rendering engine version · {error}"
                );
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn retry_experimental(&self) {
        if self.startup == Startup::Normal
            && self.engine_version == EngineVersion::Re2
            && self.gpu_available()
            && let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu
        {
            volume_wgpu::Renderer::retry_experimental(state);
        }
    }

    fn capabilities(&self) -> Capabilities {
        match &self.gpu {
            Some(VolumeRenderer::Wgpu { caps, .. }) if self.gpu_available() => *caps,
            _ => Capabilities::FALLBACK,
        }
    }

    fn mesh_supported(&self) -> bool {
        self.gpu_available() && matches!(&self.gpu, Some(VolumeRenderer::Wgpu { .. }))
    }

    fn volume_window_available(&self) -> bool {
        self.style.is_projection()
            || (self.style == RenderStyle::Vr
                && (self.lut_preset == Preset::Gray
                    || (self.lut_preset.windowed().is_some() && !self.legacy_lut)))
    }

    fn active_volume_window(&self) -> Window {
        if cfg!(target_os = "android") {
            self.source.window
        } else if self.style.is_projection() {
            self.projection_window
        } else {
            self.volume_window
        }
    }

    fn set_volume_window(&mut self, window: Window) {
        if cfg!(target_os = "android") {
            self.set_window(window);
        } else if self.style.is_projection() {
            self.projection_window = window;
        } else {
            self.volume_window = window;
        }
    }

    fn drag_volume_window(&mut self, delta: Vec2) {
        let mut window = dragged_window(self.active_volume_window(), delta);
        window.center = window.center.clamp(-65536.0, 65536.0);
        window.width = window.width.clamp(1.0, 131072.0);
        self.set_volume_window(window);
    }

    fn projection(&self) -> Projection {
        let preset = if self.legacy_lut && self.lut_preset.windowed().is_some() {
            Preset::Bone
        } else {
            self.lut_preset
        };
        let window = self.active_volume_window();
        #[cfg(not(target_os = "android"))]
        let (quality, smoothing) = {
            let options = self.render_quality.options(self.quality);
            (Quality { profile: options.profile, step: options.step }, options.smoothing.unwrap_or(self.smoothing))
        };
        #[cfg(target_os = "android")]
        let (quality, smoothing) = (self.quality, self.smoothing);
        Projection {
            camera: self.camera,
            style: self.style,
            window,
            transfer: Transfer {
                preset,
                opacity: self.lut_opacity,
                shift: self.lut_shift,
                window,
                curve: self.curve,
            },
            crop: self.crop,
            interactive: self.dragging_volume
                || self.crop_dragging
                || self.lut_dragging
                || self
                    .volume_motion
                    .is_some_and(|time| time.elapsed() < Duration::from_millis(155)),
            hide_support: self.hide_support
                && self
                    .volume
                    .as_ref()
                    .is_some_and(|volume| volume.support_mask().is_some()),
            smoothing,
            profile: self.capabilities().resolve(quality.profile),
            step_factor: quality.step,
            slab_mm: self.projection_depth,
            brightness: self.brightness,
            contrast: self.contrast,
        }
    }

    fn prepare_support_mask(&mut self, ctx: &Context) {
        if self.layout.volume()
            && self.style != RenderStyle::Surface
            && self.hide_support
            && self.calibrated_volume
            && !self.support_pending
            && let Some(volume) = self
                .volume
                .clone()
                .filter(|volume| !volume.support_mask_prepared())
        {
            let generation = self.generation;
            self.support_pending = true;
            self.task(ctx, move || {
                volume.prepare_support_mask();
                Message::SupportPrepared(generation)
            });
        }
    }

    fn queue_render(&mut self, ctx: &Context, volume: Arc<Volume>, projection: Projection) {
        let key = RenderKey {
            series: self.generation,
            projection,
        };
        if !self.rendering && self.vr_rendered != Some(key) {
            self.rendering = true;
            self.task(ctx, move || {
                Message::Render(key, volume.raycast(projection))
            });
        }
    }

    fn set_frame(&mut self, frame: usize) {
        if self.source.frame != frame {
            self.source.set_frame(frame);
            self.measurements.cancel();
            if self.reconstruction_origin.is_none() {
                self.propagate_link(0, frame);
            }
        }
    }

    fn set_window(&mut self, window: Window) {
        if self.inspected_slot() > 0 {
            if let Some(pane) = &mut self.comparison[self.source_focus - 1]
                && pane.view.window != window
            {
                pane.view.window = window;
            }
            return;
        }
        if self.source.window != window {
            self.source.window = window;
        }
    }

    fn in_oblique(&self) -> bool {
        matches!(self.layout, Layout::Mpr | Layout::Combined) && self.oblique_enabled
    }

    fn set_cross(&mut self, next: Vec3) {
        if let Some(volume) = &self.volume {
            if self.in_oblique() {
                let next = volume.clamp_to_data(next);
                let delta = next - self.cross;
                if delta.length_squared() > 1e-8 {
                    self.cross = next;
                }
                return;
            }
            let mut next = next.clamp(volume.low, volume.high);
            for axis in 0..3 {
                let step = volume.step(axis);
                next[axis] = (volume.low[axis]
                    + ((next[axis] - volume.low[axis]) / step).round() * step)
                    .min(volume.high[axis]);
            }
            self.cross = next;
        }
    }

    fn select_layout(&mut self, layout: Layout) {
        let was_oblique = self.in_oblique();
        if self.layout != layout {
            self.oblique_drag = None;
            self.enlarged = None;
        }
        if layout != Layout::Source {
            self.playing = false;
        }
        if self.layout == Layout::Source
            && layout.mpr()
            && let Some(center) = self.series().and_then(|series| {
                let frame = &series.frames[self.source.frame];
                let geometry = frame.geometry?;
                let [width, height] = frame.dimensions;
                Some(
                    geometry.origin
                        + geometry.column * ((width as f32 - 1.0) * geometry.spacing[0] * 0.5)
                        + geometry.row * ((height as f32 - 1.0) * geometry.spacing[1] * 0.5),
                )
            })
        {
            self.set_cross(center);
        }
        if self.layout.mpr() && layout == Layout::Source {
            if let Some(series) = self.series() {
                let nearest = series
                    .frames
                    .iter()
                    .enumerate()
                    .filter_map(|(index, frame)| {
                        let geometry = frame.geometry?;
                        let normal = geometry.column.cross(geometry.row);
                        Some((index, normal.dot(self.cross - geometry.origin).abs()))
                    })
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((frame, _)) = nearest {
                    self.set_frame(frame);
                }
            }
        }
        if let Layout::Plane(plane) = layout {
            self.focused = plane.index();
        }
        if layout == Layout::Volume {
            self.focused = 3;
        }
        self.measurements.cancel();
        self.layout = layout;
        if !layout.volume() {
            self.volume_settings_open = false;
        }
        if was_oblique != self.in_oblique() {
            self.set_cross(self.cross);
        }
    }

    fn restore_reconstruction_position(&mut self, position: ReconstructionPosition) {
        self.camera = position.camera;
        self.style = position.style;
        self.crop = position.crop;
        self.crop_open = position.crop_open;
        self.lut_preset = position.lut_preset;
        self.volume_window = position.volume_window;
        self.projection_window = position.projection_window;
        self.lut_opacity = position.lut_opacity;
        self.lut_shift = position.lut_shift;
        self.hide_support = position.hide_support;
        self.smoothing = position.smoothing;
        self.curve = position.curve;
        self.brightness = position.brightness;
        self.contrast = position.contrast;
        self.slab = position.slab;
        self.projection_depth = position.projection_depth;
        self.mpr_transform = position.mpr_transform;
        self.mpr_rotation = position.mpr_rotation;
        self.mpr_inverted = position.mpr_inverted;
        self.mpr_planes = position.mpr_planes;
        self.oblique_enabled = position.oblique_enabled;
        self.oblique = position.oblique;
        self.show_cross = position.show_cross;
        if matches!(self.layout, Layout::Mpr | Layout::Combined) {
            self.focused = position.focused;
        }
        self.set_cross(position.cross);
    }

    fn header(&mut self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        TopBottomPanel::top("navigation")
            .exact_height(if self.touch_ui { 60.0 } else { 48.0 })
            .frame(
                Frame::new()
                    .fill(colors.surface)
                    .inner_margin(Margin::symmetric(10, 6))
                    .stroke(Stroke::new(colors.border_width, colors.border)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let (rect, p) = ui.allocate_painter(vec2(26.0, 26.0), Sense::hover());
                    p.rect_filled(rect.rect, colors.rounding, colors.selection);
                    p.rect_stroke(
                        rect.rect,
                        6.0,
                        Stroke::new(colors.border_width, colors.border),
                        StrokeKind::Inside,
                    );
                    icon(&p, rect.rect.center(), Icon::Layers, colors.accent);
                    ui.label(RichText::new(app_name()).size(16.0).strong());
                    if let Some(batch) = &mut self.pacs.batch
                        && !self.catalog.open
                    {
                        if ui
                            .small_button(format!("PACS · {}", tr("Отменить", "Cancel")))
                            .clicked()
                        {
                            batch.queued.clear();
                            for t in batch.active.values() {
                                t.progress.cancel();
                            }
                        }
                    }
                    if self.pacs.progressive
                        && let Some(t) = &self.pacs.transfer
                    {
                        let s = t.progress.snapshot();
                        let (index, total) = t.progress.series();
                        if ui
                            .small_button(format!(
                                "PACS {index}/{total} · {} · {}",
                                s.received,
                                tr("Отменить", "Cancel")
                            ))
                            .clicked()
                        {
                            t.progress.cancel();
                        }
                        ctx.request_repaint_after(Duration::from_millis(300));
                    }
                    ui.separator();
                    let active = !self.loading;
                    ui.add_enabled_ui(active, |ui| {
                        if action(
                            ui,
                            tr("Импорт DICOM", "Import DICOM"),
                            Some(Icon::Folder),
                            true,
                        )
                        .on_hover_text("Ctrl+O")
                        .clicked()
                        {
                            self.choose_dicom();
                        }
                    });
                    if self.inspected_series().is_some()
                        && action(ui, tr("Экспорт…", "Export…"), None, false).clicked()
                    {
                        self.export_current();
                    }
                    ui.add_space(3.0);
                    if action(
                        ui,
                        tr("Проводник", "Study browser"),
                        Some(Icon::Layers),
                        false,
                    )
                    .clicked()
                    {
                        self.catalog.open = true;
                        self.catalog.error.clear();
                    }
                    if action(ui, "PACS", Some(Icon::Network), false).clicked() {
                        self.catalog.open = true;
                        self.browser_source = BrowserSource::Pacs;
                        if self.pacs.servers.is_empty()
                            && self.pacs.editor.is_none()
                            && self.pacs.error.is_empty()
                        {
                            self.pacs.edit(None);
                        }
                    }
                    if action(ui, tr("Хранилище", "Vault"), None, false).clicked() {
                        self.vault.open = true;
                    }
                    if action(ui, tr("Настройки", "Settings"), None, false).clicked() {
                        self.settings_open = true;
                    }
                    if (self.series().is_some() || !self.recent.studies.is_empty())
                        && self.enlarged.is_none()
                    {
                        ui.separator();
                        if ui
                            .selectable_label(self.show_series, tr("Серии", "Series"))
                            .clicked()
                        {
                            self.show_series = !self.show_series;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if workflow::keyboard_button(ui)
                            .on_hover_text(tr("Горячие клавиши", "Shortcuts"))
                            .clicked()
                        {
                            self.shortcuts_open = true;
                        }

                        if let Some(batch) = &self.pacs.batch {
                            ui.spinner().on_hover_text(batch.progress_label());
                        } else if self.loading {
                            ui.spinner();
                        }
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &Context, width: f32) {
        let colors = theme::chrome(ctx);
        let panes: [Option<SeriesKey>; MAX_VIEWPORTS] =
            std::array::from_fn(|slot| self.slot_series(slot).map(|series| series.key.clone()));
        let mut next = None;
        let can_drag = self.series().is_some() && self.can_drag_series(ctx);
        let mut drag = None;
        let mut forget = None;
        let idle = !self.loading && !self.pacs.busy && !self.vault.busy() && self.export.is_none();
        SidePanel::left("series")
            .exact_width(width)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(colors.surface)
                    .inner_margin(Margin::symmetric(8, 9))
                    .stroke(Stroke::new(colors.border_width, colors.border)),
            )
            .show(ctx, |ui| {
                if !self.touch_ui {
                    ui.spacing_mut().interact_size.y = 24.0;
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                }
                ui.label(RichText::new(tr("Недавние исследования", "Recent studies")).strong());
                if ui
                    .add_enabled(idle, Button::new(tr("Очистить список…", "Clear list…")))
                    .clicked()
                {
                    self.confirm_clear = true;
                }
                ScrollArea::vertical()
                    .id_salt("recent_studies")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for study in &mut self.recent.studies {
                            ui.push_id(&study.series.study, |ui| {
                                let active = panes[0]
                                    .as_ref()
                                    .is_some_and(|key| key.study == study.series.study);
                                let patient = &study.patient;
                                let name = patient
                                    .name
                                    .as_deref()
                                    .or(patient.id.as_deref())
                                    .unwrap_or(tr("Пациент без имени", "Unnamed patient"));
                                let id = patient.id.as_ref().map(|id| format!("ID {id}"));
                                let details = [id.as_deref(), study.date.as_deref()]
                                    .into_iter()
                                    .flatten()
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                let title = dicom::study_description(&study.title);
                                Frame::new()
                                    .fill(if active {
                                        colors.selection
                                    } else {
                                        colors.background
                                    })
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if active { colors.accent } else { colors.border },
                                    ))
                                    .inner_margin(Margin::same(5))
                                    .corner_radius(colors.rounding)
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add_enabled(idle, Button::new("×"))
                                                .on_hover_text(tr(
                                                    "Убрать из недавних и очистить кэш",
                                                    "Remove from recent studies and clear cache",
                                                ))
                                                .clicked()
                                            {
                                                forget = Some(study.series.study.clone());
                                            }
                                            let label = if study.expanded {
                                                tr("Свернуть серии", "Collapse series")
                                            } else {
                                                tr("Раскрыть серии", "Expand series")
                                            };
                                            let toggle = ui
                                                .add_sized([23.0, 23.0], Button::new(""))
                                                .on_hover_text(label);
                                            toggle.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    WidgetType::Button,
                                                    ui.is_enabled(),
                                                    label,
                                                )
                                            });
                                            egui::collapsing_header::paint_default_icon(
                                                ui,
                                                if study.expanded { 1.0 } else { 0.0 },
                                                &toggle,
                                            );
                                            if toggle.clicked() {
                                                study.expanded = !study.expanded;
                                            }
                                            if ui
                                                .add_sized(
                                                    [ui.available_width(), 25.0],
                                                    Button::new(RichText::new(name).strong())
                                                        .frame(false)
                                                        .truncate(),
                                                )
                                                .on_hover_text(format!(
                                                    "{name}\n{details}\n{title}"
                                                ))
                                                .clicked()
                                            {
                                                next = Some((study.series.clone(), true));
                                            }
                                        });
                                        if !details.is_empty() {
                                            ui.add(
                                                Label::new(
                                                    RichText::new(&details)
                                                        .small()
                                                        .color(colors.text_secondary),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(&details);
                                        }
                                        if study.expanded {
                                            let mut rows =
                                                self.folder_catalog.series_in(&study.series.study);
                                            for candidate in self
                                                .catalog
                                                .series_in(&study.series.study)
                                                .into_iter()
                                                .chain(
                                                    self.cached_catalog
                                                        .series_in(&study.series.study),
                                                )
                                            {
                                                if !rows.iter().any(|(key, _)| *key == candidate.0)
                                                {
                                                    rows.push(candidate);
                                                }
                                            }
                                            for (key, info) in rows {
                                                let selected = panes[0].as_ref() == Some(key);
                                                let slot = panes
                                                    .iter()
                                                    .position(|pane| pane.as_ref() == Some(key));
                                                let title = info.title_label();
                                                let details = series_card_details(
                                                    &info.modality,
                                                    info.frames,
                                                    slot,
                                                );
                                                let details = if self.partial_series.contains(key) {
                                                    format!(
                                                        "{} · {details}",
                                                        tr("Неполная", "Incomplete")
                                                    )
                                                } else if self.cached_catalog.source(key).is_some()
                                                {
                                                    format!(
                                                        "{} · {details}",
                                                        tr("Готова", "Complete")
                                                    )
                                                } else {
                                                    details
                                                };
                                                let response = series_card(
                                                    ui, title, &details, selected, can_drag,
                                                );
                                                if can_drag
                                                    && response
                                                        .drag_started_by(PointerButton::Primary)
                                                {
                                                    let rect = response.rect;
                                                    let grip = ctx
                                                        .input(|input| input.pointer.press_origin())
                                                        .unwrap_or(rect.center())
                                                        - rect.min;
                                                    drag = Some(SeriesDrag {
                                                        key: key.clone(),
                                                        title: title.into(),
                                                        details,
                                                        size: rect.size(),
                                                        grip,
                                                    });
                                                }
                                                if response.clicked() {
                                                    next = Some((key.clone(), false));
                                                }
                                            }
                                        }
                                    });
                            });
                        }
                    });
            });
        if let Some(uid) = forget {
            self.forget_recent(&uid);
        }
        if let Some(drag) = drag {
            self.series_drag = Some(drag);
        }
        if let Some((key, whole_study)) = next {
            if whole_study {
                self.open_recent_study(ctx, key);
            } else {
                self.open_series(ctx, key, LoadDialog::Series);
            }
        }
    }

    fn open_recent_study(&mut self, ctx: &Context, key: SeriesKey) {
        if self
            .series()
            .is_none_or(|current| current.key.study != key.study)
            && let Some(source @ Source::Cache(_)) = self.series_source(&key)
        {
            self.load(
                ctx,
                source,
                Some(key),
                LoadDialog::PacsRecent,
                tr(
                    "Открываем исследование из кэша…",
                    "Opening the study from cache…",
                ),
            );
        } else {
            self.open_series(ctx, key, LoadDialog::Series);
        }
    }

    fn paint_series_drag(&mut self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        let Some(drag) = &self.series_drag else {
            return;
        };
        let (held, point) =
            ctx.input(|input| (input.pointer.primary_down(), input.pointer.latest_pos()));
        if !held {
            self.series_drag = None;
        } else if let Some(point) = point {
            let bounds = ctx.content_rect();
            let size = drag.size.min(bounds.size());
            let position = (point - drag.grip).clamp(bounds.min, bounds.max - size);
            let rect = Rect::from_min_size(position, size);
            let layer = LayerId::new(Order::Tooltip, Id::new("series-drag-preview"));
            let painter = ctx.layer_painter(layer).with_clip_rect(bounds);
            painter.rect_filled(
                rect.translate(vec2(2.0, 4.0)).expand(2.0),
                7.0,
                Color32::from_black_alpha(160),
            );
            paint_series_card(
                &painter,
                rect,
                &drag.title,
                &drag.details,
                true,
                colors.surface_alt,
                colors,
            );
            ctx.set_cursor_icon(CursorIcon::Grabbing);
        }
    }

    fn footer(&self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        TopBottomPanel::bottom("status")
            .exact_height(22.0)
            .frame(
                Frame::new()
                    .fill(colors.surface)
                    .inner_margin(Margin::symmetric(9, 2))
                    .stroke(Stroke::new(colors.border_width, colors.border)),
            )
            .show(ctx, |ui| {
                if self.status.is_empty() && self.series().is_none() {
                    return;
                }
                ui.horizontal_centered(|ui| {
                    let (dot, painter) = ui.allocate_painter(vec2(8.0, 10.0), Sense::hover());
                    painter.circle_filled(
                        dot.rect.center(),
                        3.0,
                        if self.status_error {
                            colors.error
                        } else {
                            colors.accent
                        },
                    );
                    let color = if self.status_error {
                        colors.error
                    } else {
                        colors.text_secondary
                    };
                    ui.allocate_ui_with_layout(
                        vec2((ui.available_width() - 280.0).max(160.0), 16.0),
                        egui::Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                Label::new(RichText::new(&self.status).size(11.0).color(color))
                                    .truncate(),
                            )
                            .on_hover_text(&self.status);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(match self.layout {
                                Layout::Source => tr(
                                    "Колесо · кадры   /   Ctrl + колесо · масштаб",
                                    "Wheel · frames   /   Ctrl + wheel · zoom",
                                ),
                                Layout::Mpr | Layout::Combined | Layout::Plane(_) => tr(
                                    "Колесо · срезы   /   Ctrl + колесо · масштаб",
                                    "Wheel · slices   /   Ctrl + wheel · zoom",
                                ),
                                Layout::Volume => tr(
                                    "Перетаскивание · вращение   /   Колесо · масштаб",
                                    "Drag · rotate   /   Wheel · zoom",
                                ),
                            })
                            .size(11.0)
                            .color(colors.text_secondary),
                        );
                    });
                });
            });
    }

    fn window_popup(&mut self, ui: &mut Ui) {
        let grayscale = self
            .inspected_series()
            .is_some_and(|series| series.frames[self.inspected_view().frame].grayscale());
        let response = ui.add_enabled(
            grayscale,
            Button::new(self.mouse.atoms(
                tr("Окно и уровень", "Window and level"),
                &[Tool::WindowLevel],
            )),
        );
        #[cfg(target_os = "android")]
        if response.clicked() {
            self.touch_window_open = true;
        }
        #[cfg(not(target_os = "android"))]
        Popup::menu(&response).show(|ui| {
            ui.set_min_width(240.0);
            self.window_controls(ui, false);
        });
        self.mouse_assignment(&response, Tool::WindowLevel);
    }

    fn window_controls(&mut self, ui: &mut Ui, touch: bool) {
        let original = self
            .original_window()
            .unwrap_or(self.inspected_view().window);
        let mut window = self.inspected_view().window;
        let width_max = original.width.max(4096.0) * 1.12;
        let center_max = (original.center.abs() + original.width).max(1800.0);
        ui.add(
            Slider::new(&mut window.width, 1.0..=width_max)
                .logarithmic(true)
                .clamping(SliderClamping::Edits)
                .text(tr("Ширина", "Width")),
        );
        ui.add(
            Slider::new(&mut window.center, -center_max..=center_max)
                .clamping(SliderClamping::Edits)
                .text(tr("Уровень", "Level")),
        );
        if self.layout != Layout::Volume {
            let calibrated = self.slice_has_hu();
            let presets = window_presets(original);
            let entries = || {
                presets
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| calibrated || *i == 8)
            };
            if touch {
                ui.add_space(6.0);
                let columns = if ui.available_width() >= 350.0 { 3 } else { 2 };
                let gap = ui.spacing().item_spacing.x * (columns - 1) as f32;
                let width = (ui.available_width() - gap) / columns as f32;
                egui::Grid::new("touch_window_presets")
                    .num_columns(columns)
                    .show(ui, |ui| {
                        for (cell, (index, (label, preset))) in entries().enumerate() {
                            let button = Button::new(format!("{} · {label}", index + 1))
                                .selected(window == preset)
                                .wrap();
                            if ui.add_sized([width, 44.0], button).clicked() {
                                window = preset;
                            }
                            if (cell + 1) % columns == 0 {
                                ui.end_row();
                            }
                        }
                    });
            } else {
                let selected = presets
                    .iter()
                    .enumerate()
                    .find(|(i, (_, preset))| (calibrated || *i == 8) && *preset == window)
                    .map_or(tr("Пользовательское", "Custom"), |(_, (label, _))| *label);
                ComboBox::from_id_salt("window_popup_presets")
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        for (index, (label, preset)) in entries() {
                            ui.selectable_value(
                                &mut window,
                                preset,
                                format!("{} · {label}", index + 1),
                            );
                        }
                    });
            }
        }
        self.set_window(window);
    }

    #[cfg(target_os = "android")]
    fn touch_window_modal(&mut self, ctx: &Context) {
        if !self.touch_window_open {
            return;
        }
        let dialog = Modal::new(Id::new("touch-window-level"))
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                let viewport = ctx.content_rect().size();
                ui.set_width((viewport.x - 44.0).clamp(180.0, 500.0));
                dialog_title(ui, tr("Окно и уровень", "Window and level"), "");
                ScrollArea::vertical()
                    .max_height((viewport.y - 112.0).max(110.0))
                    .show(ui, |ui| {
                        self.window_controls(ui, true);
                    });
                ui.add_space(8.0);
                ui.add_sized(
                    [ui.available_width(), 44.0],
                    Button::new(tr("Готово", "Done")),
                )
                .clicked()
            });
        // The tap that opens this modal must not also dismiss it via the backdrop.
        if dialog.inner
            || dialog.response.should_close()
            || ctx.input_mut(|input| input.consume_shortcut(&ESCAPE_KEY))
        {
            self.touch_window_open = false;
        }
    }

    fn flat_index(&self) -> Option<usize> {
        match self.layout {
            Layout::Plane(plane) => Some(plane.index()),
            Layout::Mpr | Layout::Combined if self.focused < 3 => Some(self.focused),
            _ => None,
        }
    }

    fn polarity(&mut self) -> Option<&mut bool> {
        if let Some(i) = self.flat_index() {
            return Some(&mut self.mpr_inverted[i]);
        }
        if self.layout != Layout::Source ||
            !self.inspected_series()?.frames.get(self.inspected_view().frame)?.grayscale() {
            return None;
        }
        let slot = self.grid_storage_slot(self.source_focus);
        Some(if slot == 0 { &mut self.source.inverted }
             else { &mut self.comparison[slot - 1].as_mut()?.view.inverted })
    }

    fn thickness_popup(&mut self, ui: &mut Ui) {
        let Some(series) = self.inspected_series_handle().cloned() else {
            return;
        };
        let view = self.inspected_view();
        let Some(frame) = series.frames.get(view.frame) else {
            return;
        };
        if radiograph(&series.modality) && frame.grayscale() {
            if let Some(value) = self.polarity() {
                invert_button(ui, value);
            }
            return;
        }
        let supported = self.layout != Layout::Source
            || (series.frames.len() > 1 && frame.grayscale() && frame.geometry.is_some());
        let mut thickness = view.thickness;
        ui.add_enabled_ui(supported, |ui| {
            ui.menu_button(tr("Толщина", "Thickness"), |ui| {
                ui.set_min_width(225.0);
                if let Some(native) = frame.thickness.filter(|_| self.layout == Layout::Source) {
                    ui.small(localized_format!(
                        "Исходный срез: {native:.2} мм",
                        "Acquired slice: {native:.2} mm"
                    ));
                }
                if self.layout.mpr() {
                    ui.horizontal(|ui| {
                        for method in Slab::ALL {
                            ui.selectable_value(&mut self.slab, method, method.label());
                        }
                    });
                } else {
                    ui.small(tr("Усреднение по толщине", "Average over slab"));
                }
                ui.add(
                    Slider::new(&mut thickness, 0.0..=50.0)
                        .step_by(0.5)
                        .custom_formatter(|value, _| {
                            if value == 0.0 {
                                tr("Один срез", "Single slice").into()
                            } else {
                                localized_format!("{value:.1} мм", "{value:.1} mm")
                            }
                        }),
                );
                ui.horizontal(|ui| {
                    for value in [0.0, 3.0, 5.0, 10.0, 20.0] {
                        let label = if value == 0.0 {
                            tr("Сбросить", "Reset").into()
                        } else {
                            format!("{value:.0}")
                        };
                        ui.selectable_value(&mut thickness, value, label);
                    }
                });
            });
        })
        .response
        .on_disabled_hover_text(tr(
            "Нужна монохромная серия с пространственной геометрией",
            "A grayscale spatial series is required",
        ));
        if thickness != self.inspected_view().thickness {
            self.measurements.cancel();
            let slot = self.inspected_slot();
            let view = if slot == 0 {
                &mut self.source
            } else {
                &mut self.comparison[slot - 1].as_mut().unwrap().view
            };
            view.thickness = thickness;
            if self.layout == Layout::Source && thickness > 0.0 && view.slab_volume.is_none() {
                match series.volume() {
                    Ok(volume) => view.slab_volume = Some(Arc::new(volume)),
                    Err(error) => {
                        view.thickness = 0.0;
                        self.status = localized_format!(
                            "Толщина недоступна · {error}",
                            "Slab unavailable · {error}"
                        );
                        self.status_error = true;
                    }
                }
            }
        }
    }

    fn volume_settings_window(&mut self, ctx: &Context) {
        if !self.volume_settings_open || cfg!(not(target_os = "android")) && self.layout.volume() {
            return;
        }
        let mut open = self.volume_settings_open;
        let title = if self.layout.volume() {
            tr("Параметры 3D", "3D settings")
        } else {
            tr("Маска сегментов", "Segmentation mask")
        };
        egui::Window::new(title)
            .id(Id::new("volume-settings"))
            .fade_in(false)
            .fade_out(false)
            .open(&mut open)
            .default_pos(ctx.content_rect().min + vec2(185.0, 120.0))
            .default_width(360.0)
            .max_height((ctx.content_rect().height() - 85.0).max(160.0))
            .collapsible(false)
            .vscroll(true)
            .show(ctx, |ui| {
                if self.layout.volume() {
                    self.reconstruction_controls(ui);
                } else {
                    self.segment_controls(ui);
                }
            });
        self.volume_settings_open = open;
    }

    fn cancel_surface(&mut self) {
        if let Some(pending) = self.surface_pending.take() {
            pending.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn clear_segment_mask(&mut self) {
        self.cancel_surface();
        self.surface = None;
        self.segment_mask = None;
        self.segment_selection.clear();
        self.segment_filter.clear();
        self.show_segment_overlay = false;
        self.update_segment_overlay();
        self.engine_status.clear();
    }

    fn update_segment_overlay(&mut self) {
        let overlay = self
            .segment_mask
            .as_ref()
            .filter(|_| self.show_segment_overlay && !self.segment_selection.is_empty())
            .map(|mask| {
                Arc::new(SegmentOverlay::new(
                    Arc::clone(mask),
                    &self.segment_selection,
                ))
            });
        if self.segment_overlay.is_some() || overlay.is_some() {
            self.segment_revision = self.segment_revision.wrapping_add(1);
        }
        self.segment_overlay = overlay;
    }

    fn apply_segment_selection(&mut self, ctx: &Context) {
        self.update_segment_overlay();
        self.cancel_surface();
        self.surface = None;
        self.engine_status.clear();
        self.style = RenderStyle::Surface;
        if let Some(mask) = self.segment_mask.clone()
            && !self.segment_selection.is_empty()
        {
            let selection = self.segment_selection.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            self.surface_pending = Some(SurfaceTask {
                cancel: Arc::clone(&cancel),
                importing: false,
            });
            self.task(ctx, move || {
                let result = mask.surface(&selection, &cancel).map(SurfaceUpdate::Mesh);
                Message::Surface(cancel, result)
            });
        }
    }

    fn segment_controls(&mut self, ui: &mut Ui) {
        let Some(mask) = self.segment_mask.clone() else {
            return;
        };
        let importing = self
            .surface_pending
            .as_ref()
            .is_some_and(|pending| pending.importing);
        let mut changed = false;
        ui.add_enabled_ui(!importing, |ui| {
            ui.separator();
            if ui
                .checkbox(
                    &mut self.show_segment_overlay,
                    tr("Наложение на 2D и MPR", "Overlay on 2D and MPR"),
                )
                .changed()
            {
                self.update_segment_overlay();
            }
            let selected = self.segment_selection.len();
            let count = mask.segments.len();
            egui::CollapsingHeader::new(localized_format!(
                "Сегменты · {selected} из {count}",
                "Segments · {selected} of {count}"
            ))
            .id_salt("surface-segment-list")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            selected < count,
                            Button::new(tr("Выбрать все", "Select all")),
                        )
                        .clicked()
                    {
                        self.segment_selection
                            .extend(mask.segments.iter().map(|segment| segment.key));
                        changed = true;
                    }
                    if ui
                        .add_enabled(selected > 0, Button::new(tr("Снять все", "Clear all")))
                        .clicked()
                    {
                        self.segment_selection.clear();
                        changed = true;
                    }
                });
                if count > 6 {
                    ui.add(
                        TextEdit::singleline(&mut self.segment_filter)
                            .hint_text(tr("Название или номер сегмента", "Segment name or number")),
                    );
                }
                let query = self.segment_filter.trim().to_lowercase();
                ScrollArea::vertical()
                    .id_salt("surface-segments")
                    .max_height(160.0)
                    .show(ui, |ui| {
                        let mut matched = false;
                        for segment in &mask.segments {
                            let id = segment.id;
                            if !query.is_empty()
                                && !id.to_string().contains(&query)
                                && segment
                                    .name
                                    .as_ref()
                                    .is_none_or(|name| !name.to_lowercase().contains(&query))
                            {
                                continue;
                            }
                            matched = true;
                            let label = segment.name.as_ref().map_or_else(
                                || localized_format!("Сегмент № {id}", "Segment #{id}"),
                                |name| format!("{name} · {id}"),
                            );
                            let mut visible = self.segment_selection.contains(&segment.key);
                            let changed_visibility = ui
                                .horizontal(|ui| {
                                    let (swatch, _) =
                                        ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                                    ui.painter().rect_filled(swatch, 2.0, segment.color);
                                    ui.checkbox(&mut visible, label).changed()
                                })
                                .inner;
                            if changed_visibility {
                                if visible {
                                    self.segment_selection.insert(segment.key);
                                } else {
                                    self.segment_selection.remove(&segment.key);
                                }
                                changed = true;
                            }
                        }
                        if !matched {
                            ui.small(tr("Сегменты не найдены", "No matching segments"));
                        }
                    });
            });
            ui.separator();
        });
        if changed {
            self.apply_segment_selection(ui.ctx());
        }
    }

    fn reconstruction_controls(&mut self, ui: &mut Ui) {
        #[cfg(target_os = "android")]
        ui.horizontal_wrapped(|ui| {
            for style in [
                RenderStyle::Vr,
                RenderStyle::Mip,
                RenderStyle::Minip,
                RenderStyle::Average,
            ] {
                ui.selectable_value(&mut self.style, style, style.label());
            }
            if ui
                .add_enabled(
                    self.segment_mask.is_some() && self.mesh_supported(),
                    Button::new(RenderStyle::Surface.label())
                        .selected(self.style == RenderStyle::Surface),
                )
                .clicked()
            {
                self.style = RenderStyle::Surface;
            }
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.mesh_supported()
                        && self.volume.is_some()
                        && self.surface_pending.is_none(),
                    Button::new(tr("Открыть маску .nii", "Open .nii mask")),
                )
                .on_disabled_hover_text(tr(
                    "Для поверхности нужен wgpu",
                    "Surface rendering requires wgpu",
                ))
                .clicked()
            {
                self.choose(ImportSource::Mask);
            }
            if self.surface_pending.is_some() {
                ui.spinner();
            }
            if (self.segment_mask.is_some() || self.surface_pending.is_some())
                && ui.small_button(tr("Убрать маску", "Remove mask")).clicked()
            {
                self.clear_segment_mask();
                if self.style == RenderStyle::Surface {
                    self.style = RenderStyle::Vr;
                }
            }
        });
        if !self.engine_status.is_empty() {
            ui.small(&self.engine_status);
        }
        self.segment_controls(ui);
        #[cfg(target_os = "android")]
        {
            let caps = self.capabilities();
            let active = caps.resolve(self.quality.profile);
            let before = self.quality.profile;
            ui.horizontal(|ui| {
                ui.label(tr("Профиль", "Profile"));
                ComboBox::from_id_salt("volume_profile")
                    .selected_text(self.quality.profile.label())
                    .show_ui(ui, |ui| {
                        for profile in [Profile::Auto, Profile::Basic, Profile::Advanced] {
                            ui.add_enabled_ui(
                                profile != Profile::Advanced || caps.supports_advanced(),
                                |ui| {
                                    ui.selectable_value(
                                        &mut self.quality.profile,
                                        profile,
                                        profile.label(),
                                    );
                                },
                            );
                        }
                    });
                ui.small(active.label());
            });
            let step = ui.add(
                Slider::new(&mut self.quality.step, 0.5..=2.5)
                    .step_by(0.05)
                    .text(tr("Шаг луча", "Ray step")),
            );
            self.lut_dragging |= step.dragged();
            if (before != self.quality.profile
                || step.drag_stopped()
                || (step.changed() && !step.dragged()))
                && let Err(error) = self.quality.save()
            {
                self.engine_status = format!("{error:#}");
            }
        }
        if self.style.is_projection() {
            self.lut_dragging |= ui
                .add(
                    Slider::new(&mut self.projection_depth, 0.0..=300.0)
                        .step_by(1.0)
                        .text(tr("Слой, мм", "Slab, mm"))
                        .custom_formatter(|v, _| {
                            if v == 0.0 {
                                tr("Весь объём", "Full volume").into()
                            } else {
                                format!("{v:.0}")
                            }
                        }),
                )
                .dragged();
        }
        #[cfg(target_os = "android")]
        ui.collapsing(
            tr("Производительность", "Performance"),
            |ui| {
                let pixels = self.volume.as_ref().map_or(0.0, |v| {
                    (v.size.iter().product::<usize>() * size_of::<f32>()) as f32 / 1048576.0
                });
                let ms = self.volume_build_ms;
                ui.small(localized_format!(
                    "Сборка объёма {ms:.1} мс · воксели {pixels:.0} МиБ",
                    "Volume build {ms:.1} ms · voxels {pixels:.0} MiB"
                ));
                if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu
                    && let Some(stats) = volume_wgpu::Renderer::metrics(state)
                {
                    let [w, h, d] = stats.texture;
                    let (encode, load, mib) = (
                        stats.encode_ms,
                        stats.load_ms,
                        stats.bytes as f32 / 1048576.0,
                    );
                    ui.small(localized_format!(
                        "Загрузка GPU {load:.1} мс · подготовка кадра CPU {encode:.2} мс",
                        "GPU upload {load:.1} ms · CPU frame encoding {encode:.2} ms"
                    ));
                    if let Some(gpu) = stats.gpu_ms {
                        ui.small(localized_format!(
                            "Проход 3D на GPU {gpu:.2} мс",
                            "3D pass on GPU {gpu:.2} ms"
                        ));
                    }
                    ui.small(localized_format!(
                        "Текстура {w}×{h}×{d} · {mib:.0} МиБ",
                        "Texture {w}×{h}×{d} · {mib:.0} MiB"
                    ));
                }
            },
        );
        ui.horizontal(|ui| {
            for (plane, yaw, pitch) in [
                (Plane::Axial, 0.0, std::f32::consts::FRAC_PI_2),
                (Plane::Coronal, 0.0, 0.0),
                (Plane::Sagittal, std::f32::consts::FRAC_PI_2, 0.0),
            ] {
                if ui.small_button(plane.name()).clicked() {
                    self.camera.yaw = yaw;
                    self.camera.pitch = pitch;
                }
            }
        });
        ui.checkbox(&mut self.crop_open, tr("Обрезка 3D", "3D cropping"));
        ui.add_enabled_ui(self.calibrated_volume, |ui| {
                ui.checkbox(&mut self.hide_support, tr("Скрыть стол и внешние объекты", "Hide table and external objects"))
                    .on_hover_text(tr(
                        "Скрываются отделённые опоры и мелкие объекты на краях поля. Полный объём можно вернуть здесь же.",
                        "Separated supports and small peripheral objects are hidden. Toggle to view the full volume.",
                    ));
            });
        if self.crop_open {
            self.crop_controls(ui);
        }
        if self.style == RenderStyle::Vr {
            #[cfg(target_os = "android")]
            {
                ui.label(tr("Сглаживание", "Smoothing"));
                self.lut_dragging |= ui
                    .add(
                        Slider::new(&mut self.smoothing, 0.0..=1.0)
                            .custom_formatter(|value, _| format!("{:.0} %", value * 100.0)),
                    )
                    .dragged();
            }
            self.lut_dragging |= ui
                .add(
                    Slider::new(&mut self.brightness, -0.5..=0.5)
                        .step_by(0.01)
                        .text(tr("Яркость", "Brightness")),
                )
                .dragged();
            self.lut_dragging |= ui
                .add(
                    Slider::new(&mut self.contrast, 0.5..=2.0)
                        .step_by(0.02)
                        .text(tr("Контраст", "Contrast")),
                )
                .dragged();
            self.lut_controls(ui);
            if std::env::var("VOXEL_DEVELOPER").as_deref() == Ok("1")
                && self.projection().windowed().is_none()
            {
                self.curve_controls(ui);
            }
            self.reconstruction_slots(ui);
        }
        if ui.button(tr("Сбросить вид", "Reset view")).clicked() {
            self.camera = Camera::default();
            self.source.transform = ImageTransform::default();
            self.mpr_transform = Default::default();
            self.mpr_rotation = [0.; 3];
            if let Some(center) = self.volume.as_ref().map(|volume| volume.center()) {
                self.set_cross(center);
            }
        }
    }

    fn curve_controls(&mut self, ui: &mut Ui) {
        ui.collapsing(
            tr("Цвет и прозрачность", "Color and opacity"),
            |ui| {
                if ui
                    .checkbox(
                        &mut self.curve.replace,
                        tr("Своя кривая RGBA", "Custom RGBA curve"),
                    )
                    .changed()
                {
                    if self.curve.replace {
                        let table = self.lut_preset.table();
                        self.curve.points =
                            std::array::from_fn(|i| table[i * (table.len() - 1) / 4]);
                    } else {
                        self.curve = Curve::default();
                    }
                }
                ui.small(if self.curve.replace {
                    tr(
                        "Цвет и непрозрачность в пяти точках диапазона",
                        "Color and opacity at five points in the intensity range",
                    )
                } else {
                    tr(
                        "Коэффициенты в пяти точках диапазона",
                        "Gain at five points in the intensity range",
                    )
                });
                let max = if self.curve.replace { 1.0 } else { 2.0 };
                egui::Grid::new("curve_control_points")
                    .striped(true)
                    .show(ui, |ui| {
                        for label in ["%", "R", "G", "B", tr("Непрозр.", "Opacity")] {
                            ui.small(label);
                        }
                        ui.end_row();
                        for (i, channels) in self.curve.points.iter_mut().enumerate() {
                            ui.small(format!("{}", i * 25));
                            for gain in channels {
                                self.lut_dragging |= ui
                                    .add(
                                        DragValue::new(gain)
                                            .range(0.0..=max)
                                            .speed(0.015)
                                            .max_decimals(2),
                                    )
                                    .dragged();
                            }
                            ui.end_row();
                        }
                    });
                if ui
                    .small_button(tr("Сбросить кривые", "Reset curves"))
                    .clicked()
                {
                    self.curve = Curve::default();
                }
            },
        );
    }

    fn reconstruction_slots(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Слот настроек 3D", "3D preset slot"));
            ui.add(DragValue::new(&mut self.preset_slot).range(1..=9));
            if ui.small_button(tr("Сохранить", "Save")).clicked() {
                let preset = UserPreset {
                    material: self.lut_preset,
                    curve: self.curve,
                    opacity: self.lut_opacity,
                    shift: self.lut_shift,
                    brightness: self.brightness,
                    contrast: self.contrast,
                    smoothing: self.smoothing,
                    window: (self.lut_preset == Preset::Gray || self.lut_preset.windowed().is_some())
                        .then_some([self.volume_window.center, self.volume_window.width]),
                };
                self.engine_status = match preset.save(self.preset_slot) {
                    Ok(()) => tr("Настройки сохранены", "Preset saved").into(),
                    Err(error) => format!("{error:#}"),
                };
            }
            if ui.small_button(tr("Загрузить", "Load")).clicked() {
                self.engine_status = match UserPreset::load(self.preset_slot) {
                    Ok(preset) if self.calibrated_volume || preset.material == Preset::Gray => {
                        self.legacy_lut = false;
                        self.lut_preset = preset.material;
                        self.volume_window = preset.window.map_or_else(
                            || preset.material.default_window().unwrap_or(self.source.window),
                            |[center, width]| Window::linear(center, width),
                        );
                        self.curve = preset.curve;
                        self.lut_opacity = preset.opacity;
                        self.lut_shift = preset.shift;
                        self.brightness = preset.brightness;
                        self.contrast = preset.contrast;
                        #[cfg(target_os = "android")]
                        { self.smoothing = preset.smoothing; }
                        tr("Настройки загружены", "Preset loaded").into()
                    }
                    Ok(_) => tr("Для этого пресета нужна КТ с HU", "This preset requires a CT series calibrated in HU").into(),
                    Err(error) => format!("{error:#}"),
                };
            }
        });
    }

    fn central(&mut self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        if self
            .oblique_drag
            .is_some_and(|(owner, _)| !self.touch.owns(touch::Pane::Mpr(owner)))
            && !ctx.input(|input| input.pointer.any_down())
        {
            self.oblique_drag = None;
        }
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(colors.background)
                    .inner_margin(Margin::symmetric(6, 5)),
            )
            .show(ctx, |ui| {
                if !self.touch_ui {
                    ui.spacing_mut().interact_size.y = 24.0;
                    ui.spacing_mut().button_padding = vec2(7.0, 3.0);
                    ui.spacing_mut().item_spacing = vec2(5.0, 3.0);
                }
                if self.series().is_some() {
                    self.workspace_bar(ui);
                    self.slice_controls(ui);
                    self.measurement_toolbar(ui);
                    ui.add_space(4.0);
                }
                let gap = 5.0;
                let area = ui.available_size().max(vec2(1.0, 1.0));
                let (rect, _) = ui.allocate_exact_size(area, Sense::hover());
                if self.layout != Layout::Source && self.volume.is_none() {
                    let message = self
                        .volume_error
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| tr("Подготовка объёма…", "Preparing volume…").into());
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        message,
                        FontId::proportional(16.0),
                        colors.text_secondary,
                    );
                    self.series_drop(ui, rect, None);
                    return;
                }
                if self.series().is_none() {
                    let painter = ui.painter();
                    painter.rect_filled(rect, 8.0, CANVAS);
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        if self.loading {
                            tr("Загрузка изображений…", "Loading images…")
                        } else {
                            tr(
                                "Откройте DICOM-файлы или подключитесь к PACS",
                                "Open DICOM files or connect to PACS",
                            )
                        },
                        FontId::proportional(16.0),
                        colors.text_secondary,
                    );
                    return;
                }
                match self.layout {
                    Layout::Source => {
                        if let Some(slot) = self.enlarged {
                            self.source_view(ui, rect, slot);
                        } else {
                            self.source_grid(ui, rect);
                        }
                    }
                    Layout::Volume => self.volume_view(ui, rect),
                    Layout::Combined => {
                        if let Some(slot) = self.enlarged {
                            if let Some(&plane) = self.mpr_planes.get(slot) {
                                self.plane_view(ui, rect, slot, plane);
                            } else {
                                self.volume_view(ui, rect);
                            }
                        } else {
                            for (slot, plane) in self.mpr_planes.into_iter().enumerate() {
                                self.plane_view(ui, Grid::Quad.rect(rect, slot), slot, plane);
                            }
                            self.volume_view(ui, Grid::Quad.rect(rect, 3));
                        }
                    }
                    Layout::Plane(plane) => self.plane_view(ui, rect, plane.index(), plane),
                    Layout::Mpr => {
                        if let Some(slot) = self.enlarged {
                            self.plane_view(ui, rect, slot, self.mpr_planes[slot]);
                        } else {
                            let split = rect.left() + (rect.width() - gap) * 0.55;
                            let middle = rect.center().y;
                            let panes = [
                                Rect::from_min_max(rect.min, pos2(split, rect.bottom())),
                                Rect::from_min_max(
                                    pos2(split + gap, rect.top()),
                                    pos2(rect.right(), middle - gap * 0.5),
                                ),
                                Rect::from_min_max(pos2(split + gap, middle + gap * 0.5), rect.max),
                            ];
                            for (index, (plane, pane)) in
                                self.mpr_planes.into_iter().zip(panes).enumerate()
                            {
                                self.plane_view(ui, pane, index, plane);
                            }
                        }
                    }
                }
                if self.layout != Layout::Source {
                    self.series_drop(ui, rect, None);
                }
            });
    }

    fn workspace_bar(&mut self, ui: &mut Ui) {
        let colors = theme::chrome(ui.ctx());
        let volume_error = self
            .volume_error
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        ui.horizontal(|ui| {
            let title = self
                .inspected_series()
                .map(Series::title_label)
                .unwrap_or(tr("Просмотр", "Viewer"));
            ui.allocate_ui_with_layout(
                vec2((ui.available_width() - 197.0).max(50.0), 24.0),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        Label::new(RichText::new(title).size(13.0).strong().color(colors.text))
                            .truncate(),
                    )
                    .on_hover_text(title);
                },
            );
            let frame = self
                .inspected_series()
                .map(|series| &series.frames[self.inspected_view().frame]);
            let native = frame.and_then(dicom::Frame::acquisition_plane);
            let can_reformat = self
                .inspected_series()
                .is_some_and(|series| series.frames.len() > 1)
                && frame.is_some_and(|frame| frame.geometry.is_some() && frame.grayscale());
            let current = self.requested_layout.unwrap_or(self.layout);
            ui.menu_button(tr("Проекции", "Projections"), |ui| {
                for plane in [Plane::Axial, Plane::Sagittal, Plane::Coronal] {
                    let layout = if native == Some(plane) {
                        Layout::Source
                    } else {
                        Layout::Plane(plane)
                    };
                    if ui
                        .add_enabled(
                            can_reformat || native == Some(plane),
                            Button::new(plane.name()).selected(current == layout),
                        )
                        .clicked()
                    {
                        self.request_layout(ui.ctx(), layout);
                        ui.close();
                    }
                }
                if ui
                    .selectable_label(
                        current == Layout::Source,
                        tr("Исходные кадры", "Source images"),
                    )
                    .clicked()
                {
                    self.request_layout(ui.ctx(), Layout::Source);
                    ui.close();
                }
            })
            .response
            .on_hover_text(match current {
                Layout::Plane(plane) => plane.name(),
                _ => native.map_or(tr("Исходные кадры", "Source images"), Plane::name),
            });
            for (layout, label, hint) in [
                (Layout::Source, "2D", tr("Исходные кадры", "Source images")),
                (
                    Layout::Mpr,
                    "MPR",
                    tr(
                        "Построить MPR выбранной серии",
                        "Build MPR for the selected series",
                    ),
                ),
                (
                    Layout::Combined,
                    "MPR + 3D",
                    tr("Открыть три среза и 3D", "Open three slices and 3D"),
                ),
                (
                    Layout::Volume,
                    "3D",
                    tr(
                        "Построить 3D выбранной серии",
                        "Build 3D for the selected series",
                    ),
                ),
            ] {
                if ui
                    .add_enabled(
                        self.series().is_some(),
                        Button::new(label).selected(
                            self.layout == layout || self.requested_layout == Some(layout),
                        ),
                    )
                    .on_hover_text(hint)
                    .clicked()
                {
                    self.request_layout(ui.ctx(), layout);
                }
            }
            if self.volume_pending.is_some() {
                ui.spinner();
            }
        });
        if self.layout != Layout::Volume && !volume_error.is_empty() {
            ui.colored_label(colors.error, volume_error);
        }
    }

    fn slice_controls(&mut self, ui: &mut Ui) {
        let colors = theme::chrome(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            if self.enlarged.is_some()
                && ui
                    .button(tr("Вернуть сетку", "Restore grid"))
                    .on_hover_text("Esc")
                    .clicked()
            {
                if !self.measurements.abort_edit() {self.enlarged = None;}
                self.measurements.cancel();
            }
            if self.layout.mpr() {
                ui.menu_button(tr("Перекрестие", "Crosshair"), |ui| {
                    ui.checkbox(
                        &mut self.show_cross,
                        tr("Показывать линии срезов", "Show slice lines"),
                    );
                    if self.in_oblique()
                        && ui
                            .button(tr("Сбросить плоскости", "Reset planes"))
                            .clicked()
                    {
                        self.oblique.reset();
                        self.measurements.cancel();
                        ui.close();
                    }
                });
            }
            #[cfg(not(target_os = "android"))]
            if self.layout.volume() {
                let mode = ComboBox::from_id_salt("reconstruction-projection")
                    .selected_text(self.style.label());
                mode.show_ui(ui, |ui| {
                    for style in [RenderStyle::Vr, RenderStyle::Mip, RenderStyle::Minip, RenderStyle::Average] {
                        ui.selectable_value(&mut self.style, style, style.label());
                    }
                    if self.segment_mask.is_some() && self.mesh_supported() {
                        ui.selectable_value(&mut self.style, RenderStyle::Surface, RenderStyle::Surface.label());
                    }
                });
                let button = ui.button(tr("Вид 3D", "3D view"));
                Popup::menu(&button)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_width(360.0_f32.min(ui.ctx().content_rect().width() - 24.0));
                        egui::ScrollArea::vertical()
                            .max_height((ui.ctx().content_rect().height() - 136.0).max(130.0))
                            .show(ui, |ui| self.reconstruction_controls(ui));
                    });
            }
            let settings_label = if self.layout.volume() {
                cfg!(target_os = "android").then(|| tr("Параметры 3D", "3D settings"))
            } else {
                self.segment_mask
                    .as_ref()
                    .map(|_| tr("Маска сегментов", "Segmentation mask"))
            };
            if settings_label.is_some_and(|label| {
                ui.selectable_label(self.volume_settings_open, label)
                    .clicked()
            }) {
                self.volume_settings_open = !self.volume_settings_open;
                ui.ctx().request_repaint();
            }
            if self.layout != Layout::Volume
                || (cfg!(target_os = "android") && self.volume_window_available())
            {
                self.window_popup(ui);
            }
            if self.layout != Layout::Volume {
                // Keep the following tools aligned when the active modality changes.
                ui.allocate_ui(vec2(96.0, ui.spacing().interact_size.y), |ui| {
                    self.thickness_popup(ui);
                });
            }
            if self.layout == Layout::Source && self.enlarged.is_none() {
                let mut grid = self.grid;
                ui.label(tr("Сетка", "Grid"));
                ComboBox::from_id_salt("series_grid")
                    .width(66.0)
                    .selected_text(grid.label())
                    .show_ui(ui, |ui| {
                        for value in Grid::ALL {
                            ui.selectable_value(&mut grid, value, value.label());
                        }
                    });
                if grid != self.grid {
                    self.set_grid(grid);
                }
                if self.grid != Grid::Single {
                    let label = self
                        .link
                        .as_ref()
                        .map_or(tr("Связать", "Link"), Link::label);
                    if ui
                        .add_enabled(
                            self.can_link(),
                            Button::new(label).selected(self.link.is_some()),
                        )
                        .on_hover_text(tr(
                            "Связать по координатам DICOM или от отмеченных кадров · Shift+L",
                            "Link by DICOM position or from the current frames · Shift+L",
                        ))
                        .on_disabled_hover_text(tr(
                            "Добавьте две серии с несколькими кадрами",
                            "Add two series with multiple frames",
                        ))
                        .clicked()
                    {
                        self.toggle_link();
                    }
                }
                ui.separator();
            }
            if self.layout == Layout::Source || self.layout.mpr() {
                ui.add_enabled_ui(self.layout == Layout::Source || self.flat_index().is_some(), |ui| {
                    self.rotation_menu(ui);
                });
            }
        });
        #[cfg(not(target_os = "android"))]
        if self.layout.volume() && self.style != RenderStyle::Surface {
            ui.horizontal_wrapped(|ui| {
                if self.style == RenderStyle::Vr {
                    ui.label(tr("Пресет 3D", "3D preset"));
                    self.lut_selector(ui);
                    if self.lut_preset.windowed().is_some()
                        && std::env::var("VOXEL_DEVELOPER").as_deref() == Ok("1")
                    {
                        ui.checkbox(&mut self.legacy_lut, "Legacy LUT");
                    }
                }
                if self.volume_window_available() {
                    self.volume_window_controls(ui);
                }
            });
        }
        if self.layout == Layout::Source && !self.compare_error.is_empty() {
            ui.colored_label(colors.error, &self.compare_error);
        }
    }

    fn slice_has_hu(&self) -> bool {
        if self.layout.mpr() {
            self.volume
                .as_ref()
                .is_some_and(|volume| volume.slices.iter().any(|slice| slice.hu))
        } else {
            self.inspected_series()
                .is_some_and(|series| series.frames[self.inspected_view().frame].hu)
        }
    }

    fn original_window(&self) -> Option<Window> {
        let series = self.inspected_series()?;
        Some(
            series.frames[self.inspected_view().frame]
                .window
                .unwrap_or(series.window),
        )
    }

    fn lut_selector(&mut self, ui: &mut Ui) {
        // Match the old indicator's 13.4 pt advance without drawing a font glyph.
        const SLOT: f32 = 13.4;
        let spacer = egui::Atom {
            size: Some(vec2((SLOT - ui.spacing().icon_spacing).max(0.0), 0.0)),
            ..Default::default()
        };
        let label = format!("{} ", self.lut_preset.label());
        let response = ui.menu_button((label, spacer), |ui| self.lut_menu_items(ui)).response;
        let center = response.rect.right_center()
            - vec2(ui.spacing().button_padding.x + SLOT * 0.5, 0.0);
        let color = ui.style().interact(&response).text_color();
        ui.painter().add(Shape::line(
            vec![center + vec2(-4.0, -2.0), center + vec2(0.0, 2.0), center + vec2(4.0, -2.0)],
            Stroke::new(1.5, color),
        ));
    }

    fn lut_menu_items(&mut self, ui: &mut Ui) {
        ui.menu_button(tr("Универсальные LUT", "Universal LUTs"), |ui| {
            for preset in Preset::ALL {
                self.preset_entry(ui, preset);
            }
            #[cfg(not(target_os = "android"))]
            self.preset_entry(ui, Preset::HighestDensity);
        });
        ui.menu_button(tr("Тканевые пресеты КТ", "CT Tissue Presets"), |ui| {
            #[cfg(not(target_os = "android"))]
            self.preset_entry(ui, Preset::CtBone);
            for tissue in crate::lut::Tissue::ALL {
                self.preset_entry(ui, Preset::Experimental(tissue));
            }
        });
    }

    fn preset_entry(&mut self, ui: &mut Ui, preset: Preset) {
        let mut label = preset.label().to_owned();
        if let Preset::Experimental(t) = preset && t != crate::lut::Tissue::Heart {
            label.push_str(tr(" (эксп.)", " (experimental)"));
        }
        if self.lut_preset == preset {
            label.insert_str(0, "✔ ");
        }
        let mut button = Button::new(label).selected(self.lut_preset == preset);
        if let Some(i) = Preset::ALL.into_iter().position(|p| clinical_preset(p) == preset) {
            button = button.shortcut_text(PRESET_KEYS[i].name());
        }
        if ui.add_enabled(self.calibrated_volume || preset == Preset::Gray, button)
            .on_disabled_hover_text(tr("Нужна серия КТ с калибровкой HU", "Requires a CT series calibrated in HU"))
            .clicked()
        {
            self.select_preset(preset);
            ui.close_kind(egui::UiKind::Menu);
        }
    }

    fn volume_window_controls(&mut self, ui: &mut Ui) {
        let mut window = self.active_volume_window();
        let width = ui.add(DragValue::new(&mut window.width)
            .range(1.0..=131072.0).speed(2.0).prefix("WW "));
        let level = ui.add(DragValue::new(&mut window.center)
            .range(-65536.0..=65536.0).speed(1.0).prefix("WL "));
        self.lut_dragging |= width.dragged() || level.dragged();
        if width.changed() || level.changed() {
            self.set_volume_window(window);
        }
        if ui.small_button(tr("Сбросить окно 3D", "Reset 3D window")).clicked() {
            let preset_window = (self.style == RenderStyle::Vr)
                .then(|| self.lut_preset.default_window()).flatten();
            let series_window = self.primary.as_ref().map_or(self.source.window, |series| series.window);
            self.set_volume_window(preset_window.unwrap_or(series_window));
        }
    }

    fn lut_controls(&mut self, ui: &mut Ui) {
        ui.separator();
        #[cfg(target_os = "android")]
        self.lut_selector(ui);
        let table = self.projection().transfer.table();
        let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
        let step = strip.width() / 56.0;
        for i in 0..56 {
            let [r, g, b, a] = table[i * (table.len() - 1) / 55];
            let color = Color32::from_rgb((255.0 * r) as u8, (255.0 * g) as u8, (255.0 * b) as u8)
                .gamma_multiply((a * self.lut_opacity * 13.0).clamp(0.03, 1.0));
            let x = strip.left() + i as f32 * step;
            ui.painter().rect_filled(
                Rect::from_min_size(pos2(x, strip.top()), vec2(step + 0.5, strip.height())),
                0.0,
                color,
            );
        }
        labeled_value(
            ui,
            tr("Непрозрачность", "Opacity"),
            &format!("{:.0} %", self.lut_opacity * 100.0),
        );
        self.lut_dragging |= ui
            .add(Slider::new(&mut self.lut_opacity, 0.05..=3.0).show_value(false))
            .dragged();
        if self.calibrated_volume && self.lut_preset != Preset::Gray
            && self.projection().windowed().is_none()
        {
            labeled_value(
                ui,
                tr("Сдвиг LUT", "LUT offset"),
                &format!("{:+.0} HU", self.lut_shift),
            );
            self.lut_dragging |= ui
                .add(Slider::new(&mut self.lut_shift, -300.0..=300.0).show_value(false))
                .dragged();
        }
    }

    fn select_preset(&mut self, preset: Preset) {
        self.style = RenderStyle::Vr;
        self.legacy_lut = false;
        if self.lut_preset != preset {
            self.volume_window = preset.default_window().unwrap_or(self.source.window);
        }
        self.lut_preset = preset;
        self.lut_shift = 0.0;
    }

    fn crop_controls(&mut self, ui: &mut Ui) {
        for (axis, name) in [
            tr("Право — лево", "Right to left"),
            tr("Перед — зад", "Anterior to posterior"),
            tr("Низ — верх", "Inferior to superior"),
        ]
        .into_iter()
        .enumerate()
        {
            ui.small(name);
            let mut start = (self.crop.low[axis] * 100.0).round() as i32;
            let mut end = (self.crop.high[axis] * 100.0).round() as i32;
            ui.horizontal(|ui| {
                let width = (ui.available_width() - ui.spacing().item_spacing.x) * 0.5;
                let low = ui.add_sized(
                    [width, 24.0],
                    DragValue::new(&mut start)
                        .range(0..=end - 1)
                        .prefix(tr("От ", "From "))
                        .suffix(" %")
                        .speed(0.4),
                );
                let high = ui.add_sized(
                    [width, 24.0],
                    DragValue::new(&mut end)
                        .range(start + 1..=100)
                        .prefix(tr("До ", "To "))
                        .suffix(" %")
                        .speed(0.4),
                );
                self.crop_dragging |= low.dragged() || high.dragged();
            });
            self.crop.low[axis] = start as f32 / 100.0;
            self.crop.high[axis] = end as f32 / 100.0;
        }
        if ui.button(tr("Сбросить обрезку", "Reset crop")).clicked() {
            self.crop = Crop::default();
        }
    }

    fn current_slice(&self) -> Option<Slice> {
        match self.layout {
            Layout::Source if self.inspected_series().is_some() => {
                let view = self.inspected_view();
                let index = if cfg!(target_os = "android") {
                    view.frame
                } else {
                    view.displayed.as_ref().map_or(view.frame, |image| image.index)
                };
                Some(Slice::Source(index))
            }
            Layout::Combined if self.focused == 3 => None,
            Layout::Mpr | Layout::Combined | Layout::Plane(_) => {
                let index = match self.layout {
                    Layout::Plane(plane) => plane.index(),
                    _ => self.focused.min(2),
                };
                let plane = self.mpr_plane(index)?;
                let volume = self.volume.as_deref()?;
                let field = self.in_oblique().then(|| self.oblique.field(volume, plane));
                let request = self.mpr_request(volume, plane, field, false, index);
                self.mpr[index]
                    .ready(request.key)
                    .then_some(request.key.slice)
            }
            _ => None,
        }
    }

    fn mpr_plane(&self, index: usize) -> Option<Plane> {
        match self.layout {
            Layout::Mpr | Layout::Combined => self.mpr_planes.get(index).copied(),
            Layout::Plane(plane) if index == plane.index() => Some(plane),
            _ => None,
        }
    }

    fn set_mpr_projection(&mut self, ctx: &Context, index: usize, plane: Plane) {
        if self.mpr_plane(index) == Some(plane) {
            return;
        }
        if matches!(self.layout, Layout::Mpr | Layout::Combined) {
            self.mpr_planes[index] = plane;
            self.mpr[index].frame = None;
            self.mpr_transform[index] = ImageTransform::default();
            self.mpr_rotation[index] = 0.;
            self.focused = index;
            self.oblique_drag = None;
            self.measurements.cancel();
            ctx.request_repaint();
        } else {
            self.request_layout(ctx, Layout::Plane(plane));
        }
    }

    fn mpr_slice_id(&self, volume: &Volume, plane: Plane, field: Option<ObliqueField>) -> Slice {
        if let Some(field) = field {
            let distance = (field.distance(self.cross) * 1000.0).round() as i32;
            Slice::Oblique(plane, self.oblique.revision(plane), distance)
        } else {
            let n = plane.axes().2;
            Slice::Mpr(plane, slice_index(volume, self.cross[n], n))
        }
    }

    fn mpr_request(
        &self,
        volume: &Volume,
        plane: Plane,
        field: Option<ObliqueField>,
        scrubbing: bool,
        index: usize,
    ) -> MprRequest {
        MprRequest {
            key: MprKey {
                slice: self.mpr_slice_id(volume, plane, field),
                window: self.source.window,
                thickness: self.source.thickness,
                slab: self.slab,
                moving: (REDUCE_RESOLUTION_WHILE_SCROLLING && scrubbing)
                    || (field.is_some() && self.oblique_drag.is_some()),
                overlay: self.segment_revision,
                inverted: self.mpr_inverted[index],
            },
            cross: self.cross,
            field,
            planes: self.oblique,
        }
    }

    fn view_input_available(&self) -> bool {
        #[cfg(target_os = "android")]
        if self.android_import || self.android_picking || self.touch_window_open {
            return false;
        }
        self.picker.is_none()
            && !self.confirm_clear
            && !self.vault.open
            && !self.catalog.open
            && self.pacs.log_export.is_none()
            && self.export.is_none()
            && !self.settings_open
            && self.compare_picker.is_none()
            && self.measurements.text_note.is_none()
    }

    fn can_drag_series(&self, ctx: &Context) -> bool {
        !self.loading && self.view_input_available() && !Popup::is_any_open(ctx)
    }

    fn shortcuts_available(&self, ctx: &Context) -> bool {
        self.view_input_available() && !Popup::is_any_open(ctx) && !text_field_focused(ctx)
    }

    fn select_tool(&mut self, tool: Tool) {
        self.assign_tool(PointerButton::Primary, tool);
    }

    fn assign_tool(&mut self, button: PointerButton, tool: Tool) {
        if self.mouse.get(button) != tool {
            self.mouse.set(button, tool);
            self.measurements.cancel();
            if tool != Tool::Scroll {
                self.playing = false;
            }
        }
    }

    fn tool_available(&self, tool: Tool) -> bool {
        match tool {
            Tool::Idle => false,
            Tool::Scroll | Tool::Pan | Tool::Zoom | Tool::Loupe => true,
            Tool::WindowLevel => {
                self.inspected_series()
                    .is_some_and(|series| series.frames[self.inspected_view().frame].grayscale())
                    && (self.layout != Layout::Volume
                        || self.volume_window_available())
            }
            Tool::RotateImage => self.layout == Layout::Source || self.layout.mpr(),
            Tool::Length => self.layout != Layout::Volume || self.ruler_3d_available(),
            Tool::Hu => self.layout != Layout::Volume && self.slice_has_hu(),
            _ => self.layout != Layout::Volume,
        }
    }

    fn mouse_assignment(&mut self, response: &Response, tool: Tool) {
        if response.clicked_by(PointerButton::Middle) {
            self.assign_tool(PointerButton::Middle, tool);
        }
        Popup::context_menu(response)
            .id(response.id.with("mouse-button-assignment"))
            .show(|ui| {
                ui.strong(tool.label());
                for button in mouse::BUTTONS {
                    let assigned = self.mouse.get(button) == tool;
                    if ui
                        .selectable_label(assigned, mouse::label(button))
                        .clicked()
                    {
                        self.assign_tool(button, tool);
                        ui.close();
                    }
                }
            });
    }

    fn tool_button(&mut self, ui: &mut Ui, tool: Tool) {
        let is_orbit = tool == Tool::Scroll && self.layout == Layout::Volume;
        let label = if is_orbit {
            tr("Вращение", "Rotate")
        } else if tool == Tool::Length && self.layout == Layout::Volume {
            tr("Линейка 3D", "3D ruler")
        } else {
            tool.label()
        };
        let help = if is_orbit {
            tr(
                "Перетаскивайте для вращения 3D",
                "Drag to rotate the volume",
            )
        } else if tool == Tool::Length && self.layout.volume() {
            tr(
                "В 3D выберите две точки на объёме DVR или поверхности. На срезах проведите линию.",
                "In 3D, pick two points on the DVR volume or mesh. On slices, draw a line.",
            )
        } else {
            tool.help()
        };
        let key = tool_hotkey(tool).map_or("", |(_, _, key)| key);
        let response = ui
            .add_enabled(
                self.tool_available(tool),
                Button::new(self.mouse.atoms(label, &[tool]))
                    .selected(self.mouse.get(PointerButton::Primary) == tool),
            )
            .on_hover_text(format!(
                "{help}  {key}\n{}",
                tr(
                    "ПКМ · назначить кнопку мыши",
                    "Right-click · assign a mouse button"
                ),
            ));
        if response.clicked() {
            self.select_tool(tool);
            ui.close();
        }
        self.mouse_assignment(&response, tool);
    }

    fn tool_menu(&mut self, ui: &mut Ui, label: &str, tools: [Tool; 2]) {
        let response = ui.add(Button::new(self.mouse.atoms(label, &tools)));
        Popup::menu(&response).show(|ui| {
            ui.set_min_width(143.0);
            for tool in tools {
                self.tool_button(ui, tool);
            }
        });
    }

    fn rotation_menu(&mut self, ui: &mut Ui) {
        let active = self.mouse.get(PointerButton::Primary) == Tool::RotateImage;
        let response = ui.add(
            Button::new(
                self.mouse
                    .atoms(tr("Поворот", "Rotate"), &[Tool::RotateImage]),
            )
            .selected(active),
        );
        Popup::menu(&response).show(|ui| {
            self.tool_button(ui, Tool::RotateImage);
            let slot = self.grid_storage_slot(self.inspected_slot());
            let angle = if let Some(index) = self.flat_index() {
                &mut self.mpr_rotation[index]
            } else if slot == 0 {
                &mut self.source.rotation
            } else {
                &mut self.comparison[slot - 1].as_mut().unwrap().view.rotation
            };
            let mut degrees = angle.to_degrees();
            if ui
                .add(
                    Slider::new(&mut degrees, -180.0..=180.0)
                        .suffix("°")
                        .custom_formatter(|val, _| format!("{val:.1}")),
                )
                .changed()
            {
                *angle = degrees.to_radians();
            }
            ui.horizontal(|ui| {
                if ui
                    .button("−90°")
                    .on_hover_text(tr("На 90° влево", "Rotate 90° left"))
                    .clicked()
                {
                    *angle = centered_angle(*angle - std::f32::consts::FRAC_PI_2);
                    ui.close();
                }
                if ui
                    .button("+90°")
                    .on_hover_text(tr("На 90° вправо", "Rotate 90° right"))
                    .clicked()
                {
                    *angle = centered_angle(*angle + std::f32::consts::FRAC_PI_2);
                    ui.close();
                }
                if ui.button(tr("Сбросить", "Reset")).clicked() {
                    *angle = 0.0;
                    ui.close();
                }
            });
        });
    }

    fn measurement_toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            self.tool_button(ui, Tool::Scroll);
            self.tool_button(ui, Tool::Pan);
            if cfg!(not(target_os = "android")) && self.layout == Layout::Volume
                && self.volume_window_available()
            {
                self.tool_button(ui, Tool::WindowLevel);
            }
            if self.touch.settings.enabled
                && (self.touch.detected || self.touch_ui)
                && self.layout != Layout::Volume
            {
                ui.toggle_value(&mut self.touch.swipe, tr("Свайп срезов", "Slice swipe"))
                    .on_hover_text(tr(
                        "Вертикальный свайп двумя пальцами",
                        "Vertical two-finger swipe",
                    ));
            }
            self.tool_menu(
                ui,
                tr("Масштаб / лупа", "Zoom / Loupe"),
                [Tool::Zoom, Tool::Loupe],
            );
            if matches!(self.layout, Layout::Mpr | Layout::Combined)
                && ui
                    .selectable_label(self.oblique_enabled, "Multi Oblique")
                    .on_hover_text(tr(
                        "Наклоняйте линии и захватывайте центр для перемещения",
                        "Drag lines to tilt and the center to move",
                    ))
                    .clicked()
            {
                self.oblique_enabled = !self.oblique_enabled;
                self.oblique_drag = None;
                self.measurements.cancel();
                self.set_cross(self.cross);
            }
            ui.separator();
            self.tool_button(ui, Tool::Length);
            if self.layout != Layout::Volume {
                self.tool_menu(ui, tr("Углы", "Angles"), [Tool::Angle, Tool::Cobb]);
                self.tool_button(ui, Tool::Ellipse);
                self.tool_button(ui, Tool::Outline);
                self.tool_button(ui, Tool::Hu);
                if let Some(slice) = self.current_slice()
                    && let Some(key) = self.inspected_series().map(|series| series.key.clone())
                    && ui
                        .add_enabled(
                            self.measurements.last(&key, slice).is_some(),
                            Button::new(tr("Удалить", "Remove")),
                        )
                        .on_hover_text("Delete · Ctrl+Z")
                        .clicked()
                {
                    self.measurements.remove(&key, slice);
                }
            }
            if self.layout.volume()
                && self.focused == 3
                && let Some(series) = self.primary.as_ref()
                && self.measurements.has_volume_ruler(&series.key)
                && ui
                    .button(tr("Удалить", "Remove"))
                    .on_hover_text("Delete · Ctrl+Z")
                    .clicked()
            {
                self.measurements.remove_volume_ruler(&series.key);
            }
        });
    }

    #[cfg(not(target_os = "android"))]
    fn source_grid_driver(&self, ui: &Ui, rect: Rect) -> usize {
        let (pointer, primary_drag) = ui.input(|input| {
            let pointer = &input.pointer;
            (
                pointer.latest_pos(),
                input.focused && !input.any_touches()
                    && (pointer.primary_down() || pointer.button_released(PointerButton::Primary)),
            )
        });
        // While a slider owns the drag, propagate from its viewport before any
        // linked followers, even when the pointer is over a different pane.
        if primary_drag
            && let Some(id) = ui.ctx().dragged_id().or_else(|| ui.ctx().drag_stopped_id())
            && let Some(slot) = ui.ctx().data(|data| {
                (0..self.grid.len()).find(|&slot| {
                    let key = ui.id().with(("source_slider", slot));
                    data.get_temp::<Id>(key) == Some(id)
                })
            })
            && self.slot_series(slot).is_some_and(|series| series.frames.len() > 1)
        {
            return slot;
        }
        pointer
            .and_then(|point| {
                (0..self.grid.len()).find(|&slot| self.grid.rect(rect, slot).contains(point))
            })
            .unwrap_or(self.source_focus.min(self.grid.len() - 1))
    }

    fn source_grid(&mut self, ui: &mut Ui, rect: Rect) {
        #[cfg(not(target_os = "android"))]
        let driver = self.source_grid_driver(ui, rect);
        #[cfg(target_os = "android")]
        let driver = 0;
        self.source_view(ui, self.grid.rect(rect, driver), driver);
        for slot in (0..self.grid.len()).filter(|&slot| slot != driver) {
            self.source_view(ui, self.grid.rect(rect, slot), slot);
        }
    }

    fn source_view(&mut self, ui: &mut Ui, rect: Rect, slot: usize) {
        self.paint_source_view(ui, rect, slot);
        self.series_drop(ui, rect, Some(slot));
    }

    fn series_drop(&mut self, ui: &mut Ui, rect: Rect, slot: Option<usize>) {
        if self.series_drag.is_none() || !self.can_drag_series(ui.ctx()) {
            return;
        }
        let (released, point) = ui.input(|input| {
            let released = input.events.iter().rev().find_map(|event| match event {
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } => Some(*pos),
                _ => None,
            });
            (
                released.is_some(),
                released.or_else(|| input.pointer.latest_pos()),
            )
        });
        if !point.is_some_and(|point| {
            rect.intersect(ui.clip_rect()).contains(point)
                && ui
                    .ctx()
                    .layer_id_at(point)
                    .is_none_or(|layer| layer == ui.layer_id())
        }) {
            return;
        }
        if released {
            let drag = self.series_drag.take().unwrap();
            if let Some(slot) = slot {
                self.open_in_grid(ui.ctx(), slot, drag.key);
            } else {
                self.drop_reconstruction(ui.ctx(), drag.key);
            }
            ui.ctx().request_repaint();
            return;
        }

        let colors = theme::chrome(ui.ctx());
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_stroke(
            rect.shrink(2.0),
            colors.rounding,
            Stroke::new(2.0_f32, colors.accent),
            StrokeKind::Inside,
        );

        let label = slot.map_or_else(
            || tr("Перестроить", "Reconstruct").to_string(),
            |slot| localized_format!("Открыть в окне {}", "Open in pane {}", slot + 1),
        );
        let label =
            painter.layout_no_wrap(label, FontId::proportional(11.0), colors.selection_text);
        let badge = Rect::from_center_size(
            pos2(rect.center().x, rect.top() + 15.0),
            label.size() + vec2(16.0, 6.0),
        );
        painter.rect_filled(badge, colors.rounding, colors.selection);
        painter.galley(
            badge.center() - label.size() * 0.5,
            label,
            colors.selection_text,
        );
    }

    fn paint_source_view(&mut self, ui: &mut Ui, rect: Rect, slot: usize) {
        #[cfg(not(target_os = "android"))]
        let nav_pass = nav_trace::begin();
        let Some(series) = self.slot_series(slot).cloned() else {
            let painter = pane(
                ui,
                rect,
                false,
                tr("Панель сравнения", "Comparison pane"),
                BLUE,
                None,
            );
            let center = rect.center();
            let button = Rect::from_center_size(center, vec2(160.0, 34.0));
            if ui
                .put(button, Button::new(tr("+ Серия", "+ Series")))
                .clicked()
            {
                self.choose_comparison(slot);
            }
            painter.text(
                center + vec2(0.0, 31.0),
                Align2::CENTER_CENTER,
                tr("Перетащите серию сюда", "Drag a series here"),
                FontId::proportional(11.0),
                MUTED,
            );
            return;
        };
        let count = series.frames.len();
        let slider_width = slider_width(self.touch_ui);
        let touch_tool = self.mouse.get(PointerButton::Primary);
        let precision = precision_tool(touch_tool) || self.measurements.arrow.is_some();
        let show_play = count > 1 && (self.grid == Grid::Single || self.enlarged.is_some());
        let show_choose = self.grid != Grid::Single;
        let controls_height = if show_choose || show_play {
            if self.touch_ui { 46.0 } else { 27.0 }
        } else {
            0.0
        };
        let canvas = Rect::from_min_max(
            rect.min,
            rect.max - vec2(if count > 1 { slider_width } else { 0.0 }, controls_height),
        );
        let response = ui.interact(
            canvas,
            ui.id().with(("source", slot)),
            Sense::click_and_drag(),
        );
        let touched = self.touch.take(touch::Zone {
            pane: touch::Pane::Source(slot),
            bounds: content(canvas),
            layer: ui.layer_id(),
            measure: precision,
        });
        let (mut wheel, ctrl) = scroll(ui, &response);
        let mut action = self.mouse.gesture(&response, |tool| match tool {
            Tool::Hu => series.frames[self.slot_view(slot).unwrap().frame].hu,
            Tool::WindowLevel => series.frames[self.slot_view(slot).unwrap().frame].grayscale(),
            _ => true,
        });
        if mouse::BUTTONS
            .iter()
            .any(|&button| response.clicked_by(button))
            || response.drag_started()
            || wheel != 0
            || !touched.is_empty()
        {
            if self.source_focus != slot {
                self.measurements.cancel();
            }
            self.source_focus = slot;
        }
        self.measurements
            .editor
            .sources
            .insert(series.key.clone(), Arc::downgrade(&series));
        let editing = self.measurements.claim(
            &response,
            &series.key,
            Slice::Source(self.slot_view(slot).unwrap().frame),
        );
        if editing {
            action.tool = Tool::Idle;
            wheel = 0;
            self.playing = false;
        }
        let can_enlarge = self.view_input_available();
        let defer_click = click_measurement(touch_tool) || self.measurements.arrow.is_some();
        let clicks = if editing { PaneClicks::default() } else {
            self.measurements.pane_clicks(&response,can_enlarge,defer_click)
        };
        let touch_enlarge = cfg!(target_os = "android") && touched.contains(&TouchGesture::Reset);
        if clicks.enlarge || touch_enlarge {
            self.toggle_enlargement(slot);
        }
        let view = if slot == 0 {
            &mut self.source
        } else {
            &mut self.comparison[slot - 1].as_mut().unwrap().view
        };
        let start_frame = view.frame;
        let zooming = ctrl || action.tool == Tool::Zoom;
        let drag = drag_slice_steps(action, &mut view.drag_steps, &response);
        let shift = drag + touch_scroll(&touched)
            - if zooming || self.measurements.drawing.is_some() {
                0
            } else {
                wheel
            };
        let frame_value =
            (view.frame as isize + shift as isize).clamp(0, count as isize - 1) as usize;
        let (frame_value, slider_response) = if count > 1 {
            let (frame_value, response) = right_frame_slider(
                ui,
                canvas,
                slider_width,
                ("source_slider", slot),
                frame_value,
                count,
            );
            (frame_value, Some(response))
        } else {
            (frame_value, None)
        };
        let slider = slider_response.as_ref().and_then(touch_slider_id);
        let changed = frame_value != view.frame;
        let link_preview = self.link.as_mut().and_then(|link| {
            let now = ui.input(|input| input.time);
            if cfg!(target_os = "android") && (changed || slider.is_some()) {
                link.scroll_from(slot, now);
            }
            link.scroll_preview(slot, now)
        });
        if let Some((remaining, _)) = link_preview {
            ui.ctx().request_repaint_after(remaining);
        }
        let following = link_preview.is_some_and(|(_, following)| following);
        let scrubbing = slider.is_some() || link_preview.is_some();
        if changed {
            self.source_focus = slot;
            self.playing = false;
            self.measurements.cancel();
            view.set_frame(frame_value);
        }
        let preview_frame = if following {
            view.linked_preview_frame()
        } else {
            view.frame
        };
        let requested = &series.frames[view.frame];
        let reading = if requested.deferred() {
            view.read_frame(
                ui.ctx(),
                &series.frames,
                slider.is_some() || following,
                preview_frame,
            )
        } else {
            None
        };
        let decoded = if requested.deferred() {
            reading
                .as_ref()
                .and_then(|(index, result)| Some((*index, result.as_ref().ok()?.as_ref())))
        } else if series.frames[preview_frame].deferred() {
            Some((view.frame, requested))
        } else {
            Some((preview_frame, &series.frames[preview_frame]))
        };
        if following && decoded.is_some_and(|(index, _)| index != view.frame) {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        // The low bit distinguishes opposite polarities in the preview cache.
        let inverted = view.inverted && requested.grayscale();
        let overlay_revision = (if slot == 0 { self.segment_revision } else { 0 } << 1) | u64::from(inverted);
        let mut limit = ui.input(|i| i.max_texture_side);
        #[cfg(target_os = "android")]
        let asynchronous = false;
        #[cfg(not(target_os = "android"))]
        let asynchronous = {
            let enabled = requested.deferred()
                || requested.dimensions.iter().product::<usize>() >= 128 * 128
                || view.thickness > 0.0
                || slot == 0 && self.segment_overlay.is_some();
            if enabled {
                view.update_source_target(ui.ctx(), crate::compare::SourceRequest {
                    index: view.frame,
                    window: view.window,
                    thickness: view.thickness,
                    overlay: overlay_revision,
                    limit,
                });
            }
            enabled
        };
        let decoded_for_display = decoded.filter(|_| !asynchronous);
        let displayed_index = decoded_for_display.map_or_else(
            || {
                view.displayed
                    .as_ref()
                    .map_or(view.frame, |image| image.index)
            },
            |(index, _)| index,
        );
        #[cfg(not(target_os = "android"))]
        let displayed_frame = view.displayed.as_ref().filter(|_| asynchronous)
            .and_then(|image| image.frame_data.clone());
        #[cfg(target_os = "android")]
        let displayed_frame: Option<Arc<dicom::Frame>> = None;
        let frame = displayed_frame.as_deref().unwrap_or_else(|| {
            decoded_for_display.map_or(&series.frames[displayed_index], |(_, frame)| frame)
        });
        let ready = !scrubbing && if asynchronous {
            view.displayed.as_ref().is_some_and(|image| {
                image.index == view.frame && image.window == view.window && image.thickness == view.thickness
            })
        } else {
            decoded.is_some_and(|(index, _)| index == view.frame)
        };
        let available = content(canvas).shrink2(vec2(5.0, 3.0));
        let aspect = frame.aspect().clamp(0.02, 50.0);
        let base = |angle| {
            Rect::from_center_size(
                available.center(),
                fit_size(available.size(), aspect, angle),
            )
        };
        if action.dragged(&response, Tool::RotateImage)
            && let Some(point) = response.interact_pointer_pos()
        {
            let center = view.transform.bounds(base(view.rotation)).center();
            if let Some(delta) = turn(point - response.drag_delta() - center, point - center) {
                view.rotation = centered_angle(view.rotation + delta);
            }
        }
        let gesture = navigation(
            &response,
            content(canvas),
            action,
            if zooming { wheel } else { 0 },
        );
        if touch_tool == Tool::RotateImage {
            for event in &touched {
                if let TouchGesture::Drag { from, to, .. } = *event {
                    let center = view.transform.bounds(base(view.rotation)).center();
                    if let Some(angle) = turn(from - center, to - center) {
                        view.rotation = centered_angle(view.rotation + angle);
                    }
                }
            }
        }
        let base = base(view.rotation);
        apply_navigation(&mut view.transform, base, gesture);
        for event in &touched {
            if !touch_enlarge || *event != TouchGesture::Reset {
                apply_touch_view(&mut view.transform, base, *event, touch_tool, precision);
            }
        }
        let display = ImageView::new(view.transform.bounds(base), view.rotation);
        let slice = Slice::Source(displayed_index);
        if !asynchronous && view.thickness > 0.0 && view.slab_volume.is_none() {
            if let Ok(volume) = series.volume() {
                view.slab_volume = Some(Arc::new(volume));
            } else {
                view.thickness = 0.0;
            }
        }
        let slab_volume = view.slab_volume.clone();
        let shown_thickness = if asynchronous {
            view.displayed.as_ref().map_or(0.0, |image| image.thickness)
        } else {
            view.thickness
        };
        let slab = slab_volume
            .as_deref()
            .filter(|_| shown_thickness > 0.0)
            .map(|volume| (volume, shown_thickness));
        let image = measure::Image::Source(frame, slab);
        let (render_window, projection) = if ready {
            self.measurements.slice_menu(
                &response,
                &series.key,
                slice,
                &image,
                content(canvas),
                display,
                frame.window.unwrap_or(series.window),
                frame.grayscale(),
                &mut view.inverted,
                action.opens_context_menu(),
                touch_menu(&touched),
            )
        } else {
            (None, None)
        };
        if let Some(window) = render_window.or_else(|| {
            window_drag(&response, action, &touched, touch_tool)
                .filter(|_| (ready || asynchronous) && frame.grayscale())
                .map(|delta| dragged_window(view.window, delta))
        }) {
            view.window = window;
        }
        #[cfg(not(target_os = "android"))]
        let preparation = if asynchronous {
            let target = crate::compare::SourceRequest {
                index: view.frame,
                window: view.window,
                thickness: view.thickness,
                overlay: overlay_revision,
                limit,
            };
            view.set_source_request(target);
            view.preparation_frame(target, requested, reading.as_ref())
        } else {
            None
        };
        #[cfg(not(target_os = "android"))]
        if let Some((request, frame)) = preparation {
            let overlay = (slot == 0).then(|| self.segment_overlay.clone()).flatten();
            let series = Arc::clone(&series);
            let cached_slab = slab_volume.clone();
            let cache = self.source_pixels.clone();
            view.prepare_source(ui.ctx(), request, frame, move |frame| {
                if request.thickness == 0.0 && overlay.is_none() {
                    let size = preview_size(frame.dimensions, request.limit);
                    let pixels = cache.get(&series, request, size,
                        || resize_preview(frame, request.window, request.limit, inverted));
                    return (pixels, None);
                }
                let slab = if request.thickness > 0.0 && frame.geometry.is_some() {
                    cached_slab.or_else(|| series.volume().ok().map(Arc::new))
                } else {
                    None
                };
                let dimensions = frame.dimensions;
                let mut pixels = if let (Some(volume), Some(geometry)) = (&slab, frame.geometry) {
                    volume.native_slab(geometry, dimensions,
                        preview_size(dimensions, request.limit.min(768)),
                        request.window, frame.inverse ^ inverted, request.thickness)
                } else {
                    resize_preview(frame, request.window, request.limit, inverted)
                };
                if let (Some(overlay), Some(geometry)) = (overlay, frame.geometry) {
                    let [width, height] = pixels.size;
                    overlay.paint(&mut pixels, |x, y| {
                        geometry.pixel_center(x * dimensions[0] / width, y * dimensions[1] / height)
                    });
                }
                (Arc::new(pixels), slab)
            });
        }
        let dimensions = frame.dimensions;
        let preview = REDUCE_RESOLUTION_WHILE_SCROLLING
            && scrubbing
            && dimensions[0].max(dimensions[1]) > SLIDER_PREVIEW_SIDE;
        if preview {
            limit = limit.min(SLIDER_PREVIEW_SIDE);
        }
        if !asynchronous && decoded.is_some() && view.needs_texture(displayed_index, overlay_revision, preview) {
            let mut rendering = if let Some((volume, thickness)) = slab
                && let Some(geometry) = frame.geometry
            {
                limit = limit.min(768);
                volume.native_slab(
                    geometry,
                    dimensions,
                    preview_size(dimensions, limit),
                    view.window,
                    frame.inverse ^ inverted,
                    thickness,
                )
            } else {
                resize_preview(frame, view.window, limit, inverted)
            };
            if slot == 0
                && let (Some(overlay), Some(geometry)) = (&self.segment_overlay, frame.geometry)
            {
                let [width, height] = rendering.size;
                overlay.paint(&mut rendering, |x, y| {
                    geometry.pixel_center(x * dimensions[0] / width, y * dimensions[1] / height)
                });
            }
            view.publish_texture(
                ui.ctx(),
                displayed_index,
                rendering,
                overlay_revision,
                preview,
            );
        }
        let title = if self.grid != Grid::Single {
            series.title_label()
        } else if count == 1 && matches!(series.modality.as_str(), "DX" | "CR" | "MG" | "RF") {
            tr("Рентгеновский снимок", "Radiograph")
        } else if frame
            .geometry
            .is_some_and(|g| g.column.cross(g.row).z.abs() > 0.99)
        {
            tr("Аксиальные срезы", "Axial slices")
        } else {
            tr("Исходные кадры", "Source images")
        };
        let painter = pane(
            ui,
            canvas,
            self.source_focus == slot,
            title,
            ACCENT,
            Some(&series.modality),
        );
        let picture = painter.with_clip_rect(content(canvas));
        if let Some(image) = &view.displayed {
            paint_frame(&picture, display, &image.texture);
        }
        if let Some((_, Err(message))) = &reading {
            picture.text(
                content(canvas).center(),
                Align2::CENTER_CENTER,
                message,
                FontId::proportional(12.0),
                ERROR,
            );
        } else if view.displayed.is_none() {
            Spinner::new().paint_at(
                ui,
                Rect::from_center_size(content(canvas).center(), vec2(21.0, 21.0)),
            );
        }
        let lens = lens_at(
            &response,
            action.tool,
            display,
            content(canvas),
            touch_loupe(&touched, touch_tool),
        );
        if ready && !clicks.enlarge {
            self.measurements.interact(
                &series.key,
                slice,
                &image,
                response,
                ui,
                action,
                clicks.points,
                &picture,
                display,
                touch_tool,
                &touched,
            );
        } else if view.displayed.is_some() {
            self.measurements.paint_saved(
                &series.key,
                slice,
                Some(ui),
                response.id,
                &picture,
                display,
            );
        }
        if let (Some(lens), Some(image)) = (lens, &view.displayed) {
            paint_loupe(&picture, lens, &image.texture);
        }
        paint_view_overlay(
            &painter,
            canvas,
            ViewOverlay {
                series: &series,
                frame,
                position: localized_format!(
                    "Кадр {}/{}",
                    "Frame {}/{}",
                    displayed_index + 1,
                    count
                ),
                window: frame.grayscale().then(|| {
                    view.displayed
                        .as_ref()
                        .map_or(view.window, |image| image.window)
                }),
                slab: view
                    .displayed
                    .as_ref()
                    .map_or(view.thickness, |image| image.thickness),
                show_acquired_thickness: true,
                zoom: view.transform.scale,
                measurement: self.measurements.last(&series.key, slice),
                extra: None,
            },
        );
        let controls = Rect::from_min_max(pos2(rect.left(), canvas.bottom() + 4.0), rect.max);
        let mut choose = false;
        if controls_height > 0.0 {
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt(("source_controls", slot))
                    .max_rect(controls)
                    .layout(egui::Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.set_min_height(23.0);
                    if show_choose {
                        choose = ui.button(tr("Серия…", "Series…")).clicked();
                    }
                    if show_play {
                        if ui
                            .add_enabled(
                                count > 1,
                                Button::new(if self.playing {
                                    tr("Пауза", "Pause")
                                } else {
                                    tr("Воспроизвести", "Play")
                                }),
                            )
                            .clicked()
                        {
                            self.playing = !self.playing;
                            self.tick = Instant::now();
                            ui.ctx().request_repaint_after(Duration::from_millis(20));
                        }
                    }
                },
            );
        }
        #[cfg(not(target_os = "android"))]
        if let Some(pass) = nav_pass {
            pass.source(slot, view, self.link.is_some(), requested.deferred());
        }
        let frame = view.frame;
        if start_frame != frame {
            self.propagate_link(slot, frame);
            ui.ctx().request_repaint();
        }
        if choose {
            self.choose_comparison(slot);
        }
        if let Some(plane) = projection {
            self.source_focus = slot;
            if series.frames[frame].acquisition_plane() != Some(plane) {
                self.request_layout(ui.ctx(), Layout::Plane(plane));
            }
        }
    }

    fn oblique_lines(
        planes: ObliquePlanes,
        field: ObliqueField,
        plane: Plane,
        bounds: Rect,
    ) -> [(Vec2, Color32); 2] {
        let mut lines = Plane::ALL
            .into_iter()
            .filter(|&other| other != plane)
            .map(|other| {
                let line = field.normal.cross(planes.normal(other));
                let direction = vec2(line.dot(field.right), line.dot(field.down)) * bounds.size()
                    / Vec2::from(field.extent);
                (direction.normalized(), [ACCENT, BLUE, AMBER][other.index()])
            });
        std::array::from_fn(|_| lines.next().unwrap())
    }

    fn crosshair_gesture(
        &mut self,
        ctx: &Context,
        drag: Option<ScreenDrag>,
        hover: Option<Pos2>,
        touch: bool,
        field: Option<ObliqueField>,
        volume: &Volume,
        plane: Plane,
        index: usize,
        bounds: Rect,
        clip: Rect,
    ) -> bool {
        if !self.show_cross || self.measurements.arrow.is_some() {
            return false;
        }
        let display = ImageView::new(bounds, self.mpr_rotation[index]);
        let (u, v, n, reverse) = plane.axes();
        let span = volume.high - volume.low;
        let uv = field.map_or_else(
            || {
                let x = (self.cross[u] - volume.low[u]) / span[u].max(0.01);
                let y = (self.cross[v] - volume.low[v]) / span[v].max(0.01);
                pos2(x, if reverse { 1.0 - y } else { y })
            },
            |field| field.uv(self.cross).into(),
        );
        let pivot = display.to_screen(uv);
        let lines = field.map(|field| Self::oblique_lines(self.oblique, field, plane, bounds));
        let hit = |point: Pos2| {
            if !clip.contains(point) || !display.contains(point) {
                return None;
            }
            let delta = display.rotation.inverse() * (point - pivot);
            let radius = if touch { 23.0_f32 } else { 12.0_f32 };
            if delta.length_sq() <= radius.powi(2) {
                Some(ObliqueDrag::Move)
            } else if lines.is_some_and(|lines| {
                lines.iter().any(|(line, _)| {
                    (line.x * delta.y - line.y * delta.x).abs() < if touch { 13.0 } else { 8.0 }
                })
            }) {
                Some(ObliqueDrag::Rotate)
            } else {
                None
            }
        };
        if let Some(drag) = drag
            && drag.started
            && let Some(gesture) = hit(drag.origin)
        {
            self.oblique_drag = Some((index, gesture));
            self.measurements.cancel();
        }
        if let Some((owner, gesture)) = self.oblique_drag
            && owner == index
            && let Some(drag) = drag
        {
            let point = drag.to;
            self.focused = index;
            if !touch {
                ctx.set_cursor_icon(CursorIcon::Grabbing);
            }
            match gesture {
                ObliqueDrag::Move => {
                    let uv = display.normalized(point);
                    let next = field.map_or_else(
                        || volume.mpr_point(plane, self.cross[n], uv.x, uv.y),
                        |field| field.point(self.cross, uv.x, uv.y),
                    );
                    self.set_cross(next);
                }
                ObliqueDrag::Rotate => {
                    if let Some(angle) = turn(drag.from - pivot, point - pivot)
                        && angle.abs() > 1e-5
                    {
                        self.oblique.rotate_in_view(plane, angle);
                    }
                }
            }
            ctx.request_repaint();
            return true;
        }
        if hover.and_then(hit).is_some() {
            ctx.set_cursor_icon(CursorIcon::Grab);
        }
        false
    }

    fn plane_view(&mut self, ui: &mut Ui, rect: Rect, index: usize, plane: Plane) {
        #[cfg(not(target_os = "android"))]
        let nav_pass = nav_trace::begin();
        let Some(volume) = self.volume.clone() else {
            return;
        };
        let (u, v, n, reverse) = plane.axes();
        let span = volume.high - volume.low;
        let step = volume.step(n);
        let mut field = self
            .in_oblique()
            .then(|| self.oblique.field(&volume, plane));
        let slider_width = slider_width(self.touch_ui);
        let stack = field.map(|field| field.stack(&volume, self.cross));
        let count = stack.map_or_else(
            || (span[n] / step).round() as usize + 1,
            |stack| stack.count,
        );
        let canvas = if count > 1 {
            Rect::from_min_max(rect.min, rect.max - vec2(slider_width, 0.0))
        } else {
            rect
        };
        let clip = content(canvas);
        let response = ui.interact(canvas, ui.id().with(index), Sense::click_and_drag());
        let touch_tool = self.mouse.get(PointerButton::Primary);
        let precision = precision_tool(touch_tool) || self.measurements.arrow.is_some();
        let touched = self.touch.take(touch::Zone {
            pane: touch::Pane::Mpr(index),
            bounds: clip,
            layer: ui.layer_id(),
            measure: precision,
        });
        let mut action = self.mouse.gesture(&response, |tool| self.tool_available(tool));
        let editing = self.measurements.claim(&response, &self.primary.as_ref().unwrap().key, self.mpr_slice_id(&volume,plane,field));
        if editing {action.tool=Tool::Idle;}
        let can_enlarge =
            matches!(self.layout, Layout::Mpr | Layout::Combined) && self.view_input_available();
        let defer_click = click_measurement(touch_tool) || self.measurements.arrow.is_some();
        let clicks = if editing { PaneClicks::default() } else {
            self.measurements.pane_clicks(&response,can_enlarge,defer_click)
        };
        let touch_enlarge =
            cfg!(target_os = "android") && can_enlarge && touched.contains(&TouchGesture::Reset);
        if clicks.enlarge || touch_enlarge {
            self.toggle_enlargement(index);
        }
        let (wheel, ctrl) = if editing {(0,false)} else {scroll(ui, &response)};
        let zooming = ctrl || action.tool == Tool::Zoom;
        let [width, height] = field.map_or([span[u], span[v]], |field| field.extent);
        let base_for = |angle| {
            let rect = content(canvas).shrink2(vec2(19., 12.));
            Rect::from_center_size(rect.center(), fit_size(rect.size(), (width / height.max(0.01)).clamp(0.02, 50.), angle))
        };
        let base = base_for(self.mpr_rotation[index]);
        let center = self.mpr_transform[index].bounds(base).center();
        let mut rotate = |from: Pos2, to: Pos2| {
            if let Some(delta) = turn(from - center, to - center) {
                self.mpr_rotation[index] = centered_angle(self.mpr_rotation[index] + delta);
            }
        };
        if action.dragged(&response, Tool::RotateImage) && let Some(point) = response.interact_pointer_pos() {
            rotate(point - response.drag_delta(), point);
        }
        if touch_tool == Tool::RotateImage {
            for event in &touched {
                if let TouchGesture::Drag { from, to, .. } = *event { rotate(from, to); }
            }
        }
        let base = base_for(self.mpr_rotation[index]);
        let gesture = navigation(&response, clip, action, if zooming { wheel } else { 0 });
        apply_navigation(&mut self.mpr_transform[index], base, gesture);
        let requested_slice = self.mpr_slice_id(&volume, plane, field);
        let crosshair_ready = self.oblique_drag.is_some()
            || self.mpr[index]
                .frame
                .as_ref()
                .is_none_or(|frame| frame.request.key.slice == requested_slice);
        if crosshair_ready && action.tool == Tool::Scroll && touched.is_empty() {
            self.crosshair_gesture(
                ui.ctx(),
                ScreenDrag::mouse(&response, action),
                response.hover_pos(),
                false,
                field,
                &volume,
                plane,
                index,
                self.mpr_transform[index].bounds(base),
                clip,
            );
        }
        for event in &touched {
            if matches!(event, TouchGesture::End { .. } | TouchGesture::Pinch { .. })
                && self.oblique_drag.is_some_and(|(owner, _)| owner == index)
            {
                self.oblique_drag = None;
            }
            let consumes = crosshair_ready
                && !precision
                && matches!(touch_tool, Tool::Scroll | Tool::Idle)
                && ScreenDrag::touch(*event).is_some_and(|drag| {
                    self.crosshair_gesture(
                        ui.ctx(),
                        Some(drag),
                        None,
                        true,
                        field,
                        &volume,
                        plane,
                        index,
                        self.mpr_transform[index].bounds(base),
                        clip,
                    )
                });
            if !consumes && (!touch_enlarge || *event != TouchGesture::Reset) {
                apply_touch_view(
                    &mut self.mpr_transform[index],
                    base,
                    *event,
                    touch_tool,
                    precision,
                );
            }
        }
        let bounds = self.mpr_transform[index].bounds(base);
        let display = ImageView::new(bounds, self.mpr_rotation[index]);
        if field.is_some() {
            field = Some(self.oblique.field(&volume, plane));
        }
        let stack = field.map(|field| field.stack(&volume, self.cross));
        let current = stack.map_or_else(
            || ((self.cross[n] - volume.low[n]) / step).round() as usize,
            |stack| stack.index(),
        );
        let shift = if self.oblique_drag.is_some() || self.measurements.drawing.is_some() {
            0
        } else {
            drag_slice_steps(action, &mut self.plane_drag_steps, &response)
                + if zooming { 0 } else { wheel }
                + touch_scroll(&touched)
        };
        let target = (current as isize + shift as isize).clamp(0, count as isize - 1) as usize;
        let (target, slider_response) = if count > 1 {
            let (target, response) = right_frame_slider(
                ui,
                canvas,
                slider_width,
                ("plane_slider", index),
                target,
                count,
            );
            (target, Some(response))
        } else {
            (target, None)
        };
        let slider = slider_response.as_ref().and_then(touch_slider_id);
        if let Some(slider) = slider {
            self.mpr_slider = Some(slider);
        }
        // The shared crosshair can invalidate the other panes during this drag.
        let scrubbing = ui.input(|input| input.any_touches())
            && self
                .mpr_slider
                .is_some_and(|id| ui.ctx().is_being_dragged(id));
        if target != current {
            self.focused = index;
            self.measurements.cancel();
            let mut next = self.cross;
            if let (Some(geometry), Some(stack)) = (field, stack) {
                next += geometry.normal * stack.offset(target);
            } else {
                next[n] = volume.low[n] + target as f32 * step;
            }
            self.set_cross(next);
            ui.ctx().request_repaint();
        }
        if mouse::BUTTONS
            .iter()
            .any(|&button| response.clicked_by(button))
            || response.drag_started()
            || wheel != 0
            || !touched.is_empty()
        {
            if self.focused != index && !touched.is_empty() {
                self.measurements.cancel();
            }
            self.focused = index;
        }
        if let Some(delta) = window_drag(&response, action, &touched, touch_tool) {
            self.set_window(dragged_window(self.source.window, delta));
        }
        let request = self.mpr_request(&volume, plane, field, scrubbing, index);
        let thickness = request.key.thickness;
        let measure_image = field.map_or_else(
            || measure::Image::Mpr(&volume, plane, self.cross[n], thickness),
            |geometry| measure::Image::Oblique(&volume, geometry, self.cross, thickness),
        );
        let series = self.primary.as_ref().unwrap();
        let measure_key = series.key.clone();
        let native_inverse = series.frames[0].inverse;
        let (window, projection) = if self.mpr[index].ready(request.key) {
            self.measurements.slice_menu(
                &response,
                &measure_key,
                request.key.slice,
                &measure_image,
                clip,
                display,
                series.frames[self.source.frame]
                    .window
                    .unwrap_or(series.window),
                true,
                &mut self.mpr_inverted[index],
                action.opens_context_menu(),
                touch_menu(&touched),
            )
        } else {
            (None, None)
        };
        if let Some(window) = window {
            self.set_window(window);
        }
        let request = self.mpr_request(&volume, plane, field, scrubbing, index);
        let inverse = native_inverse ^ request.key.inverted;
        if self.mpr[index].start(request.key) {
            let volume = Arc::clone(&volume);
            let overlay = self.segment_overlay.clone();
            let generation = self.generation;
            let first = self.mpr[index].frame.is_none();
            if first {
                app_log::event(
                    "mpr.slice.start",
                    format_args!("job={generation} pane={index} plane={plane:?}"),
                );
            }
            self.task(ui.ctx(), move || {
                let key = request.key;
                let max_side = if key.moving { SLIDER_PREVIEW_SIDE } else { 768 };
                let mut image = if let Some(field) = request.field {
                    volume.oblique_slice(
                        field,
                        request.cross,
                        key.window,
                        inverse,
                        max_side,
                        key.thickness,
                        key.slab,
                    )
                } else {
                    volume.slice(
                        plane,
                        request.cross,
                        key.window,
                        inverse,
                        max_side,
                        (key.thickness, key.slab),
                    )
                };
                if let Some(overlay) = overlay {
                    let [width, height] = image.size;
                    overlay.paint(&mut image, |x, y| {
                        request.patient_point(
                            &volume,
                            plane,
                            x as f32 / (width - 1) as f32,
                            y as f32 / (height - 1) as f32,
                        )
                    });
                }
                if first {
                    let [width, height] = image.size;
                    app_log::event(
                        "mpr.slice.ready",
                        format_args!("job={generation} pane={index} width={width} height={height}"),
                    );
                }
                Message::MprImage(generation, index, plane, request, image)
            });
        }
        let displayed = self.mpr[index].frame.as_ref().filter(|frame| {
            matches!(frame.request.key.slice, Slice::Mpr(p, _) | Slice::Oblique(p, _, _) if p == plane)
        });
        #[cfg(not(target_os = "android"))]
        if let Some(pass) = nav_pass {
            pass.mpr(index, plane, request.key.slice,
                displayed.map(|f| f.request.key.slice), self.mpr[index].pending);
        }
        let has_frame = displayed.is_some();
        let displayed_request = displayed.map_or(request, |frame| frame.request);
        let current_plane = displayed_request.key.slice == request.key.slice;
        let cross = if current_plane {
            self.cross
        } else {
            displayed_request.cross
        };
        let planes = if current_plane {
            self.oblique
        } else {
            displayed_request.planes
        };
        let field = displayed_request.field;
        let [width, height] = field.map_or([span[u], span[v]], |field| field.extent);
        let base_for = |angle| {
            let rect = content(canvas).shrink2(vec2(19., 12.));
            Rect::from_center_size(rect.center(), fit_size(rect.size(), (width / height.max(0.01)).clamp(0.02, 50.), angle))
        };
        let base = base_for(self.mpr_rotation[index]);
        let bounds = self.mpr_transform[index].bounds(base);
        let display = ImageView::new(bounds, self.mpr_rotation[index]);
        let color = [ACCENT, BLUE, AMBER][index];
        let p = pane(
            ui,
            canvas,
            self.focused == index,
            plane.name(),
            color,
            Some(if field.is_some() { "OBLIQUE" } else { "MPR" }),
        );
        let picture = p.with_clip_rect(clip);
        if let Some(frame) = displayed {
            paint_frame(&picture, display, &frame.texture);
        }
        if let Some(geometry) = field {
            let overlay = picture.clone();
            if self.show_cross {
                let pivot = ImageView::from(bounds).to_screen(geometry.uv(cross).into());
                draw_oblique_lines(
                    &overlay, display,
                    pivot,
                    Self::oblique_lines(planes, geometry, plane, bounds),
                );
            }
            if self.crop_open || self.crop != Crop::default() {
                let [low, high] = self.crop.bounds(&volume);
                let outline: Vec<_> = geometry
                    .crop_polygon(cross, low, high)
                    .into_iter()
                    .map(|uv| display.to_screen(uv.into()))
                    .collect();
                if outline.len() >= 3 {
                    overlay.add(Shape::closed_line(outline, Stroke::new(1.0_f32, AMBER)));
                }
            }
        } else {
            if self.show_cross {
                let x =
                    bounds.left() + bounds.width() * (cross[u] - volume.low[u]) / span[u].max(0.01);
                let f = (cross[v] - volume.low[v]) / span[v].max(0.01);
                let y = bounds.top() + bounds.height() * if reverse { 1.0 - f } else { f };
                crosshair(&picture, display, pos2(x, y), plane);
            }
            if self.crop_open || self.crop != Crop::default() {
                measure::crop_outline(
                    &picture,
                    display,
                    plane,
                    self.crop.low,
                    self.crop.high,
                    AMBER,
                );
            }
        }
        let lens = lens_at(
            &response,
            action.tool,
            display,
            clip,
            touch_loupe(&touched, touch_tool),
        );
        if !clicks.enlarge && has_frame && displayed_request.key == request.key {
            self.measurements.interact(
                &measure_key,
                request.key.slice,
                &measure_image,
                response,
                ui,
                action,
                clicks.points,
                &picture,
                display,
                touch_tool,
                &touched,
            );
        } else if has_frame {
            self.measurements.paint_saved(
                &measure_key,
                displayed_request.key.slice,
                Some(ui),
                response.id,
                &picture,
                display,
            );
        }
        if let (Some(lens), Some(frame)) = (lens, displayed) {
            paint_loupe(&picture, lens, &frame.texture);
        }
        let (right_axis, down_axis) = field.map_or_else(|| {
            let axes = [Vec3::X, Vec3::Y, Vec3::Z];
            (axes[u], if reverse { -axes[v] } else { axes[v] })
        }, |geometry| (geometry.right, geometry.down));
        let [left, right, top, bottom] = plane_labels(right_axis, down_axis, self.mpr_rotation[index]);
        let label = FontId::monospace(11.0);
        let body = content(canvas);
        for (position, align, text) in [
            (
                pos2(body.left() + 8.0, body.center().y),
                Align2::LEFT_CENTER,
                left,
            ),
            (
                pos2(body.right() - 8.0, body.center().y),
                Align2::RIGHT_CENTER,
                right,
            ),
            (
                pos2(body.center().x, body.top() + 2.0),
                Align2::CENTER_TOP,
                top,
            ),
            (
                pos2(body.center().x, body.bottom() - 2.0),
                Align2::CENTER_BOTTOM,
                bottom,
            ),
        ] {
            p.text(position, align, text, label.clone(), MUTED);
        }
        let (number, count, position) = if let Some(geometry) = field {
            let stack = geometry.stack(&volume, cross);
            (stack.index() + 1, stack.count, geometry.distance(cross))
        } else {
            (
                ((cross[n] - volume.low[n]) / step).round() as usize + 1,
                (span[n] / step).round() as usize + 1,
                cross[n],
            )
        };
        paint_view_overlay(
            &p,
            canvas,
            ViewOverlay {
                series: self.series().unwrap(),
                frame: &self.series().unwrap().frames[self.source.frame],
                position: if has_frame {
                    localized_format!(
                        "Срез {number}/{count} · {position:+.1} мм",
                        "Slice {number}/{count} · {position:+.1} mm"
                    )
                } else {
                    tr("Подготовка среза…", "Preparing slice…").into()
                },
                window: has_frame.then_some(displayed_request.key.window),
                slab: displayed_request.key.thickness,
                show_acquired_thickness: false,
                zoom: self.mpr_transform[index].scale,
                measurement: has_frame
                    .then(|| {
                        self.measurements
                            .last(&measure_key, displayed_request.key.slice)
                    })
                    .flatten(),
                extra: None,
            },
        );
        if let Some(plane) = projection {
            self.set_mpr_projection(ui.ctx(), index, plane);
        }
    }

    fn ruler_3d_available(&self) -> bool {
        self.style == RenderStyle::Vr
            || (self.style == RenderStyle::Surface && self.mesh_supported())
    }

    fn volume_view(&mut self, ui: &mut Ui, rect: Rect) {
        self.prepare_support_mask(ui.ctx());
        let response = ui.interact(rect, ui.id().with("volume"), Sense::click_and_drag());
        let bounds = image_area(rect, 1.0, 1.0);
        let touch_tool = self.mouse.get(PointerButton::Primary);
        let touched = self.touch.take(touch::Zone {
            pane: touch::Pane::Volume,
            bounds: content(rect),
            layer: ui.layer_id(),
            measure: touch_tool == Tool::Length && self.ruler_3d_available(),
        });
        let (wheel, _) = scroll(ui, &response);
        let action = self.mouse.gesture(&response, |tool| {
            self.tool_available(tool) && (tool != Tool::Length || self.ruler_3d_available())
        });
        let tool = action.tool;
        let gesture = navigation(&response, content(rect), action, wheel);
        apply_camera_navigation(&mut self.camera, bounds, gesture);
        for event in &touched {
            match *event {
                TouchGesture::Drag { from, to, .. }
                    if !matches!(touch_tool, Tool::Loupe | Tool::Length) =>
                {
                    if touch_tool == Tool::WindowLevel && self.volume_window_available() {
                        self.drag_volume_window(to - from);
                    } else {
                        orbit_camera(&mut self.camera, to - from);
                    }
                }
                TouchGesture::Pinch {
                    center,
                    offset,
                    factor,
                } => {
                    apply_camera_navigation(
                        &mut self.camera,
                        bounds,
                        Navigation {
                            offset,
                            zoom: Some((center, factor)),
                        },
                    );
                }
                TouchGesture::Reset => self.camera = Camera::default(),
                _ => {}
            }
        }
        if !touched.is_empty() {
            self.focused = 3;
            if touched.iter().any(|event| {
                matches!(
                    event,
                    TouchGesture::Drag { .. } | TouchGesture::Pinch { .. }
                )
            }) {
                self.volume_motion = Some(Instant::now());
                ui.ctx().request_repaint_after(Duration::from_millis(160));
            }
        }
        if response.dragged_by(action.button)
            && !matches!(tool, Tool::Loupe | Tool::Idle | Tool::Length)
        {
            if tool == Tool::Scroll {
                orbit_camera(&mut self.camera, response.drag_delta());
            }
            if tool == Tool::WindowLevel && self.volume_window_available() {
                self.drag_volume_window(response.drag_delta());
            }
            self.dragging_volume = true;
            self.focused = 3;
            ui.ctx().request_repaint();
        }
        if wheel != 0 {
            self.focused = 3;
            self.volume_motion = Some(Instant::now());
            ui.ctx().request_repaint_after(Duration::from_millis(160));
        }
        if self.dragging_volume && (response.drag_stopped() || !ui.input(|i| i.pointer.any_down()))
        {
            self.dragging_volume = false;
            ui.ctx().request_repaint();
        }
        let can_enlarge = self.layout == Layout::Combined && self.view_input_available();
        let clicks =
            self.measurements
                .pane_clicks(&response, can_enlarge, touch_tool == Tool::Length);
        if clicks.enlarge {
            self.toggle_enlargement(3);
        }
        let lens = lens_at(
            &response,
            tool,
            bounds.into(),
            content(rect),
            touch_loupe(&touched, touch_tool),
        );
        if tool != Tool::Length || action.button != PointerButton::Secondary || !action.pressed {
            view_menu(&response, touch_menu(&touched)).show(|ui| {
                ui.strong(tr("Пресет 3D", "3D preset"));
                self.lut_menu_items(ui);
            });
        }
        let mode = self.style.label();
        let p = pane(
            ui,
            rect,
            self.focused == 3,
            tr("3D-реконструкция", "3D reconstruction"),
            AMBER,
            Some(mode),
        );
        let projection = self.projection();
        let gpu = self.gpu.clone().filter(|_| self.gpu_available());
        let mut busy = gpu.as_ref().map_or_else(
            || tr("CPU · рендеринг", "CPU rendering").to_owned(),
            |renderer| renderer.label().to_string(),
        );
        #[cfg(not(target_os = "android"))]
        if self.engine_version == EngineVersion::Re2
            && self.startup == Startup::Normal
            && let Some(VolumeRenderer::Wgpu { state, .. }) = &gpu
        {
            match volume_wgpu::Renderer::experimental_status(state) {
                _ if projection.style == RenderStyle::Surface => busy.push_str(" · Basic"),
                EngineStatus::Re2 => busy.push_str(" · Advanced"),
                EngineStatus::Fallback(failure) => {
                    busy = format!(
                        "{} · {}",
                        tr("Возврат к Basic", "Using Basic"),
                        engine_failure(failure)
                    );
                }
                _ => {}
            }
        }
        let picture = p.with_clip_rect(content(rect));
        if let Some(volume) = self.volume.clone() {
            if self.style == RenderStyle::Surface
                && self.surface.is_none()
                && self.mesh_supported()
            {
                let message = if self.surface_pending.is_some() {
                    tr("Строим поверхность…", "Building surface…")
                } else if self.segment_selection.is_empty() {
                    tr(
                        "Выберите сегменты в «Параметрах 3D»",
                        "Select segments in 3D settings",
                    )
                } else {
                    &self.engine_status
                };
                picture.text(
                    bounds.center(),
                    Align2::CENTER_CENTER,
                    message,
                    FontId::proportional(13.0),
                    MUTED,
                );
            } else if let Some(gpu) = gpu {
                let render_id = (self.generation, self.style, true);
                if self.logged_volume != Some(render_id) {
                    self.logged_volume = Some(render_id);
                    app_log::event(
                        "graphics.volume.render.start",
                        format_args!("job={} mode={:?} gpu=true", self.generation, self.style),
                    );
                }
                let render = |area, sample| {
                    let failed = self.gpu_failed.clone();
                    let ctx = ui.ctx().clone();
                    let fallback = move || {
                        if !failed.swap(true, Ordering::Relaxed) {
                            app_log::mark("graphics.volume.gpu_failed");
                        }
                        ctx.request_repaint();
                    };
                    let callback = match &gpu {
                        VolumeRenderer::Wgpu { .. } => volume_wgpu::paint(
                            area,
                            #[cfg(not(target_os = "android"))]
                            bounds,
                            self.generation,
                            volume.clone(),
                            projection,
                            sample,
                            self.surface.clone(),
                            ui.ctx().clone(),
                            fallback,
                        ),
                        VolumeRenderer::OpenGl { renderer, .. } => volume_gl::Renderer::paint(
                            renderer.clone(),
                            area,
                            self.generation,
                            volume.clone(),
                            projection,
                            sample,
                            fallback,
                        ),
                    };
                    picture.add(callback);
                };
                render(bounds, None);
                if let Some(lens) = lens {
                    loupe_background(&picture, lens);
                    render(lens.rect, Some(lens.uv));
                    loupe_outline(&picture, lens);
                }
            } else if self.style == RenderStyle::Surface {
                picture.text(
                    bounds.center(),
                    Align2::CENTER_CENTER,
                    tr("Поверхность требует wgpu", "Surface requires wgpu"),
                    FontId::proportional(13.0),
                    MUTED,
                );
            } else {
                let render_id = (self.generation, self.style, false);
                if self.logged_volume != Some(render_id) {
                    self.logged_volume = Some(render_id);
                    app_log::event(
                        "graphics.volume.render.start",
                        format_args!("job={} mode={:?} gpu=false", self.generation, self.style),
                    );
                }
                self.queue_render(ui.ctx(), volume.clone(), projection);
                if let Some(texture) = &self.vr_texture {
                    paint_image(&picture, bounds, texture);
                    if let Some(lens) = lens {
                        paint_loupe(&picture, lens, texture);
                    }
                } else {
                    picture.text(
                        bounds.center(),
                        Align2::CENTER_CENTER,
                        tr("Вычисляем проекцию…", "Computing projection…"),
                        FontId::proportional(13.0),
                        MUTED,
                    );
                }
            }
            let view = RulerView::new(bounds, &volume, projection.camera);
            let key = &self.primary.as_ref().unwrap().key;
            if !clicks.enlarge
                && self.ruler_3d_available()
                && self.view_input_available()
                && !Popup::is_any_open(ui.ctx())
            {
                let tap = if touch_tool == Tool::Length {
                    touched.iter().find_map(|event| match event {
                        TouchGesture::Tap(position) => Some(*position),
                        _ => None,
                    })
                } else {
                    None
                };
                let points = if tool != Tool::Length {
                    [None; 2]
                } else if action.button == PointerButton::Primary {
                    clicks.points
                } else {
                    [
                        response
                            .interact_pointer_pos()
                            .filter(|_| response.clicked_by(action.button)),
                        None,
                    ]
                };
                if tool == Tool::Length
                    && response
                        .hover_pos()
                        .is_some_and(|point| bounds.contains(point))
                {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
                let can_pick = self.gpu_available()
                    || self.vr_rendered.is_some_and(|frame| frame.projection == projection);
                #[cfg(not(target_os = "android"))]
                let can_pick = can_pick
                    && match &self.gpu {
                        Some(VolumeRenderer::Wgpu { state, .. }) => {
                            volume_wgpu::Renderer::picking_ready(state, projection)
                        }
                        _ => true,
                    };
                if can_pick {
                    for target in tap.into_iter().chain(points.into_iter().flatten()) {
                        self.focused = 3;
                        if let Some(point) =
                            view.pick(target, &volume, projection, self.surface.as_deref())
                        {
                            self.measurements.add_volume_point(
                                key,
                                point,
                                projection.style == RenderStyle::Vr,
                            );
                        }
                    }
                }
            }
            self.measurements
                .paint_volume_ruler(key, ui, response.id, &picture, &view);
        }
        if let Some(series) = self.series() {
            paint_view_overlay(
                &p,
                rect,
                ViewOverlay {
                    series,
                    frame: &series.frames[self.source.frame],
                    position: if self.device_lost.load(Ordering::Relaxed) {
                        tr("GPU недоступен · CPU", "GPU unavailable · CPU").into()
                    } else if self.support_pending {
                        tr("Обработка внешних объектов…", "Detecting external objects…").into()
                    } else {
                        busy
                    },
                    window: self.volume_window_available().then(|| self.active_volume_window()),
                    slab: 0.0,
                    show_acquired_thickness: false,
                    zoom: self.camera.zoom / Camera::default().zoom,
                    measurement: None,
                    extra: (self.style == RenderStyle::Vr).then(|| {
                        let label = if self.legacy_lut {
                            "Legacy LUT".to_owned()
                        } else {
                            self.lut_preset.label().to_owned()
                        };
                        #[cfg(not(target_os = "android"))]
                        if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu
                            && let Some(lod) = volume_wgpu::Renderer::active_lod(state)
                        {
                            return format!("{label} · LOD {} · {:.3} mm", lod.pool.label(), lod.actual_mm);
                        }
                        label
                    }),
                },
            );
        }
    }

    fn search_pacs(&mut self, ctx: &Context, refresh: bool) {
        let Some(connection) = self.pacs.current().cloned() else {
            return;
        };
        if self.pacs.busy {
            return;
        }
        self.pacs.error.clear();
        self.pacs.notice.clear();
        self.pacs.apply_search_dates();
        if !refresh {
            self.pacs.studies.clear();
            self.pacs.searched = false;
            self.pacs.selected.clear();
            self.pacs.remote_series = None;
        }
        self.pacs.busy = true;
        let search = self.pacs.search.clone();
        let log = self.pacs.log.clone();
        self.task(ctx, move || {
            Message::Studies(connection.studies(&search, &log))
        });
    }

    fn pacs_browser(&mut self, ctx: &Context, ui: &mut Ui) {
        let colors = theme::chrome(ctx);
        ui.add_enabled_ui(!self.pacs.busy, |ui| {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(185.0, 370.0),
                    egui::Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(185.0);
                        ui.label(RichText::new(tr("Серверы", "Servers")).size(15.0).strong());
                        ui.add_space(6.0);
                        let mut selected = None;
                        ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            for (i, server) in self.pacs.servers.iter().enumerate() {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), 30.0],
                                        Button::new(server.label())
                                            .selected(self.pacs.active == Some(i))
                                            .truncate(),
                                    )
                                    .on_hover_text(server.endpoint())
                                    .clicked()
                                {
                                    selected = Some(i);
                                }
                            }
                        });
                        if let Some(i) = selected {
                            self.pacs.profile_selection = Some(i);
                            self.connect_pacs(ctx, Some(i), self.pacs.servers[i].clone(), false);
                        }
                        ui.add_space(6.0);
                        if action(ui, tr("Добавить сервер", "Add server"), None, true).clicked()
                        {
                            self.pacs.edit(None);
                        }
                        if ui
                            .add_enabled(
                                self.pacs.profile_selection.is_some(),
                                Button::new(tr("Настроить", "Edit")),
                            )
                            .clicked()
                        {
                            self.pacs.edit(self.pacs.profile_selection);
                        }
                        if let Some(server) = self.pacs.current() {
                            ui.add_space(6.0);
                            ui.add(
                                Label::new(
                                    RichText::new(server.endpoint())
                                        .size(11.0)
                                        .color(colors.text_secondary),
                                )
                                .truncate(),
                            )
                            .on_hover_text(server.endpoint());
                        }
                    },
                );
                side_divider(ui, 340.0);
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 4.0).max(480.0));
                    if self.pacs.editor.is_some() {
                        self.pacs_editor(ctx, ui);
                    } else if self.pacs.current().is_some() {
                        self.pacs_search_ui(ctx, ui);
                    } else {
                        ui.label(
                            RichText::new(tr("Подключение к PACS", "PACS connection"))
                                .size(17.0)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(tr(
                                "Выберите сохранённый сервер или добавьте новый.",
                                "Select a saved server or add a new one.",
                            ))
                            .color(colors.text_secondary),
                        );
                    }
                });
            });
        });
        ui.separator();
        if let Some(batch) = &mut self.pacs.batch {
            batch.ui(ui);
        } else if let Some(transfer) = &mut self.pacs.transfer {
            transfer.ui(ui);
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(tr("Сохранить журнал PACS…", "Save PACS log…"))
                .clicked()
            {
                self.pacs.log_export = Some(LogExport::new());
                ui.ctx().request_repaint();
            }
            if self.pacs.busy {
                if self.pacs.transfer.is_none() && self.pacs.batch.is_none() {
                    ui.spinner();
                    ui.label(tr("Ожидаем ответ PACS…", "Waiting for PACS…"));
                }
            } else if !self.pacs.error.is_empty() {
                ui.colored_label(colors.error, &self.pacs.error);
            } else if !self.pacs.notice.is_empty() {
                ui.colored_label(colors.accent, &self.pacs.notice);
            }
        });
    }

    fn pacs_log_modal(&mut self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        let Some(export) = self.pacs.log_export.as_mut() else {
            return;
        };
        let log = &self.pacs.log;
        let dialog = viewer_modal("pacs-log-export")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(595.0);
                dialog_title(ui, tr("Сохранить журнал PACS", "Save PACS log"), "");
                ui.add_space(8.0);
                if export.saved {
                    ui.colored_label(colors.accent, tr("Журнал сохранён", "Log saved"));
                    ui.label(&export.path);
                    if ui.button(tr("Готово", "Done")).clicked() {
                        ui.close();
                    }
                    return;
                }
                ui.label(tr(
                    "Журнал текущего сеанса содержит сетевые адреса и AE Title.",
                    "The current session log includes network addresses and AE Titles.",
                ));
                ui.small(tr("Полный путь к файлу", "Full file path"));
                if ui
                    .add(TextEdit::singleline(&mut export.path).desired_width(f32::INFINITY))
                    .changed()
                {
                    export.error.clear();
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if action(ui, tr("Сохранить", "Save"), None, true).clicked() {
                        let path = PathBuf::from(export.path.trim().trim_matches('"'));
                        if path.is_absolute() && path.file_name().is_some() {
                            match log.save(&path) {
                                Ok(()) => {
                                    export.path = path.to_string_lossy().into_owned();
                                    export.saved = true;
                                }
                                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                                    export.error = tr(
                                        "Файл уже существует. Укажите другое имя.",
                                        "The file already exists. Choose a different name.",
                                    )
                                    .into();
                                }
                                Err(error) => {
                                    export.error = localized_format!(
                                        "Не удалось сохранить журнал · {error}",
                                        "Could not save the log · {error}"
                                    );
                                }
                            }
                        } else {
                            export.error =
                                tr("Укажите полный путь к файлу.", "Enter a full file path.")
                                    .into();
                        }
                    }
                    if ui.button(tr("Отмена", "Cancel")).clicked() {
                        ui.close();
                    }
                });
                if !export.error.is_empty() {
                    ui.colored_label(colors.error, &export.error);
                }
            });
        if dialog.should_close() {
            self.pacs.log_export = None;
            ctx.request_repaint();
        }
    }

    fn connect_pacs(
        &mut self,
        ctx: &Context,
        index: Option<usize>,
        profile: Connection,
        save: bool,
    ) {
        if self.pacs.busy {
            return;
        }
        self.pacs.busy = true;
        self.pacs.error.clear();
        self.pacs.notice.clear();
        let log = self.pacs.log.clone();
        self.task(ctx, move || {
            let result = profile.verify(&log);
            Message::PacsConnected {
                index,
                profile,
                save,
                result,
            }
        });
    }

    fn pacs_editor(&mut self, ctx: &Context, ui: &mut Ui) {
        let colors = theme::chrome(ctx);
        let (index, draft) = self.pacs.editor.as_mut().unwrap();
        ui.label(
            RichText::new(if index.is_some() {
                tr("Настройки сервера", "Server settings")
            } else {
                tr("Новый сервер", "New server")
            })
            .size(17.0)
            .strong(),
        );
        ui.add_space(6.0);
        let mut changed = false;
        ui.horizontal(|ui| {
            for transport in [Transport::Dimse, Transport::Web] {
                changed |= ui
                    .selectable_value(&mut draft.transport, transport, transport.label())
                    .changed();
            }
        });
        ui.add_space(6.0);
        let input = |ui: &mut Ui, label, hint, value: &mut String, secret| {
            ui.small(label);
            ui.add(
                TextEdit::singleline(value)
                    .hint_text(hint)
                    .password(secret)
                    .desired_width(f32::INFINITY),
            )
            .changed()
        };
        if draft.transport == Transport::Dimse {
            let settings = &mut draft.dimse;
            ui.columns(2, |columns| {
                let [server, client] = columns else { unreachable!() };
                server.strong(tr("Сервер PACS", "PACS server"));
                server.add_space(4.0);
                changed |= input(server, tr("IP-адрес", "IP address"), "192.168.1.20", &mut settings.ip, false);
                changed |= input(server, tr("Порт сервера", "Server port"), "104", &mut settings.server_port, false);
                changed |= input(server, tr("AE Title сервера", "Server AE Title"), "PACS", &mut settings.server_ae, false);
                changed |= input(server, tr("Описание", "Description"), tr("Например, Архив КТ", "For example, CT Archive"), &mut draft.name, false);

                client.strong(tr("Этот компьютер", "This workstation"));
                client.add_space(4.0);
                changed |= input(client, tr("Локальный AE Title", "Local AE Title"), "VOXEL", &mut settings.local_ae, false);
                changed |= input(client, tr("Порт слушателя", "Listener port"), "11112", &mut settings.listener_port, false);
                client.small(tr("Протокол загрузки", "Retrieval protocol"));
                client.horizontal(|ui| {
                    for retrieval in [Retrieval::Get, Retrieval::Move] {
                        changed |= ui.selectable_value(&mut settings.retrieval, retrieval, retrieval.label()).changed();
                    }
                });
                let hint = match settings.retrieval {
                    Retrieval::Get => tr(
                        "Снимки поступают по тому же соединению.",
                        "Images arrive over the same association.",
                    ),
                    Retrieval::Move => tr(
                        "Зарегистрируйте локальный AE Title, IP компьютера и порт слушателя на сервере PACS.",
                        "Register the local AE Title, workstation IP and listener port on the PACS server.",
                    ),
                };
                client.add(Label::new(RichText::new(hint).small().color(colors.text_secondary)).wrap());
            });
        } else {
            changed |= input(
                ui,
                tr("Описание", "Description"),
                tr("Например, Архив КТ", "For example, CT Archive"),
                &mut draft.name,
                false,
            );
            changed |= input(
                ui,
                "URL DICOMweb",
                "https://pacs.example.org/dicom-web",
                &mut draft.url,
                false,
            );
            changed |= input(
                ui,
                tr("Bearer-токен", "Bearer token"),
                tr(
                    "Если требуется сервером · только на этот сеанс",
                    "If required by server · current session only",
                ),
                &mut draft.token,
                true,
            );
        }
        if changed {
            self.pacs.error.clear();
            self.pacs.notice.clear();
        }
        ui.add_space(12.0);
        let mut connect = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            connect = action(
                ui,
                tr("Подключить и сохранить", "Connect and save"),
                Some(Icon::Network),
                true,
            )
            .clicked();
            cancel = ui.button(tr("Отмена", "Cancel")).clicked();
        });
        if cancel {
            self.pacs.editor = None;
            self.pacs.error.clear();
            self.pacs.notice.clear();
        } else if connect {
            let index = *index;
            let profile = draft.clone();
            self.connect_pacs(ctx, index, profile, true);
        }
    }

    fn pacs_search_ui(&mut self, ctx: &Context, ui: &mut Ui) {
        let mut search = false;
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("pacs_field")
                .selected_text(self.pacs.search.field.label())
                .show_ui(ui, |ui| {
                    for field in Field::ALL {
                        ui.selectable_value(&mut self.pacs.search.field, field, field.label());
                    }
                });
            let width = (ui.available_width() - 162.0).max(110.0);
            let term = ui.add_sized(
                [width, 29.0],
                TextEdit::singleline(&mut self.pacs.search.term)
                    .hint_text(tr("Значение для поиска", "Search value")),
            );
            if term.changed() && self.pacs.date_preset.is_none() {
                self.pacs.apply_search_dates();
            }
            search |= term.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            let modality = &mut self.pacs.search.modality;
            ComboBox::from_id_salt("pacs_modality")
                .width(144.0)
                .selected_text(if modality.is_empty() {
                    tr("Все модальности", "All modalities")
                } else {
                    modality.as_str()
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        modality,
                        String::new(),
                        tr("Все модальности", "All modalities"),
                    );
                    for value in [
                        "CT", "MR", "PT", "US", "CR", "DX", "MG", "NM", "XA", "RF", "OT",
                    ] {
                        ui.selectable_value(modality, value.into(), value);
                    }
                });
        });
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ComboBox::from_id_salt("pacs_date_preset")
                .width(174.0)
                .selected_text(self.pacs.effective_date_preset().label())
                .show_ui(ui, |ui| {
                    for preset in DatePreset::QUICK {
                        if ui
                            .selectable_label(
                                self.pacs.effective_date_preset() == preset,
                                preset.label(),
                            )
                            .clicked()
                        {
                            self.pacs.date_preset = Some(preset);
                            search = true;
                            ui.close();
                        }
                    }
                });
            for (label, value) in [
                (tr("Дата с", "Date from"), &mut self.pacs.search.from),
                (tr("по", "to"), &mut self.pacs.search.through),
            ] {
                ui.small(label);
                if ui
                    .add_sized(
                        [94.0, 25.0],
                        TextEdit::singleline(value).hint_text(tr("ГГГГ-ММ-ДД", "YYYY-MM-DD")),
                    )
                    .changed()
                {
                    self.pacs.date_preset = Some(DatePreset::Custom);
                }
            }
            search |= action(ui, tr("Найти", "Search"), Some(Icon::Network), true).clicked();
            refresh = ui.button(tr("Обновить", "Refresh")).clicked();
            if ui.button(tr("Сбросить фильтры", "Reset filters")).clicked() {
                self.pacs.search = Search::default();
                self.pacs.date_preset = None;
                search = true;
            }
        });
        if search || refresh {
            self.search_pacs(ctx, refresh);
        }
        ui.add_space(6.0);
        let widths = self.pacs.table.header(ui);
        let mut open = None;
        let mut selection = None;
        let mut batch = None;
        let mut export = false;
        let server = self.pacs.active.unwrap();
        let mut rows: Vec<_> = self
            .pacs
            .studies
            .iter()
            .map(|study| {
                let row = StudyRow {
                    patient: &study.patient,
                    area: &study.area,
                    stamp: study.stamp.as_ref(),
                    modalities: &study.modalities,
                    title: &study.title,
                };
                (study, row)
            })
            .collect();
        rows.sort_by(|(a, a_row), (b, b_row)| {
            self.pacs
                .table
                .compare(*a_row, *b_row)
                .then_with(|| a.uid.cmp(&b.uid))
        });
        let height = (ui.ctx().content_rect().height() * 0.35).clamp(190.0, 285.0);
        ScrollArea::vertical()
            .id_salt(("pacs_studies", server))
            .auto_shrink([false, false])
            .max_height(height)
            .min_scrolled_height(height)
            .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, indices| {
                if rows.is_empty() && self.pacs.searched {
                    ui.add_space(18.0);
                    ui.label(tr("Исследования не найдены", "No studies found"));
                }
                for index in indices {
                    let (study, row) = rows[index];
                    let cached = self.pacs.cache.get(&(server, study.uid.clone(), None));
                    let mut detail = Vec::new();
                    if let Some(count) = &study.series_count {
                        detail.push(localized_format!("{count} сер.", "{count} series"));
                    } else if let Some(count) = &study.instances {
                        detail.push(localized_format!("{count} объектов", "{count} instances"));
                    }
                    if let Some(id) = &study.study_id {
                        detail.push(format!("ID {id}"));
                    }
                    if let Some(cached) = cached {
                        detail.push(
                            if cached.complete {
                                tr("В кэше", "Cached")
                            } else {
                                tr("Неполный кэш", "Partial cache")
                            }
                            .into(),
                        );
                    }
                    let selected = self.pacs.selected.contains(&study.uid);
                    let response = table_row(
                        ui,
                        widths,
                        &study.uid,
                        row,
                        &detail.join(" · "),
                        index,
                        selected,
                    );
                    if response.clicked() || response.double_clicked() {
                        let extend =
                            ui.input(|input| input.modifiers.ctrl || input.modifiers.command);
                        selection = Some((study.uid.clone(), extend));
                        if !extend && response.double_clicked() && !self.loading {
                            open = Some(study.uid.clone());
                        }
                    }
                }
            });
        if let Some((uid, extend)) = selection {
            self.pacs.select_study(&uid, extend);
        }
        let mut find_series = None;
        let mut open_series = None;
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if self.pacs.searched {
                let count = self.pacs.studies.len();
                ui.small(localized_format!(
                    "Найдено исследований: {count}",
                    "Studies found: {count}"
                ));
            }
            let selected = self.pacs.selected.len();
            if let Some(uid) = self.pacs.single_study() {
                let key = (server, uid.to_owned(), None);
                let cached = self
                    .pacs
                    .cache
                    .get(&key)
                    .is_some_and(|study| study.complete);
                if ui
                    .add_enabled(
                        !self.loading && !self.pacs.busy,
                        Button::new(tr("Серии…", "Series…")),
                    )
                    .clicked()
                {
                    find_series = Some(uid.to_owned());
                }
                let label = if cached {
                    tr("Открыть из кэша", "Open from cache")
                } else {
                    tr("Загрузить в кэш", "Download to cache")
                };
                if ui
                    .add_enabled_ui(!self.loading && !self.pacs.busy, |ui| {
                        action(ui, label, None, !cached)
                    })
                    .inner
                    .on_hover_text(tr(
                        "Ctrl+ЛКМ для выбора нескольких исследований",
                        "Ctrl+click to select multiple studies",
                    ))
                    .clicked()
                {
                    open = Some(uid.to_owned());
                }
            } else if selected > 1 {
                let label = localized_format!(
                    "Загрузить в кэш · {selected}",
                    "Download to cache · {selected}"
                );
                if ui
                    .add_enabled_ui(!self.loading && !self.pacs.busy, |ui| {
                        action(ui, &label, None, true)
                    })
                    .inner
                    .clicked()
                {
                    batch = Some(self.pacs.selected.iter().cloned().collect());
                }
            }
            if selected > 0 {
                let ready = self.pacs.selected.iter().all(|uid| {
                    self.pacs
                        .cache
                        .keys()
                        .any(|(owner, study, _)| *owner == server && study == uid)
                });
                export = ui
                    .add_enabled(
                        ready && !self.loading && !self.pacs.busy,
                        Button::new(tr("Экспорт…", "Export…")),
                    )
                    .on_disabled_hover_text(tr(
                        "Для экспорта нужны данные в кэше",
                        "Export requires cached data",
                    ))
                    .clicked();
            }
        });
        if let Some((owner, study, series)) = &self.pacs.remote_series
            && *owner == server
            && self.pacs.single_study() == Some(study.as_str())
        {
            ui.label(tr("Открыть одну серию", "Open one series"));
            if series.is_empty() {
                ui.label(tr("Серий нет", "No series"));
            }
            ScrollArea::vertical()
                .id_salt("pacs-series")
                .max_height(128.0)
                .show(ui, |ui| {
                    for row in series {
                        let title = if row.title.is_empty() {
                            row.uid.as_str()
                        } else {
                            row.title.as_str()
                        };
                        if ui
                            .add_enabled(
                                !self.loading && !self.pacs.busy,
                                Button::new(format!("{} · {title}", row.modality)),
                            )
                            .clicked()
                        {
                            open_series = Some((study.clone(), row.uid.clone(), row.count));
                        }
                    }
                });
        }
        if export {
            let studies = self
                .pacs
                .selected
                .iter()
                .filter_map(|uid| self.pacs_export_study(server, uid))
                .collect();
            self.begin_export(studies);
        } else if let Some(uid) = find_series {
            self.pacs.busy = true;
            self.pacs.error.clear();
            let connection = self.pacs.servers[server].clone();
            let log = self.pacs.log.clone();
            self.task(ctx, move || {
                let result = connection.series(&uid, &log);
                Message::RemoteSeries(server, uid, result)
            });
        } else if let Some((uid, series, expected)) = open_series {
            self.fetch_pacs_study(ctx, uid, Some(series), expected);
        } else if let Some(uid) = open {
            self.fetch_pacs_study(ctx, uid, None, None);
        } else if let Some(uids) = batch {
            self.fetch_pacs_batch(ctx, server, uids);
        }
    }

    fn fetch_pacs_study(
        &mut self,
        ctx: &Context,
        uid: String,
        series: Option<String>,
        expected: Option<u64>,
    ) {
        if self.loading || self.pacs.busy {
            return;
        }
        let Some(server) = self.pacs.active else {
            return;
        };
        let cached = self
            .pacs
            .cache
            .get(&(server, uid.clone(), series.clone()))
            .filter(|cache| cache.complete)
            .or_else(|| {
                let series = series.as_ref()?;
                self.pacs
                    .cache
                    .get(&(server, uid.clone(), None))
                    .filter(|cache| {
                        cache.complete
                            && cache.series.iter().any(|entry| &entry.key.series == series)
                    })
            })
            .cloned();
        if let Some(study) = cached {
            self.open_cached_study(ctx, study, series);
        } else if self.prepare_pacs_cache() {
            self.pacs.busy = true;
            self.pacs.error.clear();
            self.pacs.notice.clear();
            self.start_loading(tr(
                "Загружаем исследование в кэш…",
                "Downloading study to cache…",
            ));
            self.pacs.transfer = Some(self.start_pacs_download(ctx, server, uid, series, expected));
        }
    }

    fn prepare_pacs_cache(&mut self) -> bool {
        if self.pacs.cache_directory.is_some() {
            return true;
        }
        let directory = self.pacs.log.run("CACHE-INIT", |trace| {
            trace.check(
                "create_session_cache",
                tempfile::Builder::new().prefix("voxel-session-").tempdir(),
            )
        });
        match directory {
            Ok(directory) => {
                self.pacs.cache_directory = Some(directory);
                true
            }
            Err(error) => {
                self.pacs.error = localized_format!(
                    "Не удалось открыть кэш: {error}",
                    "Could not open the cache: {error}"
                );
                false
            }
        }
    }

    fn start_pacs_download(
        &self,
        ctx: &Context,
        server: usize,
        uid: String,
        series: Option<String>,
        expected: Option<u64>,
    ) -> PacsTransfer {
        let directory = self
            .pacs
            .cache_directory
            .as_ref()
            .unwrap()
            .path()
            .to_owned();
        let connection = self.pacs.servers[server].clone();
        let sender = self.sender.clone();
        let repaint = ctx.clone();
        let expected = expected.or_else(|| {
            if series.is_some() {
                return None;
            }
            self.pacs
                .studies
                .iter()
                .find(|study| study.uid == uid)?
                .instances
                .as_ref()?
                .parse::<u64>()
                .ok()
        });
        let progress = Arc::new(DownloadProgress::new(
            expected.and_then(|n| usize::try_from(n).ok()),
        ));
        let transfer = PacsTransfer::new(progress.clone());
        let log = self.pacs.log.clone();
        self.task(ctx, move || {
            let result = connection.download(
                &uid,
                series.as_deref(),
                expected,
                &directory,
                &log,
                &progress,
                |study| {
                    let _ = sender.send(Message::SeriesReady(server, study));
                    repaint.request_repaint();
                },
            );
            Message::Cached(server, uid, series, result)
        });
        transfer
    }

    fn fetch_pacs_batch(&mut self, ctx: &Context, server: usize, uids: Vec<String>) {
        if self.loading || self.pacs.busy || uids.is_empty() {
            return;
        }
        let mut queued = VecDeque::new();
        let mut ready = VecDeque::new();
        for uid in &uids {
            if let Some(study) = self
                .pacs
                .cache
                .get(&(server, uid.clone(), None))
                .filter(|study| study.complete)
            {
                ready.push_back(study.clone());
            } else {
                queued.push_back(uid.clone());
            }
        }
        if !queued.is_empty() && !self.prepare_pacs_cache() {
            return;
        }
        self.recent.set_pacs_batch(&uids);
        self.show_series = true;
        for study in &ready {
            self.register_batch_study(study);
        }
        self.pacs.error.clear();
        self.pacs.notice.clear();
        self.pacs.busy = true;
        self.start_loading(tr(
            "Загружаем исследования в кэш…",
            "Downloading studies to cache…",
        ));
        self.pacs.batch = Some(PacsBatch {
            complete: ready.len(),
            queued,
            active: BTreeMap::new(),
            total: uids.len(),
            partial: 0,
            failed: 0,
            first_error: String::new(),
            ready,
            opening: false,
            opened: false,
            open_error: String::new(),
        });
        self.advance_pacs_batch(ctx, server);
    }

    fn register_batch_study(&mut self, study: &Arc<CachedStudy>) {
        self.cached_catalog.register_cache(study);
        self.recent.remember_cached(study);
        self.queue_vault_cache(study.clone(), None);
    }

    fn advance_pacs_batch(&mut self, ctx: &Context, server: usize) {
        let mut batch = self.pacs.batch.take().unwrap();
        // One C-MOVE listener per local port. C-GET and WADO each use their own connection.
        let profile = &self.pacs.servers[server];
        let limit = if profile.transport == Transport::Dimse
            && profile.dimse.retrieval == Retrieval::Move
        {
            1
        } else {
            2
        };
        while batch.active.len() < limit {
            let Some(uid) = batch.queued.pop_front() else {
                break;
            };
            let transfer = self.start_pacs_download(ctx, server, uid.clone(), None, None);
            batch.active.insert(uid, transfer);
        }
        if !batch.opened && !batch.opening {
            if let Some(study) = batch.ready.pop_front() {
                batch.opening = true;
                self.loading = false;
                self.load(
                    ctx,
                    Source::Cache(study),
                    None,
                    LoadDialog::PacsBatch,
                    tr(
                        "Открываем исследование из кэша…",
                        "Opening the study from cache…",
                    ),
                );
            } else {
                self.loading = !batch.active.is_empty();
            }
        }
        if batch.active.is_empty() && !batch.opening {
            self.pacs.busy = false;
            self.pacs.notice = batch.summary();
            let error = if batch.failed > 0 {
                &batch.first_error
            } else if !batch.opened {
                &batch.open_error
            } else {
                ""
            };
            if !error.is_empty() {
                self.pacs.error = format!("{} · {error}", self.pacs.notice);
            }
            if !self.loading {
                self.status.clone_from(&self.pacs.notice);
                self.status_error = !error.is_empty();
            }
        } else {
            self.pacs.batch = Some(batch);
        }
    }

    fn pacs_batch_result(
        &mut self,
        ctx: &Context,
        server: usize,
        uid: String,
        result: Result<CachedStudy>,
    ) {
        let batch = self.pacs.batch.as_mut().unwrap();
        batch.active.remove(&uid);
        match result {
            Ok(study) => {
                if study.complete {
                    batch.complete += 1;
                } else {
                    batch.partial += 1;
                }
                let study = Arc::new(study);
                if !batch.opened {
                    batch.ready.push_back(study.clone());
                }
                self.register_batch_study(&study);
                self.pacs.cache.insert((server, uid, None), study);
            }
            Err(error) => {
                batch.failed += 1;
                if batch.first_error.is_empty() {
                    batch.first_error = format!("{error:#}");
                }
            }
        }
        self.advance_pacs_batch(ctx, server);
    }

    fn open_cached_study(
        &mut self,
        ctx: &Context,
        study: Arc<CachedStudy>,
        series: Option<String>,
    ) {
        self.cached_catalog.register_cache(&study);
        self.queue_vault_cache(study.clone(), series.clone());
        self.pacs.error.clear();
        if let Some(series) = series {
            self.catalog.open = false;
            self.pacs.transfer = None;
            self.load(
                ctx,
                Source::Cache(study.clone()),
                Some(SeriesKey {
                    study: study.study_uid.clone(),
                    series,
                }),
                LoadDialog::Series,
                tr("Открываем серию PACS…", "Opening PACS series…"),
            );
            return;
        }
        let selection = self.recent.studies.iter().find_map(|entry| {
            study
                .series
                .iter()
                .any(|series| series.key == entry.series)
                .then(|| entry.series.clone())
        });
        self.pacs.busy = true;
        self.load(
            ctx,
            Source::Cache(study),
            selection,
            LoadDialog::Pacs,
            tr(
                "Открываем исследование из кэша…",
                "Opening the study from cache…",
            ),
        );
    }

    fn browser_catalog(&self) -> &Catalog {
        if self.folder_path.is_some() {
            &self.folder_catalog
        } else {
            &self.catalog
        }
    }

    fn browser_catalog_mut(&mut self) -> &mut Catalog {
        if self.folder_path.is_some() {
            &mut self.folder_catalog
        } else {
            &mut self.catalog
        }
    }

    fn cancel_folder_scan(&mut self) {
        if let Some(scan) = self.folder_scan.take() {
            scan.store(true, Ordering::Relaxed);
        }
    }

    fn scan_folder(&mut self, ctx: &Context, path: PathBuf) {
        self.cancel_folder_scan();
        self.folder_input = path.to_string_lossy().into_owned();
        self.folder_path = Some(path.clone());
        self.folder_catalog = Catalog::default();
        let scan = Arc::new(AtomicBool::new(false));
        self.folder_scan = Some(Arc::clone(&scan));
        self.task(ctx, move || {
            let result = dicom::index_folder(&path, &scan).map(Catalog::from_folder);
            Message::FolderIndexed(scan, result)
        });
    }

    fn folder_controls(&mut self, ctx: &Context, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("Папка исследований", "Study folder"));
            let input = ui.add(
                TextEdit::singleline(&mut self.folder_input)
                    .desired_width((ui.available_width() * 0.49).clamp(135.0, 480.0))
                    .hint_text(tr(
                        "Путь к папке с DICOM и ZIP",
                        "Path to DICOM and ZIP folder",
                    )),
            );
            if ui
                .add_enabled(!self.loading, Button::new(tr("Обзор…", "Browse…")))
                .clicked()
            {
                let start = self
                    .folder_path
                    .clone()
                    .filter(|path| path.is_dir())
                    .or_else(|| self.last_directory.clone());
                self.picker = Some(FilePicker::new(start, ImportSource::CatalogFolder));
            }
            let path = self.folder_input.trim();
            let can_scan = !path.is_empty() && !self.loading;
            let show = ui
                .add_enabled(can_scan, Button::new(tr("Показать", "Show folder")))
                .on_hover_text(tr("Просканировать папку заново", "Rescan folder"))
                .clicked();
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if can_scan && (show || enter) {
                self.scan_folder(ctx, PathBuf::from(path));
            }
            if self.folder_path.is_some()
                && ui
                    .add_enabled(
                        !self.loading,
                        Button::new(tr("Сбросить папку", "Clear folder")),
                    )
                    .clicked()
            {
                self.cancel_folder_scan();
                self.folder_path = None;
                self.folder_input.clear();
                self.folder_catalog = Catalog::default();
            }
        });
        ui.add_space(4.0);
    }

    fn catalog_modal(&mut self, ctx: &Context) {
        if !self.catalog.open
            || self.export.is_some()
            || self
                .picker
                .as_ref()
                .is_some_and(|picker| picker.source == ImportSource::CatalogFolder)
        {
            return;
        }
        let active = (!self.primary_from_pacs && self.folder_path.is_none())
            .then(|| self.series())
            .flatten()
            .map(|series| series.key.study.clone());
        let mut import = false;
        let dialog = viewer_modal("catalog-dialog")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 70.0).clamp(820.0, 1050.0));
                dialog_title(ui, tr("Проводник исследований", "Study browser"), "DICOM");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(tr("Источник", "Source"));
                    ui.selectable_value(
                        &mut self.browser_source,
                        BrowserSource::Local,
                        tr("Локальные файлы", "Local files"),
                    );
                    ui.selectable_value(&mut self.browser_source, BrowserSource::Pacs, "PACS");
                    if ui.button("Voxel Vault").clicked() {
                        self.vault.open = true;
                        ui.close();
                    }
                    if self.browser_source == BrowserSource::Local {
                        import = ui
                            .add_enabled(
                                !self.loading,
                                Button::new(tr("Импорт DICOM…", "Import DICOM…")),
                            )
                            .clicked();
                    }
                });
                ui.separator();
                match self.browser_source {
                    BrowserSource::Local => {
                        self.folder_controls(ctx, ui);
                        let busy = self.loading || self.folder_scan.is_some();
                        let empty = if self.folder_scan.is_some() {
                            tr("Сканирование папки…", "Scanning folder…")
                        } else if self.folder_path.is_some() {
                            tr(
                                "В папке нет совместимых исследований",
                                "No compatible studies in this folder",
                            )
                        } else {
                            tr(
                                "Импортированные исследования появятся здесь",
                                "Imported studies will appear here",
                            )
                        };
                        self.browser_catalog_mut()
                            .ui(ui, active.as_deref(), busy, empty)
                    }
                    BrowserSource::Pacs => {
                        self.pacs_browser(ctx, ui);
                        None
                    }
                }
            });
        if import {
            self.catalog.open = false;
            self.choose_dicom();
        } else if let Some(StudyAction::Export(uid)) = &dialog.inner {
            self.export_local(uid);
        } else if let Some(StudyAction::Open(uid)) = dialog.inner {
            if active.as_deref() == Some(uid.as_str()) {
                self.catalog.open = false;
                return;
            }
            let choices = self.browser_catalog().series_in(&uid);
            let key = self
                .recent
                .studies
                .iter()
                .find(|entry| {
                    entry.series.study == uid
                        && self.browser_catalog().source(&entry.series).is_some()
                })
                .map(|entry| entry.series.clone())
                .or_else(|| choices.first().map(|(key, _)| (*key).clone()));
            if let Some(key) = key {
                self.open_series(ctx, key, LoadDialog::Catalog);
            }
        } else if dialog.should_close() {
            self.catalog.open = false;
        }
    }

    fn file_modal(&mut self, ctx: &Context) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let dialog = viewer_modal("file-dialog")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| picker.ui(ui));
        if let Some(paths) = dialog.inner {
            self.last_directory = Some(picker.directory.clone());
            let source = picker.source;
            self.picker = None;
            if let Some(action) = self.vault_picker.take() {
                match action {
                    VaultPicker::Path(create) => {
                        if let Some(path) = paths.first() {
                            let path = if create {
                                path.join("VoxelVault.vxl")
                            } else {
                                path.clone()
                            };
                            self.vault.path = path.to_string_lossy().into_owned();
                        }
                    }
                    VaultPicker::Import => self.vault_operation(
                        ctx,
                        crate::vault::ui::Operation::Import(crate::vault::Import::Local {
                            paths: paths.into(),
                            study: None,
                            series: None,
                        }),
                        false,
                    ),
                }
                return;
            }
            #[cfg(not(target_os = "android"))]
            if matches!(
                source,
                ImportSource::ThemeFile | ImportSource::ThemeExportFolder
            ) {
                if let Some(path) = paths.first() {
                    self.appearance_file(ctx, source, path);
                }
                return;
            }
            if source == ImportSource::ExportFolder {
                if let (Some(panel), Some(path)) = (&mut self.export, paths.first()) {
                    panel.set_folder(path);
                }
            } else if source == ImportSource::CatalogFolder {
                if let Some(path) = paths.into_iter().next() {
                    self.scan_folder(ctx, path);
                }
            } else if source == ImportSource::Mask {
                if let Some(path) = paths.into_iter().next()
                    && let Some(volume) = self.volume.clone()
                {
                    self.cancel_surface();
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.surface_pending = Some(SurfaceTask {
                        cancel: Arc::clone(&cancel),
                        importing: true,
                    });
                    self.engine_status.clear();
                    self.task(ctx, move || {
                        let result =
                            SegmentMask::read(&path, &volume, &cancel).map(SurfaceUpdate::Mask);
                        Message::Surface(cancel, result)
                    });
                }
            } else {
                self.open_paths(ctx, paths);
            }
        } else if dialog.should_close() {
            self.picker = None;
            self.vault_picker = None;
        }
    }

    #[cfg(not(target_os = "android"))]
    fn engine_version_status(&self) -> (&'static str, Option<EngineFailure>) {
        if self.startup == Startup::Safe {
            return (
                tr(
                    "Безопасный режим · штатный путь",
                    "Safe mode · standard rendering",
                ),
                None,
            );
        }
        if self.device_lost.load(Ordering::Acquire) {
            return (
                tr(
                    "Устройство GPU потеряно. Для восстановления GPU перезапустите Voxel.",
                    "GPU device lost. Restart Voxel to restore GPU rendering.",
                ),
                None,
            );
        }
        if matches!(self.gpu, Some(VolumeRenderer::OpenGl { .. })) {
            return (
                tr(
                    "Работает OpenGL. Версия штатного wgpu сохранена.",
                    "OpenGL is in use. Standard wgpu version saved.",
                ),
                None,
            );
        }
        let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu else {
            return (
                tr("Штатный wgpu недоступен", "Standard wgpu unavailable"),
                None,
            );
        };
        if !self.gpu_available() {
            return (
                tr("Штатный wgpu недоступен", "Standard wgpu unavailable"),
                None,
            );
        }
        if self.engine_version == EngineVersion::Re1 {
            return (tr("Basic активен", "Basic active"), None);
        }
        if self.layout.volume() && self.style == RenderStyle::Surface {
            return (
                tr(
                    "Поверхность отображается через Basic",
                    "Surface is rendered by Basic",
                ),
                None,
            );
        }
        match volume_wgpu::Renderer::experimental_status(state) {
            EngineStatus::Preparing => (
                tr(
                    "Advanced подготавливается · работает Basic",
                    "Preparing Advanced · Basic active",
                ),
                None,
            ),
            EngineStatus::Re2 => (tr("Advanced активен", "Advanced active"), None),
            EngineStatus::Fallback(failure) => (
                tr(
                    "Advanced недоступен · возврат к Basic",
                    "Advanced unavailable · using Basic",
                ),
                Some(failure),
            ),
            _ => (tr("Advanced ожидает открытия 3D", "Advanced waiting for 3D"), None),
        }
    }

    #[cfg(target_os = "android")]
    fn settings_modal(&mut self, ctx: &Context) {
        let colors = theme::chrome(ctx);
        if !self.settings_open || self.picker.is_some() {
            return;
        }
        let mut language = self.language;
        let mut touch = self.touch.settings;
        #[cfg(target_os = "android")]
        let mut render_device = self.render_device;
        let dialog = viewer_modal("settings-dialog")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(380.0_f32.min((ctx.content_rect().width() - 52.0).max(200.0)));
                dialog_title(ui, tr("Настройки", "Settings"), "");
                ui.add_space(12.0);
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 110.0).max(100.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(tr("Язык интерфейса", "Interface language"));
                            ui.selectable_value(&mut language, Language::Russian, "Русский");
                            ui.selectable_value(&mut language, Language::English, "English");
                        });
                        ui.separator();
                        if let Some(path) = app_log::path() {
                            ui.small(tr("Журнал программы", "Application log"))
                                .on_hover_text(path.display().to_string());
                            ui.monospace("voxel.log");
                        }
                        ui.separator();
                        ui.checkbox(&mut touch.enabled, tr("Сенсорные жесты", "Touch gestures"));
                        ui.horizontal_wrapped(|ui| {
                            ui.label(tr("Размер элементов", "Control size"));
                            ui.selectable_value(
                                &mut touch.ui,
                                touch::UiMode::Auto,
                                tr("Авто", "Auto"),
                            );
                            ui.selectable_value(
                                &mut touch.ui,
                                touch::UiMode::Large,
                                tr("Сенсорный", "Touch"),
                            );
                            ui.selectable_value(
                                &mut touch.ui,
                                touch::UiMode::Compact,
                                tr("Компактный", "Compact"),
                            );
                        });
                        ui.checkbox(
                            &mut touch.keyboard,
                            tr("Экранная клавиатура", "On-screen keyboard"),
                        );
                        #[cfg(target_os = "android")]
                        {
                            ui.separator();
                            ui.label(tr("Рендеринг 3D", "3D rendering"));
                            ui.selectable_value(
                                &mut render_device,
                                RenderDevice::Cpu,
                                tr(
                                    "CPU · для слабых устройств",
                                    "CPU · for lower-powered devices",
                                ),
                            );
                            ui.selectable_value(
                                &mut render_device,
                                RenderDevice::Gpu,
                                tr(
                                    "GPU · только для мощных устройств",
                                    "GPU · powerful devices only",
                                ),
                            );
                            if render_device == RenderDevice::Gpu
                                && (self.gpu_failed.load(Ordering::Relaxed)
                                    || self.device_lost.load(Ordering::Relaxed))
                            {
                                ui.colored_label(
                                    colors.error,
                                    tr(
                                        "GPU недоступен. Используется CPU.",
                                        "GPU unavailable. Using CPU.",
                                    ),
                                );
                            }
                        }
                        ui.separator();
                        ui.heading(tr("Внешний вид", "Appearance"));
                        self.appearance_ui(ui);
                        if !self.settings_error.is_empty() {
                            ui.colored_label(colors.error, &self.settings_error);
                        }
                    });
            });
        if dialog.should_close() {
            self.settings_open = false;
        }
        #[cfg(target_os = "android")]
        if render_device != self.render_device {
            self.render_device = render_device;
            self.gpu_failed.store(false, Ordering::Relaxed);
            if render_device == RenderDevice::Cpu
                && let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu
            {
                volume_wgpu::Renderer::release(state);
            }
            self.settings_error = render_device
                .save()
                .err()
                .map_or_else(String::new, |error| {
                    localized_format!(
                        "Не удалось сохранить настройки · {error}",
                        "Could not save settings · {error}"
                    )
                });
            ctx.request_repaint();
        }
        if touch != self.touch.settings {
            self.touch.settings = touch;
            self.settings_error = touch.save().err().map_or_else(String::new, |error| {
                localized_format!(
                    "Не удалось сохранить настройки · {error}",
                    "Could not save settings · {error}"
                )
            });
            ctx.request_repaint();
        }
        if language != self.language {
            self.language = language;
            language.activate();
            self.settings_error = language.save().err().map_or_else(String::new, |error| {
                localized_format!(
                    "Не удалось сохранить настройки · {error}",
                    "Could not save settings · {error}"
                )
            });
            ctx.send_viewport_cmd(ViewportCommand::Title(window_title()));
            if !self.loading && !self.status_error && self.series().is_some() {
                self.status = self.series_status();
            }
            ctx.request_repaint();
        }
    }

    fn comparison_modal(&mut self, ctx: &Context) {
        let Some(slot) = self.compare_picker else {
            return;
        };
        let mut clear = false;
        let dialog = viewer_modal("compare-dialog")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                let screen = ctx.content_rect();
                ui.set_width((screen.width() - 48.0).clamp(280.0, 1050.0));
                let title = localized_format!("Серия для окна {}", "Series for pane {}", slot + 1);
                dialog_title(ui, &title, "DICOM");
                ui.add_space(9.0);
                ui.add_sized(
                    [ui.available_width(), 30.0],
                    TextEdit::singleline(&mut self.compare_filter).hint_text(tr(
                        "Пациент, исследование или серия",
                        "Patient, study or series",
                    )),
                );

                let query = self.compare_filter.trim().to_lowercase();
                let widths = self
                    .comparison_table
                    .header_with_title(ui, tr("Серия", "Series"));
                let mut seen = BTreeSet::new();
                let rows = self
                    .folder_catalog
                    .comparison_choices()
                    .chain(self.catalog.comparison_choices())
                    .chain(self.cached_catalog.comparison_choices());
                let mut rows: Vec<_> = rows
                    .filter(|(key, series, study)| {
                        seen.insert(*key)
                            && [
                                series.title_label(),
                                study.title,
                                study.patient.name.as_deref().unwrap_or_default(),
                                study.patient.id.as_deref().unwrap_or_default(),
                                &series.modality,
                            ]
                            .iter()
                            .any(|value| value.to_lowercase().contains(&query))
                    })
                    .map(|(key, series, study)| {
                        (
                            key,
                            series,
                            study,
                            BTreeSet::from([series.modality.clone()]),
                        )
                    })
                    .collect();
                rows.sort_by(|a, b| {
                    self.comparison_table.compare(
                        StudyRow {
                            title: a.1.title_label(),
                            modalities: &a.3,
                            ..a.2
                        },
                        StudyRow {
                            title: b.1.title_label(),
                            modalities: &b.3,
                            ..b.2
                        },
                    )
                });
                let mut selected = None;
                if rows.is_empty() {
                    ui.label(tr(
                        "Нет подходящих импортированных серий",
                        "No matching imported series",
                    ));
                }
                ScrollArea::vertical()
                    .max_height((screen.height() - 200.0).clamp(115.0, 390.0))
                    .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
                        for index in range {
                            let (key, series, study, modalities) = &rows[index];
                            let entry = StudyRow {
                                modalities,
                                title: series.title_label(),
                                ..*study
                            };
                            let current = self
                                .slot_series(slot)
                                .is_some_and(|current| current.key == **key);
                            let frames = series.frames;
                            let name = dicom::study_description(study.title);
                            let detail = localized_format!(
                                "{frames} кадр. · {name}",
                                "{frames} frames · {name}"
                            );
                            if table_row(ui, widths, &key.study, entry, &detail, index, current)
                                .clicked()
                            {
                                selected = Some((*key).clone());
                            }
                        }
                    });
                if slot > 0 && self.comparison[slot - 1].is_some() {
                    ui.separator();
                    clear = ui.button(tr("Освободить панель", "Clear pane")).clicked();
                }
                selected
            });
        if let Some(key) = dialog.inner {
            self.compare_picker = None;
            if self
                .slot_series(slot)
                .is_none_or(|series| series.key != key)
            {
                self.open_in_grid(ctx, slot, key);
            }
        } else if clear {
            self.save_comparison(slot);
            self.comparison[slot - 1] = None;
            self.source_focus = 0;
            self.enlarged = None;
            self.link = None;
            self.measurements.cancel();
            self.compare_picker = None;
        } else if dialog.should_close() {
            self.compare_picker = None;
        }
    }
}

fn numeric_shortcut(ctx: &Context, allowed: impl Fn(usize) -> bool) -> Option<usize> {
    if text_field_focused(ctx) || Popup::is_any_open(ctx) {
        return None;
    }
    ctx.input_mut(|input| {
        if !input.modifiers.is_none() {
            return None;
        }
        PRESET_KEYS
            .into_iter()
            .enumerate()
            .filter(|&(index, _)| allowed(index))
            .find_map(|(index, key)| input.consume_key(Modifiers::NONE, key).then_some(index))
    })
}

fn preset_shortcut(ctx: &Context, calibrated: bool) -> Option<Preset> {
    numeric_shortcut(ctx, |index| {
        calibrated || Preset::ALL[index] == Preset::Gray
    })
    .map(|index| Preset::ALL[index])
}

fn clinical_preset(preset: Preset) -> Preset {
    if preset == Preset::Bone && cfg!(not(target_os = "android")) {
        Preset::CtBone
    } else {
        preset
    }
}

impl eframe::App for Viewer {
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        #[cfg(not(target_os = "android"))]
        if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
            volume_wgpu::Renderer::sync_desktop(state, None, None);
        }
        if let Some(progress) = &self.vault.progress {
            progress.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(session) = self.vault.session.take() {
            // Let a pending write reach the next cancellation check before closing the file.
            drop(session.lock());
        }
        if let Some(gl) = gl
            && let Some(VolumeRenderer::OpenGl { renderer, .. }) = &self.gpu
        {
            renderer.lock().unwrap().destroy(gl);
        }
    }

    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        let now = raw.time.unwrap_or_else(|| ctx.input(|input| input.time));
        let available = self.view_input_available() && !Popup::is_any_open(ctx);
        self.touch_repaint = self.touch.ingest(raw, now, |zones, point| {
            available
                .then(|| {
                    let layer = ctx.layer_id_at(point)?;
                    if self
                        .measurements
                        .label_regions
                        .iter()
                        .any(|(rect, owner)| *owner == layer && rect.contains(point))
                    {
                        return None;
                    }
                    zones
                        .iter()
                        .copied()
                        .find(|zone| zone.bounds.contains(point) && zone.layer == layer)
                })
                .flatten()
        });
        self.measurements.label_regions.clear();
        if self.touch.settings.keyboard {
            self.touch.keyboard.input(ctx, raw);
        }
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.language.activate();
        #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
        crate::update::frame(ctx);
        if let Some(delay) = self.touch_repaint {
            ctx.request_repaint_after(delay);
        }
        let touch_ui = self.touch.large();
        if touch_ui != self.touch_ui && !self.touch.in_contact() && !Popup::is_any_open(ctx) {
            self.touch_ui = touch_ui;
            self.appearance.apply(ctx, touch_ui);
        }
        #[cfg(target_os = "android")]
        self.poll_appearance(ctx);
        self.pump(ctx);
        #[cfg(target_os = "android")]
        self.prepare_mobile_gpu(ctx, _frame);
        if self.series_drag.is_some()
            && (!self.can_drag_series(ctx)
                || ctx.input_mut(|input| {
                    !input.focused || input.consume_shortcut(&ESCAPE_KEY)
                }))
        {
            self.series_drag = None;
        }
        if !self.vault.automatic {
            self.vault.pending.clear();
        }
        if !self.vault.busy()
            && let Some(import) = self.vault.pending.pop_front()
        {
            self.vault_operation(ctx, crate::vault::ui::Operation::Import(import), true);
        }
        if self.vault.progress.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        let shortcuts_available = self.shortcuts_available(ctx);
        let compact = ctx.content_rect().width() < 1240.0;
        self.header(ctx);
        self.workflow_windows(ctx);
        self.footer(ctx);
        if self.enlarged.is_none()
            && self.show_series
            && (self.series().is_some() || !self.recent.studies.is_empty())
        {
            self.sidebar(ctx, if compact { 172.0 } else { 195.0 });
        }
        self.crop_dragging = false;
        self.lut_dragging = false;
        self.volume_settings_window(ctx);
        self.central(ctx);
        self.paint_series_drag(ctx);
        self.vault_modal(ctx);
        self.file_modal(ctx);
        #[cfg(target_os = "android")]
        {
            self.android_import_modal(ctx);
            self.touch_window_modal(ctx);
        }
        if self.pacs.log_export.is_some() {
            self.pacs_log_modal(ctx);
        } else {
            self.catalog_modal(ctx);
        }
        self.settings_modal(ctx);
        self.export_modal(ctx);
        self.comparison_modal(ctx);
        self.measurements.text_modal(ctx);
        self.touch.keyboard.show(
            ctx,
            self.touch.settings.keyboard && (self.touch_ui || cfg!(target_os = "android")),
            self.language == Language::Russian,
        );
        #[cfg(target_os = "android")]
        ctx.output_mut(|output| output.ime = None);
        if shortcuts_available && self.shortcuts_available(ctx) {
            if self.series().is_some() {
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::I))
                    && let Some(value) = self.polarity() {
                    *value = !*value;
                    ctx.request_repaint();
                }
                if self.can_link() && link_shortcut(ctx) {
                    self.toggle_link();
                    ctx.request_repaint();
                }
                if let Some(tool) = tool_shortcut(ctx)
                    && self.tool_available(tool)
                {
                    self.select_tool(tool);
                    ctx.request_repaint();
                }
                if ctx.input_mut(|input| input.consume_shortcut(&UNDO_KEY))
                    && let Some(slice) = self.current_slice()
                    && let Some(key) = self.inspected_series().map(|series| series.key.clone())
                {
                    self.measurements.undo_edit(&key,slice);
                    ctx.request_repaint();
                }
                if ctx.input_mut(|i|i.consume_shortcut(&DELETE_KEY))
                    && let Some(slice)=self.current_slice()
                    && let Some(key)=self.inspected_series().map(|s|s.key.clone())
                    && let Some(index)=self.measurements.selected(&key,slice) {
                    self.measurements.delete_mark(&key,slice,index);
                    ctx.request_repaint();
                }
            }
            if self.layout == Layout::Volume
                || (self.layout == Layout::Combined && self.focused == 3)
            {
                if let Some(preset) = preset_shortcut(ctx, self.calibrated_volume) {
                    self.select_preset(clinical_preset(preset));
                    ctx.request_repaint();
                }
            } else if let Some(series) = self.inspected_series()
                && series.frames[self.inspected_view().frame].grayscale()
                && let Some(original) = self.original_window()
                && let Some(index) =
                    numeric_shortcut(ctx, |index| self.slice_has_hu() || index == 8)
            {
                self.set_window(window_presets(original)[index].1);
                ctx.request_repaint();
            }
            if ctx.input_mut(|i| i.consume_shortcut(&ESCAPE_KEY)) {
                if !self.measurements.abort_edit() {self.enlarged = None;}
                self.measurements.cancel();
                ctx.request_repaint();
            }
            if ctx.input_mut(|i| i.consume_shortcut(&OPEN_KEY)) {
                self.choose_dicom();
                ctx.request_repaint();
            }
            let paths: Vec<_> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            if !paths.is_empty() {
                self.open_paths(ctx, paths);
            }
        }
        self.store_marks(ctx);
        // Settings and series changes have been applied. An egui callback
        // produced earlier in this frame cannot publish an obsolete request.
        #[cfg(not(target_os = "android"))]
        self.sync_volume_engine(ctx.input(|input| input.viewport().close_requested()));
    }
}

#[cfg(not(target_os = "android"))]
fn engine_failure(failure: EngineFailure) -> &'static str {
    match failure {
        EngineFailure::Capabilities => tr(
            "Адаптер не поддерживает необходимые возможности Advanced",
            "The adapter lacks capabilities required by Advanced",
        ),
        EngineFailure::Grid(reason) => {
            use crate::volume_engine::re2::GridError;
            match reason {
                GridError::InvalidDimensions => {
                    tr("Недопустимые размеры сетки", "Invalid grid dimensions")
                }
                GridError::NonFiniteTransform => tr(
                    "Неконечное преобразование координат",
                    "Non-finite coordinate transform",
                ),
                GridError::InvalidVoxelSpacing => {
                    tr("Некорректный шаг вокселей", "Invalid voxel spacing")
                }
                GridError::SingularTransform => {
                    tr("Вырожденная матрица сетки", "Singular grid transform")
                }
                GridError::IllConditionedTransform => tr(
                    "Численно неустойчивая матрица сетки",
                    "Ill-conditioned grid transform",
                ),
                GridError::ResamplingGeometryMismatch => tr(
                    "Размеры исходной и GPU-сетки несовместимы",
                    "Source and GPU grid dimensions are incompatible",
                ),
            }
        }
        EngineFailure::UnsupportedTextureLayout => tr(
            "Неподдерживаемый формат GPU-текстуры",
            "Unsupported GPU texture layout",
        ),
        EngineFailure::Validation => tr(
            "Ошибка проверки GPU-прохода Advanced",
            "Advanced pass validation failed",
        ),
        EngineFailure::Resource => tr(
            "Ресурсы GPU несовместимы с Advanced",
            "Incompatible Advanced GPU resources",
        ),
        EngineFailure::Budget => tr("Превышен бюджет памяти Advanced", "Advanced memory budget exceeded"),
        EngineFailure::OutOfMemory => {
            tr("Недостаточно памяти для Advanced", "Out of memory preparing Advanced")
        }
        EngineFailure::Preparation => tr("Ошибка подготовки Advanced", "Advanced preparation failed"),
    }
}

const OPEN_KEY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const UNDO_KEY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
const DELETE_KEY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Delete);
const LINK_KEY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::L);
const ESCAPE_KEY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Escape);

const TOOL_KEYS: [(Tool, Key, Modifiers, &str); 10] = [
    (Tool::Scroll, Key::S, Modifiers::NONE, "S"),
    (Tool::Length, Key::L, Modifiers::NONE, "L"),
    (Tool::Ellipse, Key::E, Modifiers::NONE, "E"),
    (Tool::Outline, Key::C, Modifiers::NONE, "C"),
    (Tool::Angle, Key::A, Modifiers::NONE, "A"),
    (Tool::Cobb, Key::A, Modifiers::ALT, "Alt+A"),
    (Tool::Hu, Key::H, Modifiers::NONE, "H"),
    (Tool::Zoom, Key::Z, Modifiers::NONE, "Z"),
    (Tool::Loupe, Key::Z, Modifiers::ALT, "Alt+Z"),
    (Tool::Pan, Key::P, Modifiers::NONE, "P"),
];

fn tool_hotkey(tool: Tool) -> Option<(Key, Modifiers, &'static str)> {
    TOOL_KEYS
        .iter()
        .find(|(current, ..)| *current == tool)
        .map(|&(_, key, modifiers, label)| (key, modifiers, label))
}

fn text_field_focused(ctx: &Context) -> bool {
    ctx.memory(|memory| memory.focused())
        .is_some_and(|id| TextEdit::load_state(ctx, id).is_some())
}

fn link_shortcut(ctx: &Context) -> bool {
    ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(event, Event::Key {
            key, physical_key, modifiers,
            pressed: true, repeat: false,
        } if (*key == LINK_KEY.logical_key || *physical_key == Some(LINK_KEY.logical_key)) && modifiers.matches_exact(LINK_KEY.modifiers))
        })
    })
}

fn tool_shortcut(ctx: &Context) -> Option<Tool> {
    ctx.input_mut(|input| {
        let mut selected = None;
        input.events.retain(|event| {
            let Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                modifiers,
            } = event
            else {
                return true;
            };
            let tool = TOOL_KEYS.iter().find(|(_, expected, required, _)| {
                (*key == *expected || *physical_key == Some(*expected))
                    && modifiers.matches_exact(*required)
            });
            if let Some((tool, ..)) = tool {
                selected = Some(*tool);
            }
            tool.is_none()
        });
        selected
    })
}

fn slice_index(volume: &Volume, position: f32, axis: usize) -> i32 {
    ((position - volume.low[axis]) / volume.step(axis)).round() as i32
}

fn window_presets(original: Window) -> [(&'static str, Window); 9] {
    [
        (tr("Кости", "Bone"), Window::linear(450.0, 1800.0)),
        (tr("Лёгкие", "Lung"), Window::linear(-600.0, 1500.0)),
        (tr("Мозг", "Brain"), Window::linear(40.0, 80.0)),
        (
            tr("Мягкие ткани", "Soft tissue"),
            Window::linear(40.0, 400.0),
        ),
        (
            tr("Брюшная полость", "Abdomen"),
            Window::linear(50.0, 350.0),
        ),
        (
            tr("Средостение", "Mediastinum"),
            Window::linear(40.0, 350.0),
        ),
        (tr("Печень", "Liver"), Window::linear(60.0, 160.0)),
        (tr("Сосуды", "Vessels"), Window::linear(200.0, 600.0)),
        (tr("Из серии", "From series"), original),
    ]
}

fn dragged_window(window: Window, delta: Vec2) -> Window {
    let scale = window.width.sqrt().max(1.0) * 0.08;
    Window {
        center: (window.center - delta.y * scale).clamp(-1.0e12, 1.0e12),
        width: (window.width + delta.x * scale).clamp(1.0, 1.0e12),
        ..window
    }
}

fn drag_slice_steps(action: Gesture, steps: &mut i32, response: &Response) -> i32 {
    if action.tool != Tool::Scroll {
        return 0;
    }
    if response.drag_started_by(action.button) {
        *steps = 0;
    }
    if response.dragged_by(action.button) {
        let current = (response.total_drag_delta().unwrap_or_default().y / 12.0).trunc() as i32;
        let difference = current - *steps;
        *steps = current;
        return difference;
    }
    0
}

fn click_measurement(tool: Tool) -> bool {
    matches!(tool, Tool::Angle | Tool::Cobb | Tool::Hu)
}

#[derive(Default)]
struct Measurements {
    editor: edit::Editor,
    drawing: Option<(SeriesKey, Drawing)>,
    angle: Option<(SeriesKey, Slice, Tool, Vec<Pos2>)>,
    arrow: Option<(SeriesKey, Slice, Pos2)>,
    text_note: Option<TextNote>,
    annotations: BTreeMap<SeriesKey, Vec<Annotation>>,
    volume_anchor: Option<(SeriesKey, Vec3, bool)>,
    volume_rulers: BTreeMap<SeriesKey, Vec<VolumeRuler>>,
    label_regions: Vec<(Rect, LayerId)>,
    click: Option<PaneClick>,
}

struct VolumeRuler {
    points: [Vec3; 2],
    approximate: bool,
    label_offset: Vec2,
}

struct PaneClick {
    pane: Id,
    point: Pos2,
    time: f64,
    deferred: bool,
}

#[derive(Default)]
struct PaneClicks {
    points: [Option<Pos2>; 2],
    enlarge: bool,
}

struct TextNote {
    series: SeriesKey,
    slice: Slice,
    point: Pos2,
    value: String,
    focused: bool,
}

impl Measurements {
    fn cancel(&mut self) {
        self.abort_edit();
        self.drawing = None;
        self.angle = None;
        self.arrow = None;
        self.volume_anchor = None;
        self.click = None;
    }

    fn pane_clicks(&mut self, response: &Response, can_enlarge: bool, defer: bool) -> PaneClicks {
        let current = response
            .clicked_by(PointerButton::Primary)
            .then(|| response.interact_pointer_pos())
            .flatten();
        if !can_enlarge {
            if self
                .click
                .as_ref()
                .is_some_and(|click| click.pane == response.id)
            {
                self.click = None;
            }
            return PaneClicks {
                points: [current, None],
                enlarge: false,
            };
        }
        let time = response.ctx.input(|input| input.time);
        let (delay, distance) = response.ctx.options(|options| {
            let input = options.input_options;
            (input.max_double_click_delay, input.max_click_dist)
        });
        let previous = self
            .click
            .as_ref()
            .filter(|click| click.pane == response.id);
        if let Some(point) = current {
            // egui counts successive clicks by time alone. Measurement points may be
            // placed quickly, so a double click must also be on the same spot.
            if previous.is_some_and(|click| {
                time - click.time < delay && point.distance(click.point) <= distance
            }) {
                self.click = None;
                return PaneClicks {
                    enlarge: true,
                    ..Default::default()
                };
            }
            let earlier = previous
                .filter(|click| click.deferred)
                .map(|click| click.point);
            self.click = Some(PaneClick {
                pane: response.id,
                point,
                time,
                deferred: defer,
            });
            if defer {
                response
                    .ctx
                    .request_repaint_after(Duration::from_secs_f64(delay));
            }
            return PaneClicks {
                points: [earlier, (!defer).then_some(point)],
                enlarge: false,
            };
        }
        if let Some(click) = previous.filter(|click| click.deferred) {
            let remaining = delay - (time - click.time);
            if remaining <= 0.0 {
                let point = click.point;
                self.click = None;
                return PaneClicks {
                    points: [Some(point), None],
                    enlarge: false,
                };
            }
            response
                .ctx
                .request_repaint_after(Duration::from_secs_f64(remaining));
        }
        PaneClicks::default()
    }

    fn add_volume_point(&mut self, series: &SeriesKey, point: Vec3, approximate: bool) {
        if let Some((key, anchor, previous_approximate)) = self.volume_anchor.take()
            && key == *series
            && previous_approximate == approximate
            && anchor.distance_squared(point) > 1.0e-6
        {
            self.volume_rulers
                .entry(key)
                .or_default()
                .push(VolumeRuler {
                    points: [anchor, point],
                    approximate,
                    label_offset: measure::LABEL_OFFSET,
                });
        } else {
            self.volume_anchor = Some((series.clone(), point, approximate));
        }
    }

    fn has_volume_ruler(&self, series: &SeriesKey) -> bool {
        self.volume_rulers
            .get(series)
            .is_some_and(|marks| !marks.is_empty())
    }

    fn remove_volume_ruler(&mut self, series: &SeriesKey) {
        if let Some(marks) = self.volume_rulers.get_mut(series) {
            marks.pop();
        }
    }

    fn paint_volume_ruler(
        &mut self,
        series: &SeriesKey,
        ui: &Ui,
        pane: Id,
        painter: &Painter,
        view: &RulerView,
    ) {
        let point = |position| {
            painter.circle_filled(position, 4.0, ACCENT);
            painter.circle_stroke(position, 4.0, Stroke::new(1.0_f32, CANVAS));
        };
        if let Some((key, start, _)) = &self.volume_anchor
            && key == series
        {
            point(view.project(*start));
        }
        if let Some(marks) = self.volume_rulers.get_mut(series) {
            for (index, mark) in marks.iter_mut().enumerate() {
                let [a, b] = mark.points.map(|position| view.project(position));
                painter.line_segment([a, b], Stroke::new(4.0_f32, CANVAS));
                painter.line_segment([a, b], Stroke::new(2.0_f32, ACCENT));
                point(a);
                point(b);
                let measured = mark.points[0].distance(mark.points[1]);
                let prefix = if mark.approximate { "≈ " } else { "" };
                let label =
                    localized_format!("{prefix}{measured:.2} мм", "{prefix}{measured:.2} mm");
                if let Some(hit) = measure::paint_label(
                    Some(ui),
                    painter,
                    pane.with((series, index)),
                    a.lerp(b, 0.5),
                    &label,
                    &mut mark.label_offset,
                    ACCENT,
                ) {
                    self.label_regions.push((hit, ui.layer_id()));
                }
            }
        }
    }

    fn slice_menu(
        &mut self,
        response: &Response,
        series: &SeriesKey,
        slice: Slice,
        image: &measure::Image<'_>,
        clip: Rect,
        view: ImageView,
        original: Window,
        grayscale: bool,
        inverted: &mut bool,
        open_menu: bool,
        touch_origin: Option<Pos2>,
    ) -> (Option<Window>, Option<Plane>) {
        if !open_menu && touch_origin.is_none() && !response.context_menu_opened() {
            return (None, None);
        }
        let origin_key = response.id.with("annotation_origin");
        if touch_origin.is_some() || response.secondary_clicked() {
            response.ctx.data_mut(|data| {
                data.remove::<Pos2>(origin_key);
                if let Some(point) = touch_origin
                    .or_else(|| response.interact_pointer_pos())
                    .filter(|&p| clip.contains(p) && view.contains(p))
                {
                    data.insert_temp(origin_key, point);
                }
            });
        }
        let origin: Option<Pos2> = response.ctx.data(|data| data.get_temp(origin_key));
        let nearest = origin.and_then(|point| {
            self.annotations
                .get(series)?
                .iter()
                .enumerate()
                .filter(|(_, note)| self.editor.visible(series, note, slice))
                .map(|(index, note)| (index, measure::distance(&note.mark, view, point)))
                .filter(|&(_, distance)| distance <= 16.0)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(index, _)| index)
        });
        let mut window = None;
        let mut projection = None;
        view_menu(response, touch_origin).show(|ui| {
            if grayscale { invert_button(ui, inverted); }
            ui.strong(tr("Аннотации", "Annotations"));
            if let Some(origin) = origin {
                let point = view.normalized(origin);
                if ui.button(tr("Добавить текст…", "Add text…")).clicked() {
                    self.cancel();
                    self.text_note = Some(TextNote {
                        series: series.clone(),
                        slice,
                        point,
                        value: String::new(),
                        focused: false,
                    });
                    ui.close();
                }
                if ui
                    .button(tr("Добавить стрелку", "Add arrow"))
                    .on_hover_text(tr(
                        "Щёлкните по срезу, чтобы указать наконечник",
                        "Click the slice to place the arrowhead",
                    ))
                    .clicked()
                {
                    self.cancel();
                    self.arrow = Some((series.clone(), slice, point));
                    ui.close();
                }
            }
            if let Some(i) = nearest {
                let n = &self.annotations[series][i];
                if matches!(n.mark, Mark::Length(..) | Mark::Angle(..) | Mark::Cobb(..)) {
                    let mut enabled = n.caliper;
                    let row = ui.checkbox(&mut enabled, tr("Сквозное измерение", "Caliper"));
                    let id = row.id.with("caliper-hover");
                    let now = ui.input(|i| i.time);
                    if row.hovered() {
                        let start = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || now));
                        if now - start >= 1.5 {
                            egui::Tooltip::for_widget(&row).show(|ui| {
                                ui.label(tr("Отображает измерение на параллельных срезах. Измерение остаётся плоскостным.",
                                    "Displays the measurement on parallel slices. The measurement remains planar."));
                            });
                        } else {
                            ui.ctx().request_repaint_after(Duration::from_secs_f64(1.5 - (now - start)));
                        }
                    } else {
                        ui.data_mut(|d| d.remove::<f64>(id));
                    }
                    if row.changed() {
                        self.checkpoint_from(series, n.slice, slice);
                        self.annotations.get_mut(series).unwrap()[i].caliper = enabled;
                        ui.close();
                    }
                }
            }
            if ui
                .add_enabled(
                    nearest.is_some(),
                    Button::new(tr("Удалить метку рядом", "Delete nearby annotation")),
                )
                .clicked()
                && let Some(index) = nearest
            {
                self.delete_mark(series,slice,index);
                ui.close();
            }
            if ui
                .add_enabled(
                    self.last(series, slice).is_some(),
                    Button::new(tr("Удалить последнюю метку", "Delete last annotation")),
                )
                .clicked()
            {
                self.remove(series, slice);
                ui.close();
            }
            ui.separator();
            ui.menu_button(tr("Проекция", "Projection"), |ui| {
                for plane in Plane::ALL {
                    if ui.button(plane.name()).clicked() {
                        projection = Some(plane);
                        ui.close();
                    }
                }
            });
            if grayscale {
                ui.menu_button(tr("Окно и уровень", "Window and level"), |ui| {
                    for (index, (label, preset)) in window_presets(original).into_iter().enumerate()
                    {
                        if (image.calibrated() || index == 8)
                            && ui.button(format!("{} · {label}", index + 1)).clicked()
                        {
                            window = Some(preset);
                            ui.close();
                        }
                    }
                });
            }
            if window.is_some() || projection.is_some() {
                ui.close();
            }
        });
        (window, projection)
    }

    fn text_modal(&mut self, ctx: &Context) {
        let Some(note) = &mut self.text_note else {
            return;
        };
        let dialog = viewer_modal("annotation-text-dialog")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                dialog_title(ui, tr("Текстовая метка", "Text annotation"), "");
                ui.add_space(9.0);
                let edit = ui.add_sized(
                    [ui.available_width(), 30.0],
                    TextEdit::singleline(&mut note.value)
                        .hint_text(tr("Текст метки", "Annotation text"))
                        .char_limit(160),
                );
                if !note.focused {
                    edit.request_focus();
                    note.focused = true;
                }
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let save = !note.value.trim().is_empty();
                let confirmed = ui
                    .add_enabled(save, Button::new(tr("Добавить", "Add")))
                    .clicked();
                save && (confirmed || enter)
            });
        if dialog.inner {
            let note = self.text_note.take().unwrap();
            let value = note.value.trim().to_owned();
            self.checkpoint(&note.series,note.slice);
            self.annotations
                .entry(note.series)
                .or_default()
                .push(Annotation {
                    caliper: false,
                    slice: note.slice,
                    mark: Mark::Text(note.point, value.clone()),
                    label: value,
                    detail: String::new(),
                    label_offset: measure::LABEL_OFFSET,
                });
        } else if dialog.should_close() {
            self.text_note = None;
        }
    }

    fn last(&self, series: &SeriesKey, slice: Slice) -> Option<&Annotation> {
        if let Some(i)=self.selected(series,slice) {return self.annotations.get(series)?.get(i)}
        self.annotations
            .get(series)?
            .iter()
            .rev()
            .find(|note| note.slice == slice)
    }

    fn remove(&mut self, series: &SeriesKey, slice: Slice) {
        if let Some(index) = self.selected(series,slice).or_else(||self.annotations.get(series)?.iter().rposition(|n|n.slice==slice)) {
            self.delete_mark(series,slice,index);
        }
    }

    fn interact(
        &mut self,
        series: &SeriesKey,
        slice: Slice,
        image: &measure::Image<'_>,
        response: Response,
        ui: &Ui,
        action: Gesture,
        clicks: [Option<Pos2>; 2],
        painter: &Painter,
        view: ImageView,
        touch_tool: Tool,
        touched: &[TouchGesture],
    ) {
        if self.edit(&response,series,slice,image,view) {
            self.paint_saved(series,slice,Some(ui),response.id,painter,view);
            return
        }
        let mut tool = if action.pressed {
            action.tool
        } else {
            self.angle
                .as_ref()
                .map_or(action.tool, |(_, _, tool, _)| *tool)
        };
        let visible = |point| painter.clip_rect().contains(point) && view.contains(point);
        let color = ACCENT;
        let hovered =
            response.hovered() && response.hover_pos().is_some_and(|point| visible(point));
        if hovered
            && matches!(
                tool,
                Tool::Length | Tool::Angle | Tool::Cobb | Tool::Ellipse | Tool::Outline | Tool::Hu
            )
        {
            response.ctx.set_cursor_icon(CursorIcon::Crosshair);
        }

        let pointer = action.button;
        let mut point = response.interact_pointer_pos();
        let mut origin = response
            .drag_started_by(pointer)
            .then(|| response.ctx.input(|i| i.pointer.press_origin()).or(point))
            .flatten();
        let mut points = if pointer == PointerButton::Primary {
            clicks
        } else {
            [point.filter(|_| response.clicked_by(pointer)), None]
        };
        let mut primary_points = clicks;
        let mut stopped = response.drag_stopped_by(pointer);
        if !touched.is_empty() {
            tool = touch_tool;
            point = None;
            origin = None;
            points = [None; 2];
            primary_points = [None; 2];
            stopped = false;
            for event in touched {
                match *event {
                    TouchGesture::Tap(pos) => {
                        point = Some(pos);
                        points[0] = Some(pos);
                        primary_points[0] = Some(pos);
                    }
                    TouchGesture::Drag {
                        origin: start,
                        to,
                        started,
                        ..
                    } => {
                        if started {
                            origin = Some(start);
                        }
                        point = Some(to);
                    }
                    TouchGesture::End { pos, cancelled } => {
                        if cancelled {
                            self.drawing = None;
                            origin = None;
                            point = None;
                        } else {
                            stopped = true;
                            point = Some(pos);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut marks = Vec::new();
        if let Some((key, owner, start)) = &self.arrow
            && key == series
            && *owner == slice
        {
            if let Some(point) = response.hover_pos().filter(|&point| visible(point)) {
                let end = view.normalized(point);
                measure::paint(painter, view, &Mark::Arrow(*start, end), color);
            }
            if let Some(point) = primary_points
                .into_iter()
                .flatten()
                .find(|&point| visible(point))
            {
                let end = view.normalized(point);
                if end.distance(*start) > 0.001 {
                    marks.push(Mark::Arrow(*start, end));
                    self.arrow = None;
                }
            }
        } else if matches!(tool, Tool::Angle | Tool::Cobb) {
            for point in points.into_iter().flatten().filter(|&point| visible(point)) {
                if self.angle.as_ref().is_none_or(|(key, owner, previous, _)| {
                    key != series || *owner != slice || *previous != tool
                }) {
                    self.angle = Some((series.clone(), slice, tool, Vec::with_capacity(4)));
                }
                let (_, _, _, points) = self.angle.as_mut().unwrap();
                let point = view.normalized(point);
                let starts_second_line = tool == Tool::Cobb && points.len() == 2;
                if starts_second_line
                    || points
                        .last()
                        .is_none_or(|previous| previous.distance(point) > 0.001)
                {
                    points.push(point);
                }
                let mark = match (tool, points.as_slice()) {
                    (Tool::Angle, [a, v, b]) => Some(Mark::Angle(*a, *v, *b)),
                    (Tool::Cobb, [a, b, c, d]) => Some(Mark::Cobb([*a, *b, *c, *d])),
                    _ => None,
                };
                if let Some(mark) = mark {
                    marks.push(mark);
                    self.angle = None;
                }
            }
            if let Some((key, owner, previous, points)) = &self.angle
                && key == series
                && *owner == slice
            {
                let cursor = response
                    .hover_pos()
                    .filter(|&point| visible(point))
                    .map(|point| view.normalized(point));
                let preview = match (*previous, points.as_slice()) {
                    (_, [a]) => Mark::Length(*a, cursor.unwrap_or(*a)),
                    (Tool::Angle, [a, v]) => Mark::Angle(*a, *v, cursor.unwrap_or(*v)),
                    (Tool::Cobb, [a, b]) => Mark::Length(*a, *b),
                    (Tool::Cobb, [a, b, c]) => Mark::Cobb([*a, *b, *c, cursor.unwrap_or(*c)]),
                    _ => unreachable!(),
                };
                measure::paint(painter, view, &preview, color);
            }
        } else if tool == Tool::Hu {
            marks.extend(
                points
                    .into_iter()
                    .flatten()
                    .filter(|&point| visible(point))
                    .map(|point| Mark::Point(view.normalized(point))),
            );
        } else if matches!(tool, Tool::Length | Tool::Ellipse | Tool::Outline) {
            if let Some(start) = origin.filter(|point| visible(*point)) {
                self.drawing = Some((series.clone(), Drawing::new(slice, view.normalized(start))));
            }
            if let Some((key, drawing)) = &mut self.drawing
                && key == series
                && drawing.slice == slice
            {
                if let Some(point) = point {
                    drawing.update(tool, view.normalized(point), view);
                }
                if stopped {
                    marks.extend(drawing.mark(tool));
                    self.drawing = None;
                } else if let Some(mark) = drawing.mark(tool) {
                    measure::paint(painter, view, &mark, color);
                }
            }
        }
        for mark in marks {
            if let Some(note) = Annotation::new(slice, mark, image) {
                self.checkpoint(series,slice);
                self.annotations
                    .entry(series.clone())
                    .or_default()
                    .push(note);
            } else {
                response
                    .ctx
                    .output_mut(|out| out.cursor_icon = CursorIcon::NotAllowed);
            }
        }
        self.paint_saved(series, slice, Some(ui), response.id, painter, view);
    }

    fn paint_saved(
        &mut self,
        series: &SeriesKey,
        slice: Slice,
        ui: Option<&Ui>,
        pane: Id,
        painter: &Painter,
        view: ImageView,
    ) {
        let selected=self.selected(series,slice);
        if let Some(notes) = self.annotations.get_mut(series) {
            for (index, note) in notes.iter_mut().enumerate() {
                if !self.editor.visible(series, note, slice) {
                    continue;
                }
                let active = selected == Some(index);
                let anchor = measure::paint(
                    painter,
                    view,
                    &note.mark,
                    if active {
                        Color32::GOLD
                    } else if note.caliper {
                        Color32::LIGHT_GREEN
                    } else {
                        ACCENT
                    },
                );
                if active {
                    for p in note.mark.points() {
                        painter.circle_filled(view.to_screen(p),4.0,Color32::GOLD);
                        painter.circle_stroke(view.to_screen(p),4.0,Stroke::new(1.0_f32,CANVAS));
                    }
                }
                let previous_offset = note.label_offset;
                if let Some(hit) = measure::paint_label(
                    ui,
                    painter,
                    pane.with((series, index)),
                    anchor,
                    &if note.caliper {
                        format!("Caliper · {}", note.label)
                    } else {
                        note.label.clone()
                    },
                    &mut note.label_offset,
                    ACCENT,
                ) && let Some(ui) = ui
                {
                    self.label_regions.push((hit, ui.layer_id()));
                }
                if previous_offset!=note.label_offset {self.editor.dirty.insert(series.clone());}
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportSource {
    Files,
    Folder,
    Zip,
    Mask,
    VaultFolder,
    CatalogFolder,
    ExportFolder,
    VaultFile,
    #[cfg(not(target_os = "android"))]
    ThemeFile,
    #[cfg(not(target_os = "android"))]
    ThemeExportFolder,
}

impl ImportSource {
    fn label(self) -> &'static str {
        match self {
            Self::Files => tr("DICOM-файлы", "DICOM files"),
            Self::Folder => tr("Папка с исследованием", "Study folder"),
            Self::Zip => tr("ZIP-архивы", "ZIP archives"),
            Self::Mask => tr("Маска NIfTI (.nii)", "NIfTI mask (.nii)"),
            Self::VaultFolder => tr("Папка хранилища", "Vault folder"),
            Self::VaultFile => tr("Контейнер Voxel Vault", "Voxel Vault container"),
            Self::CatalogFolder => tr("Папка исследований", "Study folder"),
            #[cfg(not(target_os = "android"))]
            Self::ThemeFile => tr("Импортировать тему", "Import theme"),
            #[cfg(not(target_os = "android"))]
            Self::ThemeExportFolder => tr("Папка экспорта темы", "Theme export folder"),
            Self::ExportFolder => tr("Папка назначения", "Destination folder"),
        }
    }

    fn directory(self) -> bool {
        #[cfg(not(target_os = "android"))]
        if self == Self::ThemeExportFolder {
            return true;
        }
        matches!(
            self,
            Self::Folder | Self::VaultFolder | Self::CatalogFolder | Self::ExportFolder
        )
    }

    fn dedicated(self) -> bool {
        #[cfg(not(target_os = "android"))]
        if matches!(self, Self::ThemeFile | Self::ThemeExportFolder) {
            return true;
        }
        matches!(
            self,
            Self::VaultFolder | Self::CatalogFolder | Self::VaultFile | Self::ExportFolder
        )
    }

    fn accepts(self, path: &std::path::Path, directory: bool) -> bool {
        match self {
            Self::Files => !directory,
            Self::Folder | Self::VaultFolder | Self::CatalogFolder | Self::ExportFolder => {
                directory
            }
            Self::Zip => !directory && dicom::is_zip(path),
            Self::VaultFile => {
                !directory
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("vxl"))
            }
            #[cfg(not(target_os = "android"))]
            Self::ThemeFile => {
                !directory
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
            }
            #[cfg(not(target_os = "android"))]
            Self::ThemeExportFolder => directory,
            Self::Mask => {
                !directory
                    && path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("nii"))
            }
        }
    }
}

struct FilePicker {
    directory: PathBuf,
    entries: Vec<(PathBuf, bool)>,
    disks: Vec<Disk>,
    selected: BTreeSet<PathBuf>,
    input: String,
    error: String,
    source: ImportSource,
}

impl FilePicker {
    fn new(last: Option<PathBuf>, source: ImportSource) -> Self {
        let directory = last
            .or_else(Self::home)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let mut picker = Self {
            directory: PathBuf::new(),
            entries: Vec::new(),
            disks: disks::local_disks(),
            selected: BTreeSet::new(),
            input: String::new(),
            error: String::new(),
            source,
        };
        picker.navigate(directory);
        picker
    }

    fn home() -> Option<PathBuf> {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
    }

    fn navigate(&mut self, directory: PathBuf) {
        match std::fs::read_dir(&directory) {
            Ok(entries) => {
                self.entries = entries
                    .filter_map(|entry| {
                        let entry = entry.ok()?;
                        let path = entry.path();
                        let directory = entry.file_type().ok()?.is_dir();
                        let name = entry.file_name();
                        if name.to_string_lossy().starts_with('.') {
                            return None;
                        }
                        (directory || self.source.accepts(&path, false))
                            .then_some((path, directory))
                    })
                    .collect();
                self.entries.sort_by(|(a, folder_a), (b, folder_b)| {
                    folder_b.cmp(folder_a).then_with(|| a.cmp(b))
                });
                self.input = directory.to_string_lossy().into_owned();
                self.directory = directory;
                self.selected.clear();
                self.error.clear();
            }
            Err(error) => {
                self.error = localized_format!(
                    "Не удалось открыть папку · {error}",
                    "Could not open the folder · {error}"
                )
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui) -> Option<Vec<PathBuf>> {
        ui.set_width(820.0);
        if self.source.dedicated() {
            dialog_title(ui, self.source.label(), "");
        } else if self.source == ImportSource::Mask {
            dialog_title(
                ui,
                tr("Открыть маску сегментации", "Open segmentation mask"),
                "NIfTI",
            );
        } else {
            dialog_title(ui, tr("Импорт исследований", "Import studies"), "DICOM");
        }
        ui.add_space(8.0);
        ui.separator();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                vec2(190.0, 345.0),
                egui::Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(190.0);
                    ui.label(RichText::new(tr("Источник", "Source")).size(15.0).strong());
                    ui.add_space(6.0);
                    let source = self.source;
                    let sources: &[_] = if source == ImportSource::Mask || source.dedicated() {
                        std::slice::from_ref(&source)
                    } else {
                        &[ImportSource::Files, ImportSource::Folder, ImportSource::Zip]
                    };
                    for &source in sources {
                        if selector(ui, source.label(), source == self.source, 190.0).clicked()
                            && source != self.source
                        {
                            self.source = source;
                            self.navigate(self.directory.clone());
                        }
                    }
                    ui.add_space(8.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(tr("Локальные диски", "Local drives")).strong());
                        if ui.small_button(tr("Обновить", "Refresh")).clicked() {
                            self.disks = disks::local_disks();
                        }
                    });
                    let label = self
                        .disks
                        .iter()
                        .filter(|disk| self.directory.starts_with(&disk.path))
                        .max_by_key(|disk| disk.path.components().count())
                        .map_or(tr("Выбрать диск", "Select drive"), |disk| {
                            disk.label.as_str()
                        });
                    let mut selected = None;
                    ComboBox::from_id_salt("import_disk")
                        .width(174.0)
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            if self.disks.is_empty() {
                                ui.label(tr(
                                    "Локальные диски недоступны",
                                    "No local drives available",
                                ));
                            }
                            for disk in &self.disks {
                                if ui
                                    .selectable_label(self.directory == disk.path, &disk.label)
                                    .clicked()
                                {
                                    selected = Some(disk.path.clone());
                                }
                            }
                        });
                    if let Some(path) = selected {
                        self.navigate(path);
                    }
                    ui.add_space(5.0);
                    if ui.button(tr("Домашняя папка", "Home folder")).clicked()
                        && let Some(home) = Self::home()
                    {
                        self.navigate(home);
                    }
                    if ui.button(tr("Рабочая папка", "Working folder")).clicked()
                        && let Ok(path) = std::env::current_dir()
                    {
                        self.navigate(path);
                    }
                },
            );
            side_divider(ui, 330.0);
            ui.vertical(|ui| self.browser(ui)).inner
        })
        .inner
    }

    fn browser(&mut self, ui: &mut Ui) -> Option<Vec<PathBuf>> {
        let colors = theme::chrome(ui.ctx());
        ui.set_width(606.0);
        ui.label(RichText::new(self.source.label()).size(15.0).strong());
        let mut go = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.directory.parent().is_some(),
                    Button::new(tr("Вверх", "Up")),
                )
                .clicked()
                && let Some(parent) = self.directory.parent()
            {
                self.navigate(parent.to_path_buf());
            }
            let field = ui.add_sized(
                [(ui.available_width() - 82.0).max(100.0), 30.0],
                TextEdit::singleline(&mut self.input)
                    .hint_text(tr("Путь к файлу или папке", "Path to a file or folder")),
            );
            if field.changed() {
                self.error.clear();
            }
            go = ui.button(tr("Перейти", "Go")).clicked()
                || (field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
        });
        if go {
            let input = PathBuf::from(self.input.trim().trim_matches('"'));
            let path = if input.is_absolute() {
                input
            } else {
                self.directory.join(input)
            };
            if path.is_dir() {
                self.navigate(path);
            } else if path.is_file() && self.source.accepts(&path, false) {
                return Some(vec![path]);
            } else {
                self.error = tr(
                    "Проверьте путь и тип источника",
                    "Check the path and source type",
                )
                .into();
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(
                RichText::new(tr("Имя", "Name"))
                    .size(11.0)
                    .color(colors.text_secondary),
            );
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(9.0);
                ui.label(
                    RichText::new(tr("Тип", "Type"))
                        .size(11.0)
                        .color(colors.text_secondary),
                );
            });
        });
        let mut navigate = None;
        let mut open = None;
        let row_height = touch_target_height(ui, 28.0);
        ScrollArea::vertical()
            .id_salt((&self.directory, self.source.label()))
            .auto_shrink([false, false])
            .max_height(234.0)
            .show_rows(ui, row_height, self.entries.len(), |ui, rows| {
                for (path, directory) in &self.entries[rows] {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let kind = if *directory {
                        tr("Папка", "Folder")
                    } else if dicom::is_zip(path) {
                        "ZIP"
                    } else {
                        tr("Файл", "File")
                    };
                    let row = browser_row(ui, &name, kind, self.selected.contains(path));
                    if row.double_clicked() {
                        if *directory {
                            navigate = Some(path.clone());
                        } else {
                            open = Some(vec![path.clone()]);
                        }
                    } else if row.clicked() {
                        if *directory
                            || self.source == ImportSource::Mask
                            || self.source.dedicated()
                            || !ui.input(|i| i.modifiers.ctrl || i.modifiers.command)
                        {
                            self.selected.clear();
                        }
                        if !self.selected.remove(path) {
                            self.selected.insert(path.clone());
                        }
                    }
                }
            });
        if let Some(directory) = navigate {
            self.navigate(directory);
        }
        if open.is_some() {
            return open;
        }
        ui.separator();
        if !self.error.is_empty() {
            ui.colored_label(colors.error, &self.error);
        }
        let selection = if self.source.directory() && self.selected.is_empty() {
            vec![self.directory.clone()]
        } else {
            self.selected
                .iter()
                .filter(|path| self.source.accepts(path, path.is_dir()))
                .cloned()
                .collect()
        };
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !selection.is_empty(),
                    Button::new(if self.source.dedicated() {
                        tr("Выбрать", "Select")
                    } else if self.source == ImportSource::Folder {
                        tr("Импортировать папку", "Import folder")
                    } else {
                        tr("Импортировать выбранное", "Import selection")
                    }),
                )
                .clicked()
            {
                open = Some(selection);
            }
            ui.small(match self.source {
                ImportSource::Folder => tr(
                    "Поиск DICOM во всех подпапках",
                    "Search for DICOM in all subfolders",
                ),
                ImportSource::Zip => tr(
                    "ZIP читается без распаковки на диск",
                    "Read ZIP without extracting it to disk",
                ),
                ImportSource::Mask => tr(
                    "Маска на сетке текущей серии",
                    "Mask on the selected series grid",
                ),
                ImportSource::Files => tr(
                    "Ctrl + щелчок · несколько файлов",
                    "Ctrl + click · select multiple files",
                ),
                ImportSource::VaultFolder
                | ImportSource::CatalogFolder
                | ImportSource::ExportFolder
                | ImportSource::VaultFile => "",
                #[cfg(not(target_os = "android"))]
                ImportSource::ThemeFile | ImportSource::ThemeExportFolder => "",
            });
        });
        open
    }
}

fn side_divider(ui: &mut Ui, height: f32) {
    let colors = theme::chrome(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(7.0, height), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        response.rect.y_range(),
        Stroke::new(colors.border_width, colors.separator),
    );
}

fn browser_row(ui: &mut Ui, name: &str, kind: &str, selected: bool) -> Response {
    let colors = theme::chrome(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), touch_target_height(ui, 28.0)),
        Sense::click(),
    );
    let painter = ui.painter();
    if selected || response.hovered() {
        painter.rect_filled(
            rect,
            colors.rounding,
            if selected {
                colors.selection
            } else {
                colors.surface_alt
            },
        );
    }
    let foreground = if selected {
        colors.selection_text
    } else {
        colors.text
    };
    let secondary = if selected {
        theme::readable_on(colors.text_secondary, colors.selection)
    } else {
        colors.text_secondary
    };
    let name_area = Rect::from_min_max(rect.min + vec2(7.0, 0.0), rect.max - vec2(63.0, 0.0));
    painter.with_clip_rect(name_area).text(
        name_area.left_center(),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(13.0),
        foreground,
    );
    painter.text(
        rect.right_center() - vec2(8.0, 0.0),
        Align2::RIGHT_CENTER,
        kind,
        FontId::proportional(11.0),
        secondary,
    );
    response.on_hover_text(name)
}

fn viewer_modal(name: &'static str) -> Modal {
    let id = Id::new(name);
    // Show the whole dialog at full opacity on the first visible pass.
    Modal::new(id).area(Modal::default_area(id).fade_in(false))
}

fn modal_frame(ctx: &Context) -> Frame {
    let colors = theme::chrome(ctx);
    Frame::new()
        .fill(colors.surface)
        .corner_radius(colors.rounding)
        .inner_margin(Margin::same(21))
        .stroke(Stroke::new(colors.border_width, colors.border))
}

fn dialog_title(ui: &mut Ui, title: &str, detail: &str) {
    let colors = theme::chrome(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(20.0).strong());
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("×").size(24.0).color(colors.text))
                        .min_size(vec2(40.0, 34.0)),
                )
                .on_hover_text(tr("Закрыть", "Close"))
                .clicked()
            {
                ui.close();
            }
            if !detail.is_empty() {
                pill(
                    ui,
                    detail,
                    theme::readable_on(colors.accent, colors.selection),
                    colors.selection,
                );
            }
        });
    });
}

fn labeled_value(ui: &mut Ui, label: &str, value: &str) {
    let colors = theme::chrome(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(colors.text_secondary));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(value)
                    .size(12.0)
                    .monospace()
                    .color(colors.text),
            );
        });
    });
}

fn selector(ui: &mut Ui, text: &str, selected: bool, width: f32) -> Response {
    let colors = theme::chrome(ui.ctx());
    let font = FontId::proportional(12.0);
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, touch_target_height(ui, 29.0)), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::SelectableLabel, ui.is_enabled(), selected, text)
    });
    let fill = if selected {
        colors.selection
    } else if response.hovered() {
        colors.surface_alt
    } else {
        colors.background
    };
    let stroke = if selected {
        colors.accent
    } else {
        colors.border
    };
    let color = if selected && ui.is_enabled() {
        colors.selection_text
    } else if ui.is_enabled() {
        colors.text
    } else {
        colors.text_disabled
    };
    ui.painter().rect(
        rect,
        colors.rounding,
        fill,
        Stroke::new(colors.border_width, stroke),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font, color);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn touch_target_height(ui: &Ui, compact: f32) -> f32 {
    let height = ui.spacing().interact_size.y;
    if height >= 42.0 { height } else { compact }
}

fn action(ui: &mut Ui, label: &str, kind: Option<Icon>, primary: bool) -> Response {
    let colors = theme::chrome(ui.ctx());
    let font = FontId::proportional(13.0);
    let text_width = ui
        .painter()
        .layout_no_wrap(label.into(), font.clone(), colors.text)
        .size()
        .x;
    let inset = if kind.is_some() { 40.0 } else { 22.0 };
    let (rect, response) = ui.allocate_exact_size(
        vec2(text_width + inset, touch_target_height(ui, 28.0)),
        Sense::click(),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    let fill = if primary && ui.is_enabled() {
        if response.hovered() {
            colors.accent_hover
        } else {
            colors.accent
        }
    } else if response.hovered() {
        colors.surface_alt
    } else {
        colors.surface
    };
    let text = if primary && ui.is_enabled() {
        colors.accent_foreground(fill)
    } else if ui.is_enabled() {
        colors.text
    } else {
        colors.text_disabled
    };
    let stroke = if primary && ui.is_enabled() {
        fill
    } else {
        colors.border
    };
    let p = ui.painter();
    p.rect(
        rect,
        colors.rounding,
        fill,
        Stroke::new(colors.border_width, stroke),
        StrokeKind::Inside,
    );
    if let Some(icon_type) = kind {
        icon(
            p,
            pos2(rect.left() + 17.0, rect.center().y),
            icon_type,
            text,
        );
    }
    let x = if kind.is_some() {
        rect.left() + 31.0
    } else {
        rect.left() + 11.0
    };
    p.text(
        pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        text,
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

#[derive(Clone, Copy)]
enum Icon {
    Layers,
    Folder,
    Network,
}

fn icon(painter: &Painter, center: Pos2, icon: Icon, color: Color32) {
    let line = |points: &[(f32, f32)]| {
        let pos = points
            .iter()
            .map(|&(x, y)| center + vec2(x, y))
            .collect::<Vec<_>>();
        painter.add(Shape::line(pos, Stroke::new(1.5_f32, color)));
    };
    match icon {
        Icon::Layers => {
            line(&[
                (-11.0, -3.0),
                (0.0, -9.0),
                (11.0, -3.0),
                (0.0, 3.0),
                (-11.0, -3.0),
            ]);
            line(&[(-11.0, 1.0), (0.0, 7.0), (11.0, 1.0)]);
            line(&[(-11.0, 5.0), (0.0, 11.0), (11.0, 5.0)]);
        }
        Icon::Folder => line(&[
            (-7.0, -5.0),
            (-2.0, -5.0),
            (0.0, -3.0),
            (7.0, -3.0),
            (6.0, 5.0),
            (-7.0, 5.0),
            (-7.0, -5.0),
        ]),
        Icon::Network => {
            line(&[(-6.0, 4.0), (0.0, -5.0), (6.0, 4.0)]);
            line(&[(-6.0, 4.0), (6.0, 4.0)]);
            for (x, y) in [(-6.0, 4.0), (0.0, -5.0), (6.0, 4.0)] {
                painter.circle_filled(center + vec2(x, y), 2.5, color);
            }
        }
    }
}

fn pill(ui: &mut Ui, text: &str, color: Color32, fill: Color32) {
    let radius = theme::chrome(ui.ctx()).rounding;
    Frame::new()
        .fill(fill)
        .corner_radius(radius)
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(color));
        });
}

fn plane_labels(right: Vec3, down: Vec3, angle: f32) -> [String; 4] {
    // Resolve the screen axes in the original LPS plane using the inverse rotation.
    let (sn, cs) = angle.sin_cos();
    let x = cs * right - sn * down;
    let y = sn * right + cs * down;
    [-x, x, -y, y].map(orientation_label)
}

fn radiograph(modality: &str) -> bool {
    ["DX", "CR", "MG", "DR"].iter().any(|m| modality.trim().eq_ignore_ascii_case(m))
}

fn invert_button(ui: &mut Ui, inverted: &mut bool) {
    let colors = theme::chrome(ui.ctx());
    let (fill, text) = if *inverted {
        (colors.accent, colors.accent_foreground(colors.accent))
    } else {
        (colors.surface_alt, theme::readable_on(colors.text, colors.surface_alt))
    };
    let label = RichText::new(tr("Инверсия", "Invert")).color(text);
    let button = Button::selectable(*inverted, label)
        .frame_when_inactive(true)
        .fill(fill)
        .stroke(Stroke::new(1.0, if *inverted { text } else { colors.accent }));
    if ui.add(button)
        .on_hover_text(tr("Негатив / Позитив только для этого изображения (I)",
                          "Negative / Positive in this pane only (I)")).clicked() {
        *inverted = !*inverted;
        ui.ctx().request_repaint();
    }
}

fn series_card_details(modality: &str, frames: usize, slot: Option<usize>) -> String {
    let mut details = localized_format!(
        "{modality} · {frames} кадр.",
        "{modality} · {frames} frames"
    );
    if let Some(slot) = slot {
        details.push_str(&localized_format!(" · Окно {}", " · Pane {}", slot + 1));
    }
    details
}

fn series_card(ui: &mut Ui, title: &str, details: &str, active: bool, can_drag: bool) -> Response {
    let colors = theme::chrome(ui.ctx());
    let sense = if can_drag {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), sense);
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::SelectableLabel, ui.is_enabled(), active, title)
    });
    let fill = if active || response.hovered() {
        colors.surface_alt
    } else {
        colors.surface
    };
    paint_series_card(ui.painter(), rect, title, details, active, fill, colors);
    if can_drag {
        response
            .on_hover_text(localized_format!(
                "{title}\nНажмите, чтобы открыть, или перетащите в сетку",
                "{title}\nClick to open or drag into the grid",
            ))
            .on_hover_cursor(CursorIcon::Grab)
    } else {
        response.on_hover_text(title)
    }
}

fn paint_series_card(
    painter: &Painter,
    rect: Rect,
    title: &str,
    details: &str,
    active: bool,
    fill: Color32,
    colors: theme::Palette,
) {
    painter.rect(
        rect,
        colors.rounding,
        fill,
        Stroke::new(
            colors.border_width,
            if active { colors.accent } else { colors.border },
        ),
        StrokeKind::Inside,
    );
    let offset = rect.left_top() + vec2(6.0, 3.0);
    let label_bounds = Rect::from_min_max(offset, rect.right_bottom() - vec2(5.0, 3.0));
    let text = painter.with_clip_rect(label_bounds);
    text.text(
        offset,
        Align2::LEFT_TOP,
        title,
        FontId::proportional(12.0),
        colors.text,
    );
    text.text(
        offset + vec2(0.0, 15.0),
        Align2::LEFT_TOP,
        details,
        FontId::proportional(10.0),
        if active {
            colors.accent
        } else {
            colors.text_secondary
        },
    );
}

fn pane(
    ui: &Ui,
    rect: Rect,
    active: bool,
    title: &str,
    color: Color32,
    badge: Option<&str>,
) -> Painter {
    let colors = theme::chrome(ui.ctx());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect(
        rect,
        8.0,
        CANVAS,
        Stroke::new(1.0_f32, if active { colors.accent } else { colors.border }),
        StrokeKind::Inside,
    );
    let y = rect.top() + 17.0;
    painter.circle_filled(pos2(rect.left() + 14.0, y), 3.0, color);
    let title_clip = Rect::from_min_max(
        rect.min,
        pos2(
            rect.right() - if badge.is_some() { 46.0 } else { 8.0 },
            rect.bottom(),
        ),
    );
    painter.with_clip_rect(title_clip).text(
        pos2(rect.left() + 25.0, y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        TEXT,
    );
    painter.line_segment(
        [
            pos2(rect.left() + 10.0, rect.top() + 34.0),
            pos2(rect.right() - 10.0, rect.top() + 34.0),
        ],
        Stroke::new(1.0_f32, Color32::from_rgb(23, 34, 46)),
    );
    if let Some(badge) = badge {
        let position = pos2(rect.right() - 26.0, y);
        let bounds = Rect::from_center_size(position, vec2(32.0, 18.0));
        painter.rect_filled(bounds, 4.0, SURFACE);
        painter.text(
            position,
            Align2::CENTER_CENTER,
            badge,
            FontId::monospace(10.0),
            color,
        );
    }
    painter
}

struct ViewOverlay<'a> {
    series: &'a Series,
    frame: &'a dicom::Frame,
    position: String,
    window: Option<Window>,
    slab: f32,
    show_acquired_thickness: bool,
    zoom: f32,
    measurement: Option<&'a Annotation>,
    extra: Option<String>,
}

fn paint_view_overlay(painter: &Painter, canvas: Rect, info: ViewOverlay<'_>) {
    let body = content(canvas).shrink(3.0);
    if body.width() < 120.0 || body.height() < 56.0 {
        return;
    }
    let patient = &info.series.patient;
    let identity = [
        patient.id.as_ref().map(|id| format!("ID {id}")),
        patient.born.clone(),
        patient.sex_label().map(str::to_owned),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let facility = [
        patient.institution.as_deref(),
        patient.department.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let date = info
        .series
        .recorded
        .as_ref()
        .map(|recorded| {
            let date = dicom::readable_date(&recorded.date);
            recorded
                .readable_time()
                .map_or(date.clone(), |time| format!("{date} · {time}"))
        })
        .or_else(|| patient.study_date.clone());
    let patient_lines = [
        patient.name.as_deref().unwrap_or(""),
        &identity,
        &facility,
        patient.address.as_deref().unwrap_or(""),
        date.as_deref().unwrap_or(""),
    ];
    let [width, height] = info.frame.dimensions;
    let matrix = format!("{} · {width} × {height}", info.series.modality);
    let spacing = info
        .frame
        .spacing
        .map(|[x, y]| localized_format!("Шаг {x:.2} × {y:.2} мм", "Spacing {x:.2} × {y:.2} mm"));
    let window = info
        .window
        .map(|window| format!("W {:.0} · L {:.0}", window.width, window.center));
    let slab = if info.slab > 0.0 {
        Some(localized_format!(
            "Толщина {:.1} мм · среднее",
            "Slab {:.1} mm · average",
            info.slab
        ))
    } else {
        info.frame
            .thickness
            .filter(|_| info.show_acquired_thickness)
            .map(|native| {
                localized_format!(
                    "Исходная толщина {native:.2} мм",
                    "Acquired thickness {native:.2} mm"
                )
            })
    };
    let scale = format!("{:.0} %", info.zoom * 100.0);
    let series_lines = [
        info.series.title_label(),
        &matrix,
        spacing.as_deref().unwrap_or(""),
        &info.position,
    ];
    let view_lines = [
        window.as_deref().unwrap_or(""),
        slab.as_deref().unwrap_or(""),
        info.extra.as_deref().unwrap_or(""),
        &scale,
    ];
    paint_corner(painter, body, Align2::LEFT_TOP, &patient_lines, TEXT);
    paint_corner(painter, body, Align2::RIGHT_TOP, &series_lines, TEXT);
    paint_corner(painter, body, Align2::LEFT_BOTTOM, &view_lines, MUTED);
    if let Some(note) = info.measurement {
        paint_corner(
            painter,
            body,
            Align2::RIGHT_BOTTOM,
            &[&note.label, &note.detail],
            ACCENT,
        );
    }
}

fn paint_corner(painter: &Painter, body: Rect, align: Align2, lines: &[&str], color: Color32) {
    let max_width = body.width() * 0.46;
    let max_lines = ((body.height() * 0.45 - 8.0) / 13.0).max(1.0) as usize;
    let galleys: Vec<_> = lines
        .iter()
        .flat_map(|line| line.lines())
        .filter(|line| !line.is_empty())
        .take(max_lines)
        .map(|line| painter.layout_no_wrap(line.into(), FontId::proportional(10.5), color))
        .collect();
    if galleys.is_empty() {
        return;
    }
    let width = galleys
        .iter()
        .map(|galley| galley.size().x)
        .fold(0.0_f32, f32::max)
        .min(max_width - 8.0);
    let rect = align.anchor_size(
        align.pos_in_rect(&body),
        vec2(width + 8.0, galleys.len() as f32 * 13.0 + 6.0),
    );
    let painter = painter.with_clip_rect(rect);
    for (i, galley) in galleys.into_iter().enumerate() {
        let x = if align.x() == Align::Max {
            rect.right() - 4.0 - galley.size().x.min(width)
        } else {
            rect.left() + 4.0
        };
        let position = pos2(x, rect.top() + 3.0 + i as f32 * 13.0);
        for offset in [
            vec2(-1.0, 0.0),
            vec2(1.0, 0.0),
            vec2(0.0, -1.0),
            vec2(0.0, 1.0),
        ] {
            painter.galley_with_override_text_color(
                position + offset,
                galley.clone(),
                Color32::BLACK,
            );
        }
        painter.galley(position, galley, color);
    }
}

fn content(outer: Rect) -> Rect {
    Rect::from_min_max(outer.min + vec2(10.0, 36.0), outer.max - vec2(10.0, 23.0))
}

fn image_area(outer: Rect, aspect: f32, zoom: f32) -> Rect {
    let rect = content(outer).shrink2(vec2(19.0, 12.0));
    let height = rect.height().min(rect.width() / aspect).max(1.0);
    Rect::from_center_size(rect.center(), vec2(height * aspect, height) * zoom)
}

fn slider_width(touch_ui: bool) -> f32 {
    if touch_ui { 53.0 } else { 31.0 }
}

fn right_frame_slider(
    ui: &mut Ui,
    canvas: Rect,
    width: f32,
    salt: impl std::hash::Hash,
    initial_frame: usize,
    count: usize,
) -> (usize, Response) {
    let mut frame = initial_frame;
    let id = ui.id().with(salt);
    let colors = theme::chrome(ui.ctx());
    let rect = Rect::from_min_max(
        pos2(canvas.right() + 5.0, canvas.top()),
        pos2(canvas.right() + width, canvas.bottom()),
    );
    let height = (rect.height() - 54.0).max(20.0);
    ui.painter()
        .rect_filled(rect, colors.rounding, colors.surface);
    #[cfg(not(target_os = "android"))]
    {
        // PointerGone drops egui's pending pointer target while it retains
        // dragged_id. Reuse the actual Slider response ID to restore the
        // target when coordinates return during that same primary drag.
        let ctx = ui.ctx();
        if let Some(widget) = ctx.data(|data| data.get_temp::<Id>(id))
            && ctx.is_being_dragged(widget)
            && ctx.input(|input| {
                input.focused
                    && input.pointer.primary_down()
                    && input.pointer.latest_pos().is_some()
            })
            && ctx.read_response(widget).is_some_and(|r| !r.is_pointer_button_down_on())
        {
            ctx.set_dragged_id(widget);
        }
    }
    let response = ui
        .scope_builder(
            UiBuilder::new()
                .id(id)
                .max_rect(rect.shrink2(vec2(2.0, 17.0)))
                .layout(egui::Layout::top_down(Align::Center)),
            |ui| {
                ui.spacing_mut().slider_width = height;
                ui.add(
                    Slider::new(&mut frame, 0..=count - 1)
                        .vertical()
                        .smart_aim(false)
                        .show_value(false),
                )
                .on_hover_text(localized_format!(
                    "Кадр {} из {count}",
                    "Frame {} of {count}",
                    frame + 1
                ))
            },
        )
        .inner;
    #[cfg(not(target_os = "android"))]
    ui.ctx().data_mut(|data| data.insert_temp(id, response.id));
    if !ui.input(|input| input.focused) {
        if ui.ctx().is_being_dragged(response.id) {
            ui.ctx().stop_dragging();
        }
        frame = initial_frame;
    }
    (frame, response)
}

fn touch_slider_id(response: &Response) -> Option<Id> {
    (response.dragged_by(PointerButton::Primary)
        && response.ctx.input(|input| input.focused && input.any_touches()))
        .then_some(response.id)
}

#[derive(Clone, Copy)]
struct ScreenDrag {
    origin: Pos2,
    from: Pos2,
    to: Pos2,
    started: bool,
}

impl ScreenDrag {
    fn mouse(response: &Response, action: Gesture) -> Option<Self> {
        let to = response.interact_pointer_pos()?;
        let from = to - response.drag_delta();
        response.dragged_by(action.button).then(|| Self {
            origin: response
                .ctx
                .input(|input| input.pointer.press_origin())
                .unwrap_or(from),
            from,
            to,
            started: response.drag_started_by(action.button),
        })
    }

    fn touch(event: TouchGesture) -> Option<Self> {
        match event {
            TouchGesture::Drag {
                origin,
                from,
                to,
                started,
            } => Some(Self {
                origin,
                from,
                to,
                started,
            }),
            _ => None,
        }
    }
}

fn precision_tool(tool: Tool) -> bool {
    matches!(
        tool,
        Tool::Length | Tool::Ellipse | Tool::Outline | Tool::Angle | Tool::Cobb | Tool::Hu
    )
}

fn touch_scroll(gestures: &[TouchGesture]) -> i32 {
    gestures
        .iter()
        .filter_map(|event| match event {
            TouchGesture::Scroll(steps) => Some(*steps),
            _ => None,
        })
        .sum()
}

fn touch_menu(gestures: &[TouchGesture]) -> Option<Pos2> {
    gestures.iter().find_map(|event| match event {
        TouchGesture::Menu(point) => Some(*point),
        _ => None,
    })
}

fn view_menu(response: &Response, touch: Option<Pos2>) -> Popup<'_> {
    let popup = Popup::context_menu(response);
    let anchor = response.id.with("touch-menu-anchor");
    if response.secondary_clicked() {
        response.ctx.data_mut(|data| data.remove::<Pos2>(anchor));
    }
    if let Some(point) = touch {
        response
            .ctx
            .data_mut(|data| data.insert_temp(anchor, point));
        popup
            .open_memory(Some(egui::SetOpenCommand::Bool(true)))
            .anchor(point)
    } else if let Some(point) = response.ctx.data(|data| data.get_temp::<Pos2>(anchor)) {
        popup.anchor(point)
    } else {
        popup
    }
}

fn touch_loupe(gestures: &[TouchGesture], tool: Tool) -> Option<Pos2> {
    if tool != Tool::Loupe {
        return None;
    }
    match gestures.last()? {
        TouchGesture::Drag { to, .. } => Some(*to),
        _ => None,
    }
}

fn window_drag(
    response: &Response,
    action: Gesture,
    touched: &[TouchGesture],
    touch_tool: Tool,
) -> Option<Vec2> {
    if action.dragged(response, Tool::WindowLevel) {
        return Some(response.drag_delta());
    }
    if touch_tool == Tool::WindowLevel {
        let delta: Vec2 = touched
            .iter()
            .copied()
            .filter_map(ScreenDrag::touch)
            .map(|drag| drag.to - drag.from)
            .fold(Vec2::ZERO, |total, delta| total + delta);
        if delta != Vec2::ZERO {
            return Some(delta);
        }
    }
    None
}

fn apply_touch_view(
    transform: &mut ImageTransform,
    base: Rect,
    event: TouchGesture,
    tool: Tool,
    precision: bool,
) {
    let gesture = match event {
        TouchGesture::Drag {
            origin, from, to, ..
        } if tool == Tool::Zoom => Navigation {
            offset: Vec2::ZERO,
            zoom: Some((origin, (-(to.y - from.y) * 0.012).exp())),
        },
        TouchGesture::Drag { from, to, .. }
            if !precision
                && !matches!(tool, Tool::WindowLevel | Tool::RotateImage | Tool::Loupe) =>
        {
            Navigation {
                offset: to - from,
                zoom: None,
            }
        }
        TouchGesture::Pinch {
            center,
            offset,
            factor,
        } => Navigation {
            offset,
            zoom: Some((center, factor)),
        },
        TouchGesture::Reset => {
            *transform = ImageTransform::default();
            return;
        }
        _ => return,
    };
    apply_navigation(transform, base, gesture);
}

fn apply_camera_navigation(camera: &mut Camera, bounds: Rect, gesture: Navigation) {
    let mut offset = Vec2::from(camera.pan) + gesture.offset / bounds.size();
    if let Some((anchor, factor)) = gesture.zoom {
        let next = (camera.zoom * factor).clamp(0.35, 4.0);
        let anchor = (anchor - bounds.center()) / bounds.size();
        offset = anchor + (offset - anchor) * (next / camera.zoom);
        camera.zoom = next;
    }
    camera.pan = offset.clamp(Vec2::splat(-1.8), Vec2::splat(1.8)).into();
}

fn orbit_camera(camera: &mut Camera, delta: Vec2) {
    camera.yaw = (camera.yaw - delta.x * 0.012).rem_euclid(std::f32::consts::TAU);
    camera.pitch = (camera.pitch + delta.y * 0.012).clamp(-1.48, 1.48);
}

#[derive(Default)]
struct Navigation {
    offset: Vec2,
    zoom: Option<(Pos2, f32)>,
}

fn navigation(response: &Response, canvas: Rect, action: Gesture, wheel: i32) -> Navigation {
    let drag = response.dragged_by(action.button);
    let origin = response
        .ctx
        .input(|input| input.pointer.press_origin())
        .filter(|&point| canvas.contains(point));
    let mut gesture = Navigation::default();
    if response
        .hover_pos()
        .is_some_and(|point| canvas.contains(point))
        || (drag && origin.is_some())
    {
        let cursor = match action.tool {
            Tool::Pan if drag => Some(CursorIcon::Grabbing),
            Tool::Pan => Some(CursorIcon::Grab),
            Tool::Zoom => Some(CursorIcon::ZoomIn),
            Tool::Loupe => Some(CursorIcon::Crosshair),
            Tool::RotateImage if drag => Some(CursorIcon::Grabbing),
            Tool::RotateImage => Some(CursorIcon::Grab),
            _ => None,
        };
        if let Some(cursor) = cursor {
            response.ctx.set_cursor_icon(cursor);
        }
    }
    if let Some(pointer) = response.hover_pos().filter(|&point| canvas.contains(point))
        && wheel != 0
    {
        gesture.zoom = Some((pointer, 1.11_f32.powi(wheel)));
    }
    if let Some(origin) = origin
        && drag
    {
        let delta = response.drag_delta();
        match action.tool {
            Tool::Pan => gesture.offset = delta,
            Tool::Zoom => gesture.zoom = Some((origin, (-delta.y * 0.012).exp())),
            _ => {}
        }
    }
    gesture
}

fn apply_navigation(transform: &mut ImageTransform, base: Rect, gesture: Navigation) {
    transform.offset += gesture.offset;
    if let Some((anchor, factor)) = gesture.zoom {
        transform.zoom_at(base, anchor, (transform.scale * factor).clamp(0.35, 6.0));
    }
    let limit = base.size() * (1.0 + transform.scale) * 0.5;
    transform.offset = transform.offset.clamp(-limit, limit);
}

#[derive(Clone, Copy)]
struct Loupe {
    rect: Rect,
    uv: Rect,
    uv_rotation: egui::emath::Rot2,
}

fn lens_at(
    response: &Response,
    tool: Tool,
    view: ImageView,
    clip: Rect,
    touch: Option<Pos2>,
) -> Option<Loupe> {
    if (tool != Tool::Loupe && touch.is_none()) || Popup::is_any_open(&response.ctx) {
        return None;
    }
    let pointer = touch
        .or_else(|| response.hover_pos())
        .filter(|point| clip.contains(*point) && view.contains(*point))?;
    let bounds = view.rect;
    let radius = 63.0_f32
        .min(clip.size().min_elem() * 0.47)
        .min(bounds.size().min_elem());
    if radius < 8.0 {
        return None;
    }
    let guard = Vec2::splat(radius + 2.0);
    let center = pointer.clamp(clip.min + guard, clip.max - guard);
    let half_uv = Vec2::splat(radius / 2.5) / bounds.size();
    let sampled = view
        .uv(pointer)
        .to_vec2()
        .clamp(half_uv, Vec2::splat(1.0) - half_uv);
    Some(Loupe {
        rect: Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
        uv: Rect::from_center_size(sampled.to_pos2(), half_uv * 2.0),
        uv_rotation: view.rotation.inverse(),
    })
}

fn loupe_background(painter: &Painter, lens: Loupe) {
    painter.circle_filled(lens.rect.center(), lens.rect.width() * 0.5, CANVAS);
}

fn loupe_outline(painter: &Painter, lens: Loupe) {
    painter.circle_stroke(
        lens.rect.center(),
        lens.rect.width() * 0.5,
        Stroke::new(1.5_f32, ACCENT),
    );
}

fn paint_loupe(painter: &Painter, lens: Loupe, texture: &TextureHandle) {
    use egui::epaint::{Mesh, Vertex};
    loupe_background(painter, lens);
    let mut mesh = Mesh::with_texture(texture.id());
    mesh.vertices.push(Vertex {
        pos: lens.rect.center(),
        uv: lens.uv.center(),
        color: Color32::WHITE,
    });
    const SEGMENTS: u32 = 64;
    for index in 0..SEGMENTS {
        let angle = std::f32::consts::TAU * (index as f32 / SEGMENTS as f32);
        let point = Vec2::angled(angle) * 0.5;
        mesh.vertices.push(Vertex {
            pos: lens.rect.center() + point * lens.rect.size(),
            uv: lens.uv.center() + (lens.uv_rotation * point) * lens.uv.size(),
            color: Color32::WHITE,
        });
        mesh.add_triangle(0, index + 1, (index + 1) % SEGMENTS + 1);
    }
    painter.add(Shape::mesh(mesh));
    loupe_outline(painter, lens);
}

fn centered_angle(angle: f32) -> f32 {
    (angle + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

fn paint_frame(painter: &Painter, view: ImageView, texture: &TextureHandle) {
    use egui::epaint::{Mesh, Vertex};
    if view.rotation == egui::emath::Rot2::IDENTITY {
        paint_image(painter, view.rect, texture);
        return;
    }
    let mut mesh = Mesh::with_texture(texture.id());
    for uv in [Pos2::ZERO, pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)] {
        mesh.vertices.push(Vertex {
            pos: view.to_screen(uv),
            uv,
            color: Color32::WHITE,
        });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

fn paint_image(painter: &Painter, rect: Rect, texture: &TextureHandle) {
    painter.image(
        texture.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

fn draw_oblique_lines(painter: &Painter, display: ImageView, pivot: Pos2, lines: [(Vec2, Color32); 2]) {
    let clip = display.rect;
    let screen = |p: Pos2| clip.center() + display.rotation * (p - clip.center());
    if !clip.is_positive() {
        return;
    }
    for (direction, color) in lines {
        let stroke = Stroke::new(1.0_f32, color.gamma_multiply(0.85));
        // Draw the line only over the displayed image, including when the pivot is panned out of view.
        let mut low = f32::NEG_INFINITY;
        let mut high = f32::INFINITY;
        for (position, delta, min, max) in [
            (pivot.x, direction.x, clip.left(), clip.right()),
            (pivot.y, direction.y, clip.top(), clip.bottom()),
        ] {
            if delta.abs() > 1e-6 {
                let a = (min - position) / delta;
                let b = (max - position) / delta;
                low = low.max(a.min(b));
                high = high.min(a.max(b));
            } else if position < min || position > max {
                high = f32::NEG_INFINITY;
            }
        }
        if low < high && low.is_finite() && high.is_finite() {
            painter.line_segment([pivot + direction * low, pivot + direction * high].map(screen), stroke);
            if clip.contains(pivot) {
                for distance in [low * 0.68, high * 0.68] {
                    if distance.abs() > 22.0 {
                        painter.circle(
                            screen(pivot + direction * distance),
                            4.0,
                            CANVAS,
                            Stroke::new(1.5_f32, color),
                        );
                    }
                }
            }
        }
    }
    painter.circle(screen(pivot), 5.0, CANVAS, Stroke::new(1.0_f32, TEXT));
}

fn crosshair(painter: &Painter, display: ImageView, point: Pos2, plane: Plane) {
    let bounds = display.rect;
    let screen = |p: Pos2| bounds.center() + display.rotation * (p - bounds.center());
    let [vertical, horizontal] = match plane {
        Plane::Axial => [AMBER, BLUE],
        Plane::Coronal => [AMBER, ACCENT],
        Plane::Sagittal => [BLUE, ACCENT],
    };
    let v = Stroke::new(0.8_f32, vertical.gamma_multiply(0.72));
    let h = Stroke::new(0.8_f32, horizontal.gamma_multiply(0.72));
    if point.y - 5.0 > bounds.top() {
        painter.line_segment([pos2(point.x, bounds.top()), point - vec2(0.0, 5.0)].map(screen), v);
    }
    if point.y + 5.0 < bounds.bottom() {
        painter.line_segment([point + vec2(0.0, 5.0), pos2(point.x, bounds.bottom())].map(screen), v);
    }
    if point.x - 5.0 > bounds.left() {
        painter.line_segment([pos2(bounds.left(), point.y), point - vec2(5.0, 0.0)].map(screen), h);
    }
    if point.x + 5.0 < bounds.right() {
        painter.line_segment([point + vec2(5.0, 0.0), pos2(bounds.right(), point.y)].map(screen), h);
    }
    painter.circle_stroke(screen(point), 3.0, Stroke::new(1.0_f32, TEXT));
}

fn scroll(ui: &Ui, response: &Response) -> (i32, bool) {
    if !response.hovered() {
        return (0, false);
    }
    let (delta, modifiers) = ui.input(|input| {
        (
            input.raw_scroll_delta.y,
            input.modifiers.ctrl || input.modifiers.command,
        )
    });
    if delta == 0.0 {
        return (0, modifiers);
    }
    let steps = ((delta.abs() / 48.0).round() as i32).clamp(1, 8);
    (steps * if delta < 0.0 { -1 } else { 1 }, modifiers)
}

fn preview_size([width, height]: [usize; 2], limit: usize) -> [usize; 2] {
    let longer = width.max(height);
    if longer <= limit {
        [width, height]
    } else {
        [width, height].map(|n| (n * limit / longer).max(1))
    }
}

fn resize_preview(frame: &dicom::Frame, window: Window, limit: usize, inverted: bool) -> ColorImage {
    let [width, height] = frame.dimensions;
    let size @ [w, h] = preview_size(frame.dimensions, limit);
    let sample = |convert: &dyn Fn(usize) -> Color32| {
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            let row = y * height / h * width;
            pixels.extend((0..w).map(|x| convert(row + x * width / w)));
        }
        pixels
    };
    let pixels = match &frame.pixels {
        dicom::Pixels::Gray(values) if size == frame.dimensions => values
            .iter()
            .map(|&value| window.gray(value, frame.inverse ^ inverted))
            .collect(),
        dicom::Pixels::Gray(values) => sample(&|i| window.gray(values[i], frame.inverse ^ inverted)),
        dicom::Pixels::Rgb(values) if size == frame.dimensions => values.to_vec(),
        dicom::Pixels::Rgb(values) => sample(&|i| values[i]),
        dicom::Pixels::Deferred(_) => unreachable!("resolve frame before rendering"),
    };
    ColorImage::new(size, pixels)
}

#[cfg(test)]
mod tests {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app/linked_scroll_benchmark.rs"));
    #[cfg(not(target_os = "android"))]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app/slider_capture_tests.rs"));
    #[cfg(not(target_os = "android"))]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app/slice_navigation_benchmark.rs"));
    #[cfg(not(target_os = "android"))]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app/review_tests.rs"));

    use super::*;

    #[test]
    fn a_new_modal_paints_the_first_visible_pass_at_full_opacity() {
        let ctx = Context::default();
        theme::apply(&ctx, theme::chrome(&ctx), true, false);
        let marker = Color32::from_rgb(116, 45, 131);
        let mut first_visible = None;
        for time in [0.0, 0.008, 0.016, 0.024] {
            let frame = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 560.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    viewer_modal("no-fade-test").show(ctx, |ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(19.0, 23.0), Sense::hover());
                        ui.painter().rect_filled(rect, 0.0, marker);
                    });
                },
            );
            first_visible = frame.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Rect(rect) if rect.rect.size() == vec2(19.0, 23.0) => Some(rect.fill),
                _ => None,
            });
            if first_visible.is_some() {
                break;
            }
        }
        assert_eq!(first_visible, Some(marker));
    }

    #[test]
    fn mpr_keeps_and_reuses_the_displayed_texture_during_scroll() {
        let ctx = Context::default();
        let plane = Plane::Axial;
        let request = |position| MprRequest {
            key: MprKey {
                slice: Slice::Mpr(plane, position),
                window: Window::linear(40.0, 400.0),
                thickness: 0.0,
                slab: Slab::Average,
                moving: false,
                overlay: 0,
                inverted: false,
            },
            cross: Vec3::Z * position as f32,
            field: None,
            planes: ObliquePlanes::default(),
        };
        let image = || ColorImage::filled([2, 2], Color32::GRAY);
        let mut pane = MprPane::default();
        let (first, second, third) = (request(10), request(11), request(12));
        assert!(pane.start(first.key));
        pane.publish(&ctx, plane, first, image());
        let original = pane.frame.as_ref().unwrap().texture.id();

        assert!(pane.start(second.key));
        assert!(!pane.start(third.key));
        assert!(pane.ready(first.key));
        assert!(!pane.ready(third.key));
        assert_eq!(pane.frame.as_ref().unwrap().texture.id(), original);
        pane.publish(&ctx, plane, second, image());
        assert!(pane.ready(second.key));
        assert!(pane.start(third.key));
        assert!(!pane.start(second.key));
        pane.publish(&ctx, plane, third, image());
        assert!(pane.ready(second.key));
        assert_eq!(pane.frame.as_ref().unwrap().texture.id(), original);
        assert!(!pane.start(second.key));
    }

    fn touch_frame(viewer: &mut Viewer, ctx: &Context, time: f64, events: Vec<Event>) {
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        eframe::App::raw_input_hook(viewer, ctx, &mut raw);
        let mut frame = eframe::Frame::_new_kittest();
        let _ = ctx.run(raw, |ctx| eframe::App::update(viewer, ctx, &mut frame));
    }

    fn finger(id: u64, phase: TouchPhase, pos: Pos2) -> Vec<Event> {
        let mut events = vec![Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        }];
        // egui-winit synthesizes a pointer for the primary touch contact.
        if id == 1 {
            events.push(Event::PointerMoved(pos));
            if matches!(phase, TouchPhase::Start | TouchPhase::End) {
                events.push(Event::PointerButton {
                    pos,
                    pressed: phase == TouchPhase::Start,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                });
            }
            if phase == TouchPhase::End {
                events.push(Event::PointerGone);
            }
        }
        events
    }

    #[test]
    fn touch_slider_updates_2d_and_each_mpr_plane_before_release() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.touch.settings = touch::Settings {
            ui: touch::UiMode::Compact,
            ..Default::default()
        };
        let mut series = spatial_test_series();
        for (z, frame) in Arc::get_mut(&mut series)
            .unwrap()
            .frames
            .iter_mut()
            .enumerate()
        {
            frame.dimensions = [512, 384];
            frame.pixels = Pixels::Gray(vec![20.0 * z as f32; 512 * 384].into());
        }
        viewer.present_primary(&ctx, Arc::clone(&series), false, true);
        let mut time = 0.0;
        let mut draw = |viewer: &mut Viewer, events| {
            time += 0.025;
            touch_frame(viewer, &ctx, time, events);
        };
        let slider = |viewer: &Viewer, pane| {
            let bounds = viewer
                .touch
                .zones
                .iter()
                .find(|zone| zone.pane == pane)
                .unwrap()
                .bounds;
            let x = bounds.right() + 28.0;
            [0.72, 0.51, 0.22].map(|fraction| pos2(x, bounds.top() + bounds.height() * fraction))
        };

        draw(&mut viewer, Vec::new());
        draw(&mut viewer, Vec::new());
        let [first, middle, last] = slider(&viewer, touch::Pane::Source(0));
        draw(&mut viewer, finger(1, TouchPhase::Start, first));
        let initial = viewer.source.frame;
        draw(&mut viewer, finger(1, TouchPhase::Move, middle));
        let interim = viewer.source.frame;
        draw(&mut viewer, finger(1, TouchPhase::Move, last));
        #[cfg(not(target_os = "android"))]
        {
            let start = Instant::now();
            while viewer.source.displayed.as_ref().is_none_or(|shown| shown.index != viewer.source.frame) {
                assert!(start.elapsed() < Duration::from_secs(2));
                std::thread::sleep(Duration::from_millis(1));
                draw(&mut viewer, Vec::new());
            }
        }
        let shown = viewer.source.displayed.as_ref().unwrap();
        assert!(initial < interim && interim < viewer.source.frame);
        assert_eq!(shown.index, viewer.source.frame);
        let mobile = cfg!(target_os = "android");
        assert_eq!(
            shown.texture.size()[0],
            if mobile { SLIDER_PREVIEW_SIDE } else { 512 }
        );
        draw(&mut viewer, finger(1, TouchPhase::End, last));
        assert_eq!(
            viewer.source.displayed.as_ref().unwrap().texture.size(),
            [512, 384]
        );

        let volume = Arc::new(series.volume().unwrap());
        viewer.cross = volume.center();
        viewer.volume = Some(volume);
        viewer.select_layout(Layout::Mpr);
        let wait_for =
            |viewer: &mut Viewer, draw: &mut dyn FnMut(&mut Viewer, Vec<Event>), index, moving| {
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline {
                    draw(viewer, Vec::new());
                    let pane: &MprPane = &viewer.mpr[index];
                    if let Some(frame) = &pane.frame
                        && pane.requested == Some(frame.request.key)
                        && frame.request.key.moving == moving
                    {
                        return (frame.request.key.slice, frame.texture.size());
                    }
                    std::thread::sleep(Duration::from_millis(3));
                }
                panic!("slider reconstruction did not complete");
            };
        for oblique in [true, false] {
            viewer.oblique_enabled = oblique;
            viewer.cross = viewer.volume.as_ref().unwrap().center();
            for (index, plane) in Plane::ALL.into_iter().enumerate() {
                wait_for(&mut viewer, &mut draw, index, false);
                let [first, middle, last] = slider(&viewer, touch::Pane::Mpr(index));
                draw(&mut viewer, finger(1, TouchPhase::Start, first));
                draw(&mut viewer, finger(1, TouchPhase::Move, middle));
                let (interim, size) = wait_for(&mut viewer, &mut draw, index, mobile);
                assert_eq!(
                    size.into_iter().max().unwrap() <= SLIDER_PREVIEW_SIDE,
                    mobile
                );
                draw(&mut viewer, finger(1, TouchPhase::Move, last));
                let (target, _) = wait_for(&mut viewer, &mut draw, index, mobile);
                assert_ne!(interim, target, "{plane:?}, oblique={oblique}");
                draw(&mut viewer, finger(1, TouchPhase::End, last));
                let (final_slice, size) = wait_for(&mut viewer, &mut draw, index, false);
                assert!(final_slice == target, "{plane:?}");
                assert!(size.into_iter().max().unwrap() > SLIDER_PREVIEW_SIDE);
            }
        }
    }

    #[test]
    fn linked_touch_preview_advances_dense_stack_and_restores_exact_position() {
        let build_stack = |title: &str, count: usize, step: f32, window: Window| {
            let mut series = test_series("Study phantom", title);
            let stack = Arc::get_mut(&mut series).unwrap();
            stack.window = window;
            stack.frame_of_reference = Some("phantom".into());
            let mut frame = stack.frames[0].clone();
            frame.dimensions = [384, 32];
            frame.pixels = Pixels::Gray(vec![50.0; 384 * 32].into());
            stack.frames = (0..count)
                .map(|index| {
                    let mut frame = frame.clone();
                    frame.geometry = Some(crate::volume::Geometry {
                        origin: Vec3::Z * index as f32 * step,
                        column: Vec3::X,
                        row: Vec3::Y,
                        spacing: [1.0; 2],
                    });
                    frame
                })
                .collect();
            series
        };
        let soft = build_stack("Soft", 8, 4.0, Window::linear(40.0, 400.0));
        let bone = build_stack("Bone", 29, 1.0, Window::linear(400.0, 1800.0));
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.present_primary(&ctx, soft, false, true);
        viewer.grid = Grid::SideBySide;
        viewer.comparison[0] = Some(ComparisonPane::new(Arc::clone(&bone)));
        viewer.toggle_link();
        let draw = |viewer: &mut Viewer, time| touch_frame(viewer, &ctx, time, Vec::new());
        let displayed = |viewer: &Viewer| {
            let pane = viewer.slot_view(1).unwrap();
            let shown = pane.displayed.as_ref().unwrap();
            assert_eq!(shown.window, bone.window);
            (shown.index, shown.texture.size()[0], pane.frame)
        };

        draw(&mut viewer, 0.10);
        assert_eq!(displayed(&viewer), (16, 384, 16));
        // Activate the same motion state the Android input handler sets during a drag.
        viewer.link.as_mut().unwrap().scroll_from(0, 0.20);
        viewer.set_frame(5);
        let moving_size = if cfg!(target_os = "android") {
            SLIDER_PREVIEW_SIDE
        } else {
            384
        };
        for (time, index) in [(0.20, 18), (0.22, 19), (0.24, 20)] {
            draw(&mut viewer, time);
            assert_eq!(displayed(&viewer), (index, moving_size, 20));
        }
        viewer.link.as_mut().unwrap().scroll_from(0, 0.26);
        viewer.set_frame(4);
        draw(&mut viewer, 0.26);
        assert_eq!(displayed(&viewer), (18, moving_size, 16));
        draw(&mut viewer, 0.39);
        assert_eq!(displayed(&viewer), (16, 384, 16));

        viewer.set_frame(3);
        draw(&mut viewer, 0.40);
        assert_eq!(displayed(&viewer), (12, 384, 12));
    }

    #[test]
    fn source_touch_uses_navigation_and_measurements_without_emulated_mouse_scroll() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.touch.settings = touch::Settings {
            ui: touch::UiMode::Compact,
            ..Default::default()
        };
        viewer.present_primary(&ctx, spatial_test_series(), false, true);
        touch_frame(&mut viewer, &ctx, 0.0, vec![]);
        touch_frame(&mut viewer, &ctx, 0.1, vec![]);
        let pivot = viewer.touch.zones[0].bounds.center();
        let end = pivot + vec2(35.0, 28.0);
        let before = viewer.source.frame;
        touch_frame(&mut viewer, &ctx, 0.2, finger(1, TouchPhase::Start, pivot));
        touch_frame(&mut viewer, &ctx, 0.3, finger(1, TouchPhase::Move, end));
        touch_frame(&mut viewer, &ctx, 0.4, finger(1, TouchPhase::End, end));
        assert_eq!(viewer.source.frame, before);
        assert_eq!(viewer.source.transform.offset, end - pivot);
        for time in [0.8, 1.0] {
            touch_frame(&mut viewer, &ctx, time, finger(1, TouchPhase::Start, pivot));
            touch_frame(
                &mut viewer,
                &ctx,
                time + 0.04,
                finger(1, TouchPhase::End, pivot),
            );
        }
        assert_eq!(viewer.source.transform.offset, Vec2::ZERO);

        touch_frame(&mut viewer, &ctx, 1.4, finger(1, TouchPhase::Start, pivot));
        touch_frame(&mut viewer, &ctx, 2.0, vec![]);
        assert!(Popup::is_any_open(&ctx));
        touch_frame(&mut viewer, &ctx, 2.10, finger(1, TouchPhase::End, pivot));
        assert!(Popup::is_any_open(&ctx));
        Popup::close_all(&ctx);
        viewer.select_tool(Tool::Length);
        touch_frame(&mut viewer, &ctx, 2.20, vec![]);
        touch_frame(&mut viewer, &ctx, 2.3, finger(1, TouchPhase::Start, pivot));
        touch_frame(&mut viewer, &ctx, 2.4, finger(1, TouchPhase::Move, end));
        touch_frame(&mut viewer, &ctx, 2.5, finger(1, TouchPhase::End, end));
        assert!(
            viewer
                .measurements
                .last(&viewer.primary.as_ref().unwrap().key, Slice::Source(before))
                .is_some()
        );
    }

    #[test]
    fn combined_touch_preserves_pane_independence_and_resets_3d_camera() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.touch.settings = touch::Settings {
            ui: touch::UiMode::Compact,
            ..Default::default()
        };
        let series = spatial_test_series();
        viewer.present_primary(&ctx, series.clone(), false, true);
        let volume = Arc::new(series.volume().unwrap());
        viewer.cross = volume.center();
        viewer.volume = Some(volume);
        viewer.select_layout(Layout::Combined);
        touch_frame(&mut viewer, &ctx, 0.0, vec![]);
        let target = viewer
            .touch
            .zones
            .iter()
            .find(|zone| zone.pane == touch::Pane::Mpr(0))
            .unwrap()
            .bounds
            .center();
        let volume = viewer
            .touch
            .zones
            .iter()
            .find(|zone| zone.pane == touch::Pane::Volume)
            .unwrap()
            .bounds
            .center();
        let left = target - vec2(40.0, 25.0);
        let right = target + vec2(40.0, 25.0);
        let events =
            |phase, first, second| [finger(1, phase, first), finger(2, phase, second)].concat();
        touch_frame(
            &mut viewer,
            &ctx,
            0.10,
            events(TouchPhase::Start, left, right),
        );
        touch_frame(
            &mut viewer,
            &ctx,
            0.20,
            events(
                TouchPhase::Move,
                left - vec2(10.0, 5.0),
                right + vec2(10.0, 5.0),
            ),
        );
        touch_frame(
            &mut viewer,
            &ctx,
            0.30,
            events(
                TouchPhase::End,
                left - vec2(10.0, 5.0),
                right + vec2(10.0, 5.0),
            ),
        );
        assert!(viewer.mpr_transform[0].scale > 1.2);
        assert_eq!(viewer.mpr_transform[1].scale, 1.0);
        assert_eq!(viewer.mpr_transform[2].scale, 1.0);
        let before = viewer.camera;
        let end = volume + vec2(35.0, 25.0);
        touch_frame(&mut viewer, &ctx, 0.4, finger(1, TouchPhase::Start, volume));
        touch_frame(&mut viewer, &ctx, 0.5, finger(1, TouchPhase::Move, end));
        touch_frame(&mut viewer, &ctx, 0.6, finger(1, TouchPhase::End, end));
        assert_ne!(viewer.camera.yaw, before.yaw);
        assert_ne!(viewer.camera.pitch, before.pitch);
        for time in [0.9, 1.1] {
            touch_frame(
                &mut viewer,
                &ctx,
                time,
                finger(1, TouchPhase::Start, volume),
            );
            touch_frame(
                &mut viewer,
                &ctx,
                time + 0.03,
                finger(1, TouchPhase::End, volume),
            );
        }
        assert_eq!(viewer.camera.yaw, Camera::default().yaw);
        assert_eq!(viewer.camera.pitch, Camera::default().pitch);
    }

    fn test_series(study: &str, title: &str) -> Arc<Series> {
        Arc::new(Series {
            incomplete: false,
            title: title.to_owned(),
            study: study.to_owned(),
            study_id: None,
            number: None,
            key: SeriesKey {
                study: study.into(),
                series: title.into(),
            },
            frame_of_reference: None,
            anatomy: "HEAD".into(),
            recorded: None,
            patient: PatientInfo {
                name: Some(study.into()),
                ..Default::default()
            },
            modality: "CT".into(),
            frames: (0..8)
                .map(|_| dicom::Frame {
                    dimensions: [2, 2],
                    pixels: Pixels::Gray(vec![0.0; 4].into()),
                    geometry: None,
                    spacing: Some([1.0; 2]),
                    thickness: None,
                    inverse: false,
                    window: None,
                    hu: true,
                    padding: None,
                })
                .collect(),
            window: Window::linear(40.0, 120.0),
            fill: -1024.0,
            value_magnitude: 1024.0,
            frame_ms: 50.0,
        })
    }

    #[test]
    fn beta_caliper_uses_physical_grid_and_keeps_anchor() {
        let mut series = spatial_test_series();
        let frames = &mut Arc::get_mut(&mut series).unwrap().frames;
        for f in frames.iter_mut() {
            f.spacing = Some([0.5, 2.0]);
            f.geometry.as_mut().unwrap().spacing = [0.5, 2.0];
        }
        frames[2].geometry.as_mut().unwrap().origin.x = 1.;
        frames[3].geometry.as_mut().unwrap().row = Vec3::Z;
        let key = &series.key;
        let mut m = Measurements::default();
        m.editor
            .sources
            .insert(key.clone(), Arc::downgrade(&series));
        let mut n = Annotation::new(
            Slice::Source(0),
            Mark::Length(Pos2::ZERO, pos2(1., 0.)),
            &measure::Image::Source(&series.frames[0], None),
        )
        .unwrap();
        assert!(n.label.starts_with("4.00"));
        assert!(!m.editor.visible(key, &n, Slice::Source(1)));
        n.caliper = true;
        assert!(m.editor.visible(key, &n, Slice::Source(1)));
        assert!(!m.editor.visible(key, &n, Slice::Source(2)));
        assert!(!m.editor.visible(key, &n, Slice::Source(3)));
        m.annotations.insert(key.clone(), vec![n.clone()]);
        m.delete_mark(key, Slice::Source(1), 0);
        m.undo_edit(key, Slice::Source(1));
        assert_eq!(m.annotations[key][0].slice, Slice::Source(0));
        n.slice = Slice::Mpr(Plane::Axial, 1);
        assert!(m.editor.visible(key, &n, Slice::Mpr(Plane::Axial, 4)));
        assert!(!m.editor.visible(key, &n, Slice::Mpr(Plane::Sagittal, 4)));
    }

    #[test]
    fn beta_rapid_drop_keeps_last_generation_and_mode() {
        let ctx = Context::default();
        for layout in [Layout::Mpr, Layout::Combined, Layout::Volume] {
            let mut viewer = Viewer::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()),
                Vec::new(),
            );
            viewer.present_primary(&ctx, spatial_test_series(), false, false);
            viewer.layout = layout;
            for uid in ["B", "C", "D"] {
                let mut next = spatial_test_series();
                Arc::get_mut(&mut next).unwrap().key.series = uid.into();
                viewer.recent.visit(next.clone());
                viewer.drop_reconstruction(&ctx, next.key.clone());
                assert_eq!(viewer.layout, layout);
            }
            let start = Instant::now();
            while viewer.volume_pending.is_some() && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(10));
                viewer.pump(&ctx);
            }
            assert!(viewer.volume.is_some(), "{:?}", viewer.volume_error);
            assert_eq!(viewer.primary.as_ref().unwrap().key.series, "D");
            assert_eq!(viewer.layout, layout);
            viewer
                .partial_series
                .insert(viewer.primary.as_ref().unwrap().key.clone());
            viewer.drop_reconstruction(&ctx, viewer.primary.as_ref().unwrap().key.clone());
            assert!(viewer.status_error);
        }
    }

    #[test]
    fn beta_recent_preserves_open_pane_and_original() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("original.dcm");
        dicom::tests::ct(1, 0., 1, "1.2.3.50")
            .write_to_file(&original)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("copy.dcm");
        std::fs::copy(&original, &copy).unwrap();
        let cache =
            Arc::new(CachedStudy::from_files(dir, vec![copy.clone()], "1.2.3.4.5").unwrap());
        viewer.register_batch_study(&cache);
        viewer
            .pacs
            .cache
            .insert((0, cache.study_uid.clone(), None), cache);
        viewer.present_primary(&ctx, spatial_test_series(), false, false);
        viewer.pacs.busy = true;
        viewer.forget_recent("1.2.3.4.5");
        assert!(copy.exists());
        viewer.pacs.busy = false;
        viewer.forget_recent("1.2.3.4.5");
        assert!(!copy.exists() && original.exists());
        viewer.clear_recent();
        assert!(viewer.primary.is_some() && viewer.recent.studies.is_empty());
    }

    fn spatial_test_series() -> Arc<Series> {
        let mut series = test_series("Spatial phantom", "Axial");
        for (z, frame) in Arc::get_mut(&mut series)
            .unwrap()
            .frames
            .iter_mut()
            .enumerate()
        {
            frame.dimensions = [8, 8];
            frame.pixels = Pixels::Gray(vec![0.0; 64].into());
            frame.geometry = Some(crate::volume::Geometry {
                origin: Vec3::Z * z as f32,
                column: Vec3::X,
                row: Vec3::Y,
                spacing: [1.0; 2],
            });
        }
        series
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn rc_materials_are_independent_of_quality_and_engine() {
        use crate::volume_engine::quality::Preset as Q;
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()), Vec::new(),
        );
        viewer.calibrated_volume = true;
        for preset in Preset::ALL.into_iter()
            .chain([Preset::HighestDensity, Preset::CtBone])
            .chain(crate::lut::Tissue::ALL.map(Preset::Experimental))
        {
            viewer.select_preset(preset);
            let expected = viewer.projection().transfer;
            assert_eq!(expected.preset, preset);
            for engine in [EngineVersion::Re1, EngineVersion::Re2] {
                viewer.set_engine_version(engine, |_| Ok(()));
                for q in [Q::Auto, Q::Fast, Q::Balanced, Q::High, Q::Ultra, Q::Custom] {
                    viewer.render_quality.select_preset(q);
                    assert!(viewer.projection().transfer == expected);
                }
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn clinical_window_survives_engine_switch_and_keeps_source_window_independent() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.calibrated_volume = true;
        viewer.source.window = Window::linear(12.0, 380.0);
        viewer.select_preset(Preset::CtBone);
        assert_eq!(viewer.projection().transfer.window, Window::linear(350.0, 600.0));
        viewer.set_volume_window(Window::linear(388.0, 650.0));
        let changed = viewer.projection().transfer;
        for engine in [EngineVersion::Re1, EngineVersion::Re2, EngineVersion::Re1] {
            viewer.set_engine_version(engine, |_| Ok(()));
            assert!(viewer.projection().transfer == changed);
            assert_eq!(viewer.source.window, Window::linear(12.0, 380.0));
        }
        viewer.legacy_lut = true;
        assert_eq!(viewer.projection().transfer.preset, Preset::Bone);
        viewer.legacy_lut = false;
        assert!(viewer.projection().transfer == changed);
        viewer.select_preset(Preset::HighestDensity);
        assert_eq!(viewer.projection().transfer.window, Window::linear(40.0, 400.0));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn engine_preference_preserves_viewer_state_across_layouts() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.engine_version = EngineVersion::Re1;
        viewer.set_engine_version(EngineVersion::Re2, |_| Ok(()));
        assert_eq!(viewer.engine_version, EngineVersion::Re2);
        assert!(viewer.volume.is_none() && viewer.primary.is_none());

        let series = spatial_test_series();
        viewer.present_primary(&ctx, series.clone(), false, false);
        let volume = Arc::new(series.volume().unwrap());
        viewer.volume = Some(volume.clone());
        viewer.camera.pan = [0.2, -0.3];
        viewer.camera.yaw = 0.8;
        viewer.camera.pitch = 0.2;
        viewer.camera.zoom = 2.0;
        viewer.source.frame = 2;
        viewer.source.window = Window::linear(160.0, 360.0);
        viewer.cross = Vec3::new(1.0, 4.0, 2.0);
        viewer.crop.low.x = 0.15;
        viewer.crop_open = true;
        viewer.style = RenderStyle::Minip;
        viewer.lut_preset = Preset::Bone;
        viewer.lut_opacity = 2.0;
        viewer.projection_depth = 8.0;
        viewer.quality.step = 1.4;
        viewer.hide_support = false;
        viewer.focused = 1;
        viewer.select_tool(Tool::Length);
        let slice = Slice::Source(2);
        let mark = Mark::Length(pos2(0.2, 0.3), pos2(0.5, 0.6));
        let note = Annotation::new(
            slice,
            mark,
            &measure::Image::Source(&series.frames[2], None),
        )
        .unwrap();
        viewer
            .measurements
            .annotations
            .insert(series.key.clone(), vec![note]);
        let generation = viewer.generation;
        for layout in [
            Layout::Source,
            Layout::Mpr,
            Layout::Volume,
            Layout::Combined,
        ] {
            viewer.layout = layout;
            let projection = viewer.projection();
            for choice in [EngineVersion::Re1, EngineVersion::Re2, EngineVersion::Re1] {
                viewer.set_engine_version(choice, |_| Ok(()));
                viewer.sync_volume_engine(false);
                assert_eq!(viewer.engine_version, choice);
                assert!(Arc::ptr_eq(viewer.primary.as_ref().unwrap(), &series));
                assert!(Arc::ptr_eq(viewer.volume.as_ref().unwrap(), &volume));
                assert!(viewer.projection() == projection);
                assert_eq!(viewer.generation, generation);
                assert_eq!(viewer.layout, layout);
                assert_eq!(viewer.cross, Vec3::new(1.0, 4.0, 2.0));
                assert_eq!(viewer.source.frame, 2);
                assert_eq!(viewer.focused, 1);
                assert!(viewer.mouse.get(PointerButton::Primary) == Tool::Length);
                assert_eq!(viewer.measurements.annotations[&series.key].len(), 1);
                assert!(viewer.volume_pending.is_none() && viewer.requested_layout.is_none());
            }
        }
        viewer.set_engine_version(EngineVersion::Re2, |_| anyhow::bail!("test write failure"));
        assert_eq!(viewer.engine_version, EngineVersion::Re1);
        assert!(!viewer.settings_error.is_empty());
        viewer.startup = Startup::Safe;
        viewer.set_engine_version(EngineVersion::Re2, |_| {
            panic!("safe mode wrote preferences")
        });
        assert_eq!(viewer.engine_version, EngineVersion::Re1);
    }

    #[test]
    fn inversion_button_theme_and_size() {
        let saved = Language::current();
        let themes = theme::Manager::load();
        for (id, dark) in [("voxel-dark", true), ("voxel-light", false)] {
            let colors = themes.entry(id).unwrap().theme.palette();
            assert_ne!(colors.accent, colors.surface_alt);
            for language in [Language::Russian, Language::English] {
                language.activate();
                for width in [850., 1440.] {
                    let ctx = Context::default();
                    theme::apply(&ctx, colors, dark, false);
                    let _ = ctx.run(RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO,vec2(width,600.))),
                        ..Default::default()
                    }, |ctx| {
                        CentralPanel::default().show(ctx, |ui| {
                            for state in [false, true] {
                                let original = ui.selectable_label(state, tr("Инверсия","Invert")).rect.size();
                                let mut value = state;
                                let measured = ui.scope(|ui| invert_button(ui, &mut value));
                                assert_eq!(measured.response.rect.size(),original);
                                assert_eq!(value, state);
                            }
                        });
                    });
                }
            }
        }
        saved.activate();
    }

    #[test]
    fn beta_polarity_after_window_and_modality() {
        use dicom_core::{Tag, VR};
        for (modality, adaptive) in [("CT",false),("MR",false),("DX",true),("CR",true),("MG",true),("DR",true),("ZZ",false),("",false)] {
            for (photo,shape,expected) in [
                ("MONOCHROME1","",true),("MONOCHROME1","INVERSE",true),
                ("MONOCHROME2","IDENTITY",false),("MONOCHROME2","INVERSE",true),
                ("MONOCHROME2","",false),
            ] {
                let mut obj = dicom::tests::ct(1,0.,1,"1.2.3");
                obj.put_str(Tag(0x28,4), VR::CS, photo);
                if modality.is_empty() { obj.remove_element(Tag(8,0x60)); }
                else { obj.put_str(Tag(8,0x60), VR::CS, modality); }
                if !shape.is_empty() { obj.put_str(Tag(0x2050,0x20), VR::CS, shape); }
                let mut loader = dicom::Loader::default();
                loader.object(obj).unwrap();
                let lib = loader.finish().unwrap();
                let series = &lib.series[0];
                assert_eq!(radiograph(&series.modality),adaptive);
                let frame = &series.frames[0];
                assert_eq!(frame.inverse,expected);
                let Pixels::Gray(values) = &frame.pixels else { panic!() };
                let original = values.to_vec();
                for window in [Window::linear(-1000.,200.),Window::linear(40.,400.)] {
                    let a = resize_preview(frame,window,64,false);
                    let b = resize_preview(frame,window,64,true);
                    for (x,y) in a.pixels.iter().zip(b.pixels) { assert_eq!(x.r(),255-y.r()); }
                }
                assert_eq!(original.as_slice(),values.as_ref());
            }
        }
        let mut frame = test_series("RGB","DX").frames[0].clone();
        frame.pixels = Pixels::Rgb(vec![Color32::RED;4]);
        assert!(!frame.grayscale());
        assert_eq!(resize_preview(&frame,Window::linear(40.,400.),64,true).pixels,[Color32::RED;4]);
    }

    #[test]
    fn beta_projection_precedes_polarity() {
        let mut series = spatial_test_series();
        for (z, frame) in Arc::get_mut(&mut series).unwrap().frames.iter_mut().enumerate() {
            frame.pixels = Pixels::Gray(vec![z as f32; 64].into());
        }
        let volume = series.volume().unwrap();
        let image = |invert, method| volume.slice(Plane::Axial, volume.center(),
            Window::linear(4., 9.), invert, 64, (4., method));
        let max = image(false, Slab::Maximum);
        assert!(max.pixels[0].r() > image(false, Slab::Minimum).pixels[0].r());
        for (a, b) in max.pixels.iter().zip(image(true, Slab::Maximum).pixels) {
            assert_eq!(a.r(), 255 - b.r());
        }
    }

    #[test]
    fn beta_rotated_lps_markers() {
        for plane in Plane::ALL {
            let (u, v, _, reverse) = plane.axes();
            let right = Vec3::AXES[u];
            let down = Vec3::AXES[v] * if reverse { -1. } else { 1. };
            let [l,r,t,b] = plane.markers();
            assert_eq!(plane_labels(right,down,0.), [l,r,t,b]);
            assert_eq!(plane_labels(right,down,90_f32.to_radians()), [b,t,l,r]);
            assert_eq!(plane_labels(right,down,180_f32.to_radians()), [r,l,b,t]);
            assert_eq!(plane_labels(right,down,270_f32.to_radians()), [t,b,r,l]);
        }
    }

    #[test]
    fn beta_anisotropic_plane_roundtrip() {
        let extent = vec2(256.*0.7,128.*1.2);
        for degrees in [0_f32,30.,45.,90.,180.,270.,-37.25] {
            let angle = degrees.to_radians();
            let size = fit_size(vec2(700.,540.),extent.x/extent.y,angle)*1.6;
            let view = ImageView::new(Rect::from_center_size(pos2(330.,280.),size),angle);
            let origin = pos2(0.2,0.3);
            let recover = |mm: Vec2| (view.uv(view.to_screen(origin+mm/extent))-origin)*extent;
            let a = recover(vec2(30.,40.));
            let b = recover(vec2(-20.,15.));
            assert!((a.length()-50.).abs()<0.001);
            assert!(a.normalized().dot(b.normalized()).abs()<0.0001);
            assert!(recover(Vec2::ZERO).length()<0.001);
        }
    }

    #[test]
    fn beta_panes_are_independent() {
        let ctx = Context::default();
        let mut v = Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()),vec![]);
        v.present_primary(&ctx,spatial_test_series(),false,true);
        *v.polarity().unwrap() = true;
        v.source.frame = 2;
        assert!(v.source.inverted);
        v.layout = Layout::Combined;
        v.focused = 1;
        *v.polarity().unwrap() = true;
        v.mpr_rotation[1] = 0.7;
        assert_eq!(v.mpr_inverted,[false,true,false]);
        assert_eq!(v.mpr_rotation[0],0.);
        v.focused = 3;
        assert!(v.polarity().is_none());
        v.present_primary(&ctx,test_series("Other","Other"),false,true);
        assert!(!v.source.inverted);
        assert_eq!(v.mpr_inverted,[false;3]);
        assert_eq!(v.mpr_rotation,[0.;3]);
    }

    #[test]
    fn edit_mpr_wall_without_moving_crosshair() {
        for projected in [false,true] {
            for degrees in [0_f32,30.,45.,90.,180.,270.,-37.] { edit_mpr_case(projected, degrees.to_radians()); }
        }
    }

    fn edit_mpr_case(projected:bool, angle:f32) {
        let ctx=Context::default();
        let mut v=Viewer::new(&eframe::CreationContext::_new_kittest(ctx.clone()),vec![]);
        let s=spatial_test_series();
        v.present_primary(&ctx,s.clone(),false,true);
        let volume=Arc::new(s.volume().unwrap());
        v.volume=Some(volume.clone());
        v.cross=volume.center();
        let plane=Plane::Axial;
        v.select_layout(Layout::Plane(plane));
        let cross=v.cross;
        v.assign_tool(PointerButton::Primary,Tool::Scroll);
        v.mpr_rotation[0] = angle;
        let req=v.mpr_request(&volume,plane,None,false,plane.index());
        v.mpr[0].publish(&ctx,plane,req,volume.slice(plane,cross,v.source.window,false,512,(0.,v.slab)));
        let start=pos2(0.20,0.30);
        let finish=pos2(0.65,0.30);
        let mut n=Annotation::new(req.key.slice,Mark::Length(start,finish),&measure::Image::Mpr(&volume,plane,cross.z,0.)).unwrap();
        if projected {
            n.slice=Slice::Mpr(plane,if req.key.slice==Slice::Mpr(plane,1) {2} else {1});
            n.caliper=true;
        }
        let anchor=n.slice;
        v.measurements.annotations.insert(s.key.clone(),vec![n]);
        let draw=|v:&mut Viewer,t,events| {
            let _=ctx.run(RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(620.,560.))),time:Some(t),events,..Default::default()},|ctx|{
                CentralPanel::default().show(ctx,|ui|v.plane_view(ui,ui.available_rect_before_wrap(),0,plane));
            });
        };
        draw(&mut v,1.,vec![]);
        let button=|pos,pressed|Event::PointerButton{pos,pressed,button:PointerButton::Primary,modifiers:Modifiers::NONE};
        let mid=v.measurements.screen_handle(start.lerp(finish,0.5));
        let end=v.measurements.screen_handle(start.lerp(finish,0.5)+vec2(0.05,0.10));
        draw(&mut v,1.1,vec![Event::PointerMoved(mid),button(mid,true)]);
        draw(&mut v,1.2,vec![Event::PointerMoved(end)]);
        draw(&mut v,1.3,vec![button(end,false)]);
        assert_eq!(v.cross,cross);
        let a=&v.measurements.annotations[&s.key][0];
        assert_eq!(a.caliper,projected);
        assert_eq!(a.slice,anchor);
        assert!(matches!(a.mark, Mark::Length(x,y) if x.distance(start+vec2(0.05,0.10))<0.0001 && y.distance(finish+vec2(0.05,0.10))<0.0001));
        v.measurements.undo_edit(&s.key,req.key.slice);
        assert_eq!(v.measurements.annotations[&s.key][0].mark,Mark::Length(start,finish));
    }

    #[test]
    fn measurement_label_drags_and_double_click_enlarges_with_measurement_active() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let series = spatial_test_series();
        viewer.present_primary(&ctx, series.clone(), false, true);
        viewer.set_grid(Grid::Quad);
        let index = viewer.source.frame;
        let slice = Slice::Source(index);
        let start = pos2(0.35, 0.5);
        let end = pos2(0.60, 0.5);
        let note = Annotation::new(
            slice,
            Mark::Length(start, end),
            &measure::Image::Source(&series.frames[index], None),
        )
        .unwrap();
        viewer
            .measurements
            .annotations
            .insert(series.key.clone(), vec![note]);
        let draw = |viewer: &mut Viewer, time, events| {
            viewer.measurements.label_regions.clear();
            let _ = ctx.run(
                RawInput {
                    time: Some(time),
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(580.0, 500.0))),
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        viewer.paint_source_view(
                            ui,
                            Rect::from_min_size(pos2(20.0, 20.0), vec2(440.0, 400.0)),
                            0,
                        );
                    });
                },
            );
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        viewer.assign_tool(PointerButton::Primary, Tool::Length);
        draw(&mut viewer, 1.0, vec![]);
        let origin=viewer.measurements.screen_handle(start);
        let target=viewer.measurements.screen_handle(pos2(0.25,0.65));
        draw(&mut viewer,1.01,vec![Event::PointerMoved(origin),button(origin,true)]);
        draw(&mut viewer,1.03,vec![Event::PointerMoved(target)]);
        draw(&mut viewer,1.05,vec![button(target,false)]);
        assert!(matches!(viewer.measurements.annotations[&series.key][0].mark,
            Mark::Length(a,b) if a.distance(pos2(0.25,0.65))<0.0001 && b==end));
        assert_eq!(viewer.source.frame,index);
        viewer.measurements.undo_edit(&series.key,slice);
        draw(&mut viewer,1.07,vec![]);
        let label = viewer.measurements.label_regions[0].0.center();
        let delta = vec2(55.0, 24.0);
        let destination = label + delta;
        draw(
            &mut viewer,
            1.1,
            vec![Event::PointerMoved(label), button(label, true)],
        );
        draw(&mut viewer, 1.2, vec![Event::PointerMoved(destination)]);
        draw(&mut viewer, 1.3, vec![button(destination, false)]);
        assert!(
            viewer.measurements.label_regions[0]
                .0
                .center()
                .distance(destination)
                < 1.0
        );
        let notes = &viewer.measurements.annotations[&series.key];
        assert_eq!(notes.len(), 1);
        assert!(matches!(notes[0].mark, Mark::Length(a, b) if a == start && b == end));

        let point = pos2(175.0, 130.0);
        for (pass, tool) in [Tool::Length, Tool::Hu].into_iter().enumerate() {
            viewer.assign_tool(PointerButton::Primary, tool);
            let time = 2.0 + pass as f64;
            draw(
                &mut viewer,
                time,
                vec![Event::PointerMoved(point), button(point, true)],
            );
            draw(&mut viewer, time + 0.01, vec![button(point, false)]);
            draw(&mut viewer, time + 0.09, vec![button(point, true)]);
            draw(&mut viewer, time + 0.10, vec![button(point, false)]);
            assert_eq!(viewer.enlarged, (pass == 0).then_some(0));
            draw(&mut viewer, time + 0.5, vec![]);
            assert_eq!(viewer.measurements.annotations[&series.key].len(), 1);
        }

        // A standalone density click still creates a measurement.
        draw(&mut viewer, 4.0, vec![button(point, true)]);
        draw(&mut viewer, 4.01, vec![button(point, false)]);
        draw(&mut viewer, 4.5, vec![]);
        assert!(matches!(
            viewer.measurements.annotations[&series.key][1].mark,
            Mark::Point(_)
        ));
    }

    #[test]
    fn recent_studies_keep_five_studies_and_restore_slice_position_on_return() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let baseline = test_series("baseline", "Initial scan");
        viewer.present_primary(&ctx, baseline.clone(), false, true);
        viewer.source.set_frame(1);
        viewer.source.window = Window::linear(450.0, 1800.0);
        viewer.source.rotation = 0.3;
        viewer.source.transform = ImageTransform {
            scale: 1.8,
            offset: vec2(41.0, -10.0),
        };

        for study in 1..=4 {
            viewer.present_primary(
                &ctx,
                test_series(&format!("study {study}"), "Follow-up"),
                false,
                true,
            );
        }
        viewer.open_series(&ctx, baseline.key.clone(), LoadDialog::Series);
        assert_eq!(viewer.series().unwrap().key, baseline.key);
        assert_eq!(viewer.source.frame, 1);
        assert_eq!(viewer.source.window, Window::linear(450.0, 1800.0));
        assert_eq!(viewer.source.rotation, 0.3);
        assert_eq!(viewer.source.transform.scale, 1.8);
        assert_eq!(viewer.source.transform.offset, vec2(41.0, -10.0));
        assert_eq!(viewer.recent.studies[0].series, baseline.key);

        viewer.present_primary(&ctx, test_series("sixth study", "Follow-up"), false, true);
        assert_eq!(viewer.recent.studies.len(), RECENT_STUDY_LIMIT);
        assert!(
            viewer
                .recent
                .studies
                .iter()
                .all(|study| study.series.study != "study 1")
        );
        assert!(
            viewer
                .recent
                .decoded
                .iter()
                .all(|(series, _)| series.key.study != "study 1")
        );
    }

    #[test]
    fn sidebar_drag_places_series_in_target_pane_and_shift_l_links_the_grid() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let baseline = test_series("Baseline patient", "Baseline test series");
        let followup = test_series("Follow-up patient", "Follow-up test series");
        for series in [&followup, &baseline] {
            let mut library = Library::default();
            library.series.push((*series).clone());
            viewer
                .catalog
                .register(&library, &Source::Local(Vec::new().into()));
            viewer.present_primary(&ctx, (*series).clone(), false, true);
        }
        viewer.set_grid(Grid::SideBySide);
        viewer.source.set_frame(1);
        let mut frame = eframe::Frame::_new_kittest();
        let mut run = |viewer: &mut Viewer, events: Vec<Event>, modifiers: Modifiers| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 600.0))),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |ctx| eframe::App::update(viewer, ctx, &mut frame),
            )
        };
        let _ = run(&mut viewer, Vec::new(), Modifiers::NONE);
        let rendered = run(&mut viewer, Vec::new(), Modifiers::NONE);
        let start = rendered
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Text(shape)
                    if shape.galley.text() == followup.title && shape.pos.x < 170.0 =>
                {
                    Some(shape.pos + vec2(12.0, 6.0))
                }
                _ => None,
            })
            .expect("Follow-up series is visible in the sidebar");

        let target = pos2(820.0, 350.0);
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let outside = pos2(700.0, 25.0);
        for events in [
            vec![Event::PointerMoved(start)],
            vec![pointer(start, true)],
            vec![Event::PointerMoved(start + vec2(20.0, 0.0))],
        ] {
            let _ = run(&mut viewer, events, Modifiers::NONE);
        }
        let over_target = run(
            &mut viewer,
            vec![Event::PointerMoved(target)],
            Modifiers::NONE,
        );
        assert!(over_target.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Text(text)
                if text.galley.text() == followup.title && text.pos.distance(target) < 50.0)
        }));
        assert!(over_target.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Text(text) if text.galley.text() == tr("Открыть в окне 2", "Open in pane 2"))
        }));
        assert!(viewer.slot_series(1).is_none());
        let _ = run(
            &mut viewer,
            vec![Event::PointerMoved(outside)],
            Modifiers::NONE,
        );
        assert!(viewer.series_drag.is_some());
        let _ = run(&mut viewer, vec![pointer(outside, false)], Modifiers::NONE);
        assert!(viewer.series_drag.is_none());
        assert!(viewer.slot_series(1).is_none());
        for events in [
            vec![Event::PointerMoved(start)],
            vec![pointer(start, true)],
            vec![Event::PointerMoved(target)],
            vec![pointer(target, false)],
        ] {
            let _ = run(&mut viewer, events, Modifiers::NONE);
        }
        assert!(viewer.series_drag.is_none());
        assert_eq!(viewer.slot_series(0).unwrap().key, baseline.key);
        assert_eq!(viewer.slot_series(1).unwrap().key, followup.key);

        let key_event = |modifiers, pressed| Event::Key {
            key: Key::L,
            physical_key: Some(Key::L),
            pressed,
            repeat: false,
            modifiers,
        };
        let _ = run(
            &mut viewer,
            vec![key_event(Modifiers::NONE, true)],
            Modifiers::NONE,
        );
        assert!(viewer.mouse.get(PointerButton::Primary) == Tool::Length);
        assert!(viewer.link.is_none());
        let _ = run(
            &mut viewer,
            vec![key_event(Modifiers::NONE, false)],
            Modifiers::NONE,
        );
        let _ = run(
            &mut viewer,
            vec![key_event(Modifiers::SHIFT, true)],
            Modifiers::SHIFT,
        );
        assert!(viewer.link.is_some());
        viewer.propagate_link(0, 3);
        assert_eq!(viewer.slot_view(1).unwrap().frame, 6);
    }

    #[test]
    fn pacs_name_search_uses_all_dates_unless_a_range_was_selected() {
        let mut pacs = PacsDialog::default();
        assert!(pacs.effective_date_preset() == DatePreset::Today);
        pacs.search.term = "Иванов".into();
        pacs.apply_search_dates();
        assert!(pacs.effective_date_preset() == DatePreset::All);
        assert!(pacs.search.date_query().unwrap().is_empty());
        pacs.date_preset = Some(DatePreset::Today);
        pacs.apply_search_dates();
        assert!(!pacs.search.date_query().unwrap().is_empty());
    }

    #[test]
    fn pacs_ctrl_click_selects_and_deselects_study_rows() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.pacs.servers = vec![Connection::default()];
        viewer.pacs.active = Some(0);
        viewer.pacs.studies = ["First synthetic study", "Second synthetic study"]
            .into_iter()
            .enumerate()
            .map(|(index, title)| RemoteStudy {
                uid: format!("1.2.3.{}", index + 1),
                title: title.into(),
                area: String::new(),
                stamp: None,
                modalities: BTreeSet::new(),
                series_count: None,
                instances: None,
                study_id: None,
                patient: PatientInfo::default(),
            })
            .collect();
        let draw = |viewer: &mut Viewer, modifiers, events| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))),
                    modifiers,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| viewer.pacs_search_ui(ctx, ui));
                },
            )
        };
        let row_anchors = draw(&mut viewer, Modifiers::NONE, Vec::new());
        let anchor = |label| {
            row_anchors
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + vec2(6.0, 4.0))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let first = anchor("First synthetic study");
        let second = anchor("Second synthetic study");
        let click = |viewer: &mut Viewer, pos, modifiers| {
            for pressed in [true, false] {
                let _ = draw(
                    viewer,
                    modifiers,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers,
                        },
                    ],
                );
            }
        };
        click(&mut viewer, first, Modifiers::NONE);
        assert_eq!(viewer.pacs.single_study(), Some("1.2.3.1"));
        click(&mut viewer, second, Modifiers::CTRL);
        assert_eq!(viewer.pacs.selected.len(), 2);

        let frame = draw(&mut viewer, Modifiers::NONE, Vec::new());
        let label = tr("Загрузить в кэш · 2", "Download to cache · 2");
        let pos = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == label => Some(text.pos),
                _ => None,
            })
            .unwrap();
        assert!(frame.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Rect(rect) if rect.fill == theme::chrome(&ctx).accent && rect.rect.contains(pos))
        }));
        click(&mut viewer, second, Modifiers::CTRL);
        assert_eq!(viewer.pacs.single_study(), Some("1.2.3.1"));
        assert!(!viewer.pacs.busy);
    }

    #[test]
    fn pacs_batch_keeps_successes_after_a_failed_download() {
        use dicom_core::{Tag, VR};
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (first_opened, wait_for_first) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let accept = || {
                let start = Instant::now();
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(4)))
                                .unwrap();
                            let mut reader = BufReader::new(&mut stream);
                            let mut request = String::new();
                            reader.read_line(&mut request).unwrap();
                            loop {
                                let mut header = String::new();
                                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                                    break;
                                }
                            }
                            let uid = request
                                .split_whitespace()
                                .nth(1)
                                .unwrap()
                                .strip_prefix("/studies/")
                                .unwrap()
                                .to_owned();
                            if uid.contains("/series?") {
                                write!(stream,"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                                continue;
                            }
                            return (uid, stream);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                start.elapsed() < Duration::from_secs(8),
                                "missing WADO request"
                            );
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                }
            };
            let respond = |(uid, mut stream): (String, std::net::TcpStream)| {
                if uid == "1.2.3.2" {
                    write!(stream, "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    return;
                }
                assert!(matches!(uid.as_str(), "1.2.3.1" | "1.2.3.3"));
                let mut body = Vec::new();
                for index in 1..=6 {
                    write!(body, "--qa-edge\r\nContent-Type: application/dicom\r\n\r\n").unwrap();
                    let mut image = dicom::tests::ct(99 + index, 0.0, 1, "1.2.3.50");
                    image.put_str(Tag(0x20, 0x0d), VR::UI, uid.clone());
                    image.put_str(Tag(0x20, 0x0e), VR::UI, format!("{uid}.{index}"));
                    image.put_str(Tag(8, 0x103e), VR::LO, format!("QA series {index}"));
                    image.write_all(&mut body).unwrap();
                    body.extend_from_slice(b"\r\n");
                }
                body.extend_from_slice(b"--qa-edge--\r\n");
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: multipart/related; boundary=qa-edge\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            };
            // Both initial requests must arrive before either has a response.
            let first = accept();
            let second = accept();
            respond(first);
            respond(second);
            wait_for_first.recv_timeout(Duration::from_secs(8)).unwrap();
            // The unavailable study has two bounded retries.
            for _ in 0..3 {
                respond(accept());
            }
        });
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        viewer.pacs.servers = vec![Connection {
            transport: Transport::Web,
            name: "WADO batch test server".into(),
            url: format!("http://{address}"),
            ..Default::default()
        }];
        viewer.pacs.active = Some(0);
        viewer.present_primary(
            &ctx,
            test_series("previous", "Original series"),
            false,
            false,
        );
        viewer.show_series = false;
        viewer.catalog.open = true;
        viewer.fetch_pacs_batch(&ctx, 0, (1..=3).map(|id| format!("1.2.3.{id}")).collect());
        let start = Instant::now();
        while viewer.primary.as_ref().unwrap().key.study != "1.2.3.1"
            && start.elapsed() < Duration::from_secs(6)
        {
            viewer.pump(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(viewer.primary.as_ref().unwrap().key.study, "1.2.3.1");
        assert!(viewer.pacs.busy && !viewer.loading);
        assert!(viewer.grid == Grid::Quad);
        assert!(viewer.show_series && !viewer.catalog.open);
        assert_eq!(viewer.cached_catalog.series_in("1.2.3.1").len(), 6);
        let sidebar = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))),
                ..Default::default()
            },
            |ctx| viewer.sidebar(ctx, 210.0),
        );
        assert!(sidebar.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "QA series 6")
        }));
        first_opened.send(()).unwrap();

        let start = Instant::now();
        while viewer.pacs.busy && start.elapsed() < Duration::from_secs(10) {
            viewer.pump(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!viewer.pacs.busy && !viewer.loading);
        assert!(viewer.pacs.cache.contains_key(&(0, "1.2.3.1".into(), None)));
        assert!(viewer.pacs.cache.contains_key(&(0, "1.2.3.3".into(), None)));
        assert_eq!(viewer.pacs.cache.len(), 2);
        assert!(viewer.pacs.error.contains("503"));
        assert_eq!(viewer.primary.as_ref().unwrap().key.study, "1.2.3.1");
        assert!(
            viewer
                .recent
                .studies
                .iter()
                .any(|entry| entry.series.study == "1.2.3.1")
        );
        assert!(
            viewer
                .recent
                .studies
                .iter()
                .any(|entry| entry.series.study == "1.2.3.3")
        );
        assert_eq!(viewer.cached_catalog.series_in("1.2.3.3").len(), 6);
        assert!(
            viewer
                .recent
                .decoded
                .iter()
                .all(|(series, _)| series.key.study != "1.2.3.3")
        );
        server.join().unwrap();

        viewer.open_recent_study(
            &ctx,
            viewer
                .recent
                .studies
                .iter()
                .find(|study| study.series.study == "1.2.3.3")
                .unwrap()
                .series
                .clone(),
        );
        let start = Instant::now();
        while viewer.loading && start.elapsed() < Duration::from_secs(5) {
            viewer.pump(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(viewer.primary.as_ref().unwrap().key.study, "1.2.3.3");
        assert!(viewer.grid == Grid::Quad);

        viewer.fetch_pacs_batch(&ctx, 0, vec!["1.2.3.1".into(), "1.2.3.3".into()]);
        let start = Instant::now();
        while viewer.pacs.busy && start.elapsed() < Duration::from_secs(5) {
            viewer.pump(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!viewer.pacs.busy && !viewer.loading);
        assert_eq!(viewer.primary.as_ref().unwrap().key.study, "1.2.3.1");
        assert!(viewer.pacs.error.is_empty());
        assert_eq!(viewer.pacs.cache.len(), 2);
    }

    #[test]
    fn recent_studies_keep_every_member_of_the_current_pacs_batch() {
        let mut recent = RecentStudies::default();
        let batch: Vec<_> = (0..7).map(|id| format!("1.2.3.{id}")).collect();
        recent.set_pacs_batch(&batch);
        for id in &batch {
            recent.visit(test_series(id, "QA series"));
        }
        recent.visit(test_series("other study", "Other series"));
        assert!(
            batch
                .iter()
                .all(|id| recent.studies.iter().any(|study| &study.series.study == id))
        );
        recent.set_pacs_batch(&[]);
        assert_eq!(recent.studies.len(), RECENT_STUDY_LIMIT);
    }

    #[test]
    fn opening_a_study_rebuilds_every_pane_of_the_2d_grid() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let open = |viewer: &mut Viewer, series: Vec<Arc<Series>>, dialog| {
            let selection = Some(series[0].key.clone());
            let mut library = Library::default();
            library.series = series;
            viewer
                .sender
                .send(Message::Library {
                    result: Ok(library),
                    source: None,
                    selection,
                    dialog,
                })
                .unwrap();
            viewer.pump(&ctx);
        };
        let original: Vec<_> = (0..4)
            .map(|i| test_series("original", &format!("old {i}")))
            .collect();

        for (next_count, dialog) in [
            (1, LoadDialog::None),
            (2, LoadDialog::Catalog),
            (3, LoadDialog::Pacs),
        ] {
            open(&mut viewer, original.clone(), LoadDialog::None);
            assert!(viewer.grid == Grid::Quad);
            assert!(viewer.comparison[..Grid::Quad.len() - 1].iter().all(Option::is_some));
            assert!(viewer.comparison[Grid::Quad.len() - 1..].iter().all(Option::is_none));
            let next: Vec<_> = (0..next_count)
                .map(|i| test_series("new", &format!("new {i}")))
                .collect();
            open(&mut viewer, next, dialog);
            assert!(viewer.grid == [Grid::Single, Grid::SideBySide, Grid::Quad][next_count - 1]);
            assert_eq!(viewer.slot_series(0).unwrap().key.study, "new");
            for slot in 1..4 {
                assert_eq!(
                    viewer
                        .slot_series(slot)
                        .map(|series| series.key.study.as_str()),
                    (slot < next_count).then_some("new")
                );
            }
        }
        let single = test_series("PACS series", "Selected");
        open(&mut viewer, vec![single], LoadDialog::Series);
        assert!(viewer.grid == Grid::Single);
        assert!(viewer.comparison.iter().all(Option::is_none));
    }

    #[test]
    #[ignore = "requires a local ZIP fixture set via VOXEL_MPR_TEST_ZIP"]
    fn reconstruct_mpr_from_local_archive() {
        app_log::init("mpr-qa");
        let path = PathBuf::from(std::env::var_os("VOXEL_MPR_TEST_ZIP").unwrap());
        let library = dicom::import_paths(&[path], None).expect("Could not import test ZIP");
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let clock = Instant::now();
        let mut tested = 0;
        for series in library.series.iter().filter(|series| {
            series.frames.len() > 1 && series.frames.iter().all(|frame| frame.geometry.is_some())
        }) {
            viewer.present_primary(&ctx, series.clone(), false, false);
            viewer.request_layout(&ctx, Layout::Mpr);
            let start = Instant::now();
            let timeout = Duration::from_secs(60);
            while viewer.volume_pending.is_some() && start.elapsed() < timeout {
                viewer.pump(&ctx);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                viewer.layout == Layout::Mpr,
                "Volume error: {:?}",
                viewer.volume_error
            );
            for projection in [Layout::Mpr, Layout::Combined, Layout::Mpr] {
                viewer.request_layout(&ctx, projection);
                let start = Instant::now();
                while viewer.mpr.iter().any(|pane| pane.frame.is_none())
                    && start.elapsed() < timeout
                {
                    touch_frame(&mut viewer, &ctx, clock.elapsed().as_secs_f64(), Vec::new());
                    viewer.pump(&ctx);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(viewer.mpr.iter().all(|pane| pane.frame.is_some()));
            }
            tested += 1;
            eprintln!(
                "MPR rendered for series {tested}, {} source frames",
                series.frames.len()
            );
        }
        assert!(tested != 0, "No series with spatial geometry in test ZIP");
    }

    #[test]
    fn reconstruction_keeps_series_in_their_2d_slots() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let mut baseline = test_series("base", "Baseline");
        Arc::get_mut(&mut baseline).unwrap().frames.truncate(3);
        let followup = spatial_test_series();
        let other = test_series("third", "Third pane");
        viewer.present_primary(&ctx, baseline.clone(), false, true);
        viewer.set_grid(Grid::Quad);
        viewer.set_comparison(1, followup.clone());
        viewer.comparison[0].as_mut().unwrap().view.set_frame(6);
        viewer.set_comparison(2, other.clone());
        viewer.source.set_frame(2);
        viewer.source_focus = 1;

        for (pass, layout) in [Layout::Mpr, Layout::Volume, Layout::Combined]
            .into_iter()
            .enumerate()
        {
            viewer.request_layout(&ctx, layout);
            assert_eq!(viewer.slot_series(0).unwrap().key, baseline.key);
            assert_eq!(viewer.slot_series(1).unwrap().key, followup.key);
            let start = Instant::now();
            while viewer.volume_pending.is_some() && start.elapsed() < Duration::from_secs(2) {
                viewer.pump(&ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(viewer.layout == layout);
            assert_eq!(viewer.series().unwrap().key, followup.key);
            assert_eq!(viewer.slot_series(0).unwrap().key, baseline.key);
            assert_eq!(viewer.slot_series(1).unwrap().key, followup.key);
            assert_eq!(viewer.slot_series(2).unwrap().key, other.key);
            assert!(viewer.inspected_view().frame >= baseline.frames.len());
            touch_frame(&mut viewer, &ctx, pass as f64, Vec::new());
            if matches!(layout, Layout::Mpr | Layout::Combined) {
                viewer.set_mpr_projection(&ctx, 0, Plane::Sagittal);
                assert!(viewer.layout == layout);
                assert_eq!(viewer.mpr_plane(0), Some(Plane::Sagittal));
                assert_eq!(viewer.mpr_plane(1), Some(Plane::Coronal));
                assert_eq!(viewer.mpr_plane(2), Some(Plane::Sagittal));
            }

            viewer.request_layout(&ctx, Layout::Source);
            assert_eq!(viewer.slot_series(0).unwrap().key, baseline.key);
            assert_eq!(viewer.slot_series(1).unwrap().key, followup.key);
            assert_eq!(viewer.slot_series(2).unwrap().key, other.key);
            assert_eq!(viewer.source.frame, 2);
            assert_eq!(viewer.source_focus, 1);
        }
    }

    #[test]
    fn oblique_mpr_distinguishes_slice_drag_from_crosshair_drag() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let series = spatial_test_series();
        viewer.present_primary(&ctx, series.clone(), false, true);
        let volume = Arc::new(series.volume().unwrap());
        viewer.cross = volume.center();
        viewer.volume = Some(volume);
        viewer.select_layout(Layout::Mpr);
        assert!(viewer.in_oblique());
        let mut frame = eframe::Frame::_new_kittest();
        let mut run = |viewer: &mut Viewer, events: Vec<Event>| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 650.0))),
                    events,
                    ..Default::default()
                },
                |ctx| eframe::App::update(viewer, ctx, &mut frame),
            )
        };
        let displayed_pivot =
            |viewer: &mut Viewer, run: &mut dyn FnMut(&mut Viewer, Vec<Event>) -> FullOutput| {
                let plane = Plane::Axial;
                let volume = viewer.volume.as_ref().unwrap();
                let field = viewer.oblique.field(volume, plane);
                let expected = viewer.mpr_slice_id(volume, plane, Some(field));
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let rendered = run(viewer, Vec::new());
                    if viewer.mpr[plane.index()]
                        .frame
                        .as_ref()
                        .is_some_and(|frame| frame.request.key.slice == expected)
                    {
                        return rendered
                            .shapes
                            .iter()
                            .filter_map(|shape| match &shape.shape {
                                Shape::Circle(circle)
                                    if circle.radius == 5.0 && circle.fill == CANVAS =>
                                {
                                    Some(circle.center)
                                }
                                _ => None,
                            })
                            .min_by(|a, b| a.x.total_cmp(&b.x))
                            .unwrap();
                    }
                    assert!(
                        Instant::now() < deadline,
                        "axial plane did not finish rendering"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        let pivot = displayed_pivot(&mut viewer, &mut run);
        let initial = viewer.cross;
        let other = pivot - vec2(50.0, 45.0);
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        for events in [
            vec![Event::PointerMoved(other)],
            vec![pointer(other, true)],
            vec![pointer(other, false)],
        ] {
            let _ = run(&mut viewer, events);
        }
        assert_eq!(viewer.cross, initial);

        let drag_end = other + vec2(12.0, 16.0);
        for events in [
            vec![pointer(other, true)],
            vec![Event::PointerMoved(drag_end)],
            vec![pointer(drag_end, false)],
        ] {
            let _ = run(&mut viewer, events);
        }
        let normal = viewer.oblique.normal(Plane::Axial);
        assert!(viewer.cross.abs_diff_eq(initial + normal, 1e-4));
        let scrolled = viewer.cross;
        let pivot = displayed_pivot(&mut viewer, &mut run);

        let destination = pivot - vec2(30.0, 20.0);
        for events in [
            vec![Event::PointerMoved(pivot)],
            vec![pointer(pivot, true)],
            vec![Event::PointerMoved(destination)],
            vec![pointer(destination, false)],
        ] {
            let _ = run(&mut viewer, events);
        }
        let moved = viewer.cross - scrolled;
        assert!(moved.length() > 0.02);
        assert!(moved.dot(normal).abs() < 1e-4);
    }

    #[test]
    fn left_drag_scrolls_standalone_coronal_and_sagittal_projections() {
        for plane in [Plane::Coronal, Plane::Sagittal] {
            let ctx = Context::default();
            let mut viewer = Viewer::new(
                &eframe::CreationContext::_new_kittest(ctx.clone()),
                Vec::new(),
            );
            let series = spatial_test_series();
            viewer.present_primary(&ctx, series.clone(), false, true);
            viewer.volume = Some(Arc::new(series.volume().unwrap()));
            viewer.select_layout(Layout::Plane(plane));
            let initial = viewer.cross;
            let axis = plane.axes().2;
            let step = viewer.volume.as_ref().unwrap().step(axis);
            let mut frame = eframe::Frame::_new_kittest();
            let start = pos2(680.0, 290.0);
            let end = start + vec2(0.0, 25.0);
            let pointer = |pos, pressed| Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            };
            for events in [
                Vec::new(),
                vec![Event::PointerMoved(start)],
                vec![pointer(start, true)],
                vec![Event::PointerMoved(end)],
                vec![pointer(end, false)],
            ] {
                let _ = ctx.run(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 650.0))),
                        events,
                        ..Default::default()
                    },
                    |ctx| eframe::App::update(&mut viewer, ctx, &mut frame),
                );
            }
            assert!(
                viewer
                    .cross
                    .abs_diff_eq(initial + Vec3::AXES[axis] * 2.0 * step, 1e-4)
            );
        }
    }

    #[test]
    fn tool_shortcuts_match_physical_letters_and_exact_modifiers() {
        let run = |key, physical_key, modifiers| {
            let context = Context::default();
            let mut selected = None;
            let _ = context.run(
                RawInput {
                    events: vec![Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    modifiers,
                    ..RawInput::default()
                },
                |ctx| selected = tool_shortcut(ctx),
            );
            selected
        };
        assert!(run(Key::A, None, Modifiers::ALT) == Some(Tool::Cobb));
        assert!(run(Key::Z, None, Modifiers::ALT) == Some(Tool::Loupe));
        assert!(run(Key::Z, None, Modifiers::CTRL).is_none());
        assert!(run(Key::O, Some(Key::P), Modifiers::NONE) == Some(Tool::Pan));
        assert!(run(Key::S, None, Modifiers::NONE) == Some(Tool::Scroll));
    }

    #[test]
    fn theme_switch_preserves_loaded_images_and_reconstruction_textures() {
        let ctx = Context::default();
        let mut viewer = Viewer::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            Vec::new(),
        );
        let series = spatial_test_series();
        viewer.present_primary(&ctx, series.clone(), false, true);
        let volume = Arc::new(series.volume().unwrap());
        viewer.cross = volume.center();
        viewer.volume = Some(volume);
        viewer.hide_support = false;
        viewer.calibrated_volume = true;
        let baseline = theme::chrome(&ctx);
        let light = theme::Manager::load()
            .entry("voxel-light")
            .unwrap()
            .theme
            .palette();
        let draw = |viewer: &mut Viewer| {
            let mut frame = eframe::Frame::_new_kittest();
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0))),
                    ..Default::default()
                },
                |ctx| eframe::App::update(viewer, ctx, &mut frame),
            )
        };

        // Each mode publishes a medical texture using existing source, MPR and CPU DVR/MIP code.
        for (layout, style) in [
            (Layout::Source, RenderStyle::Vr),
            (Layout::Mpr, RenderStyle::Vr),
            (Layout::Combined, RenderStyle::Mip),
            (Layout::Volume, RenderStyle::Vr),
        ] {
            theme::apply(&ctx, baseline, true, false);
            viewer.select_layout(layout);
            viewer.style = style;
            let ids =
                |viewer: &Viewer| {
                    let mut ids = Vec::new();
                    if layout == Layout::Source
                        && let Some(displayed) = &viewer.source.displayed
                    {
                        ids.push(displayed.texture.id());
                    }
                    if matches!(layout, Layout::Mpr | Layout::Combined) {
                        ids.extend(viewer.mpr.iter().filter_map(|pane| {
                            pane.frame.as_ref().map(|frame| frame.texture.id())
                        }));
                    }
                    if layout.volume()
                        && let Some(tex) = &viewer.vr_texture
                    {
                        ids.push(tex.id());
                    }
                    ids
                };
            let count = match layout {
                Layout::Mpr => 3,
                Layout::Combined => 4,
                _ => 1,
            };
            let stop = Instant::now() + Duration::from_secs(8);
            while Instant::now() < stop {
                let _ = draw(&mut viewer);
                if ids(&viewer).len() == count
                    && !viewer.rendering
                    && viewer.mpr.iter().all(|pane| !pane.pending)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let original = ids(&viewer);
            assert_eq!(original.len(), count);
            let generation = viewer.generation;
            let projection = viewer.projection();
            let window = viewer.source.window;
            theme::apply(&ctx, light, false, false);
            let output = draw(&mut viewer);
            assert_eq!(ctx.theme(), Theme::Light);
            assert_eq!(viewer.generation, generation);
            assert!(viewer.projection() == projection);
            assert_eq!(viewer.source.window, window);
            assert_eq!(ids(&viewer), original);
            assert!(
                output
                    .textures_delta
                    .set
                    .iter()
                    .all(|(id, _)| !original.contains(id))
            );
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|shape| matches!(&shape.shape, Shape::Rect(rect) if rect.fill == CANVAS))
            );
        }
    }

    #[test]
    fn light_system_theme_keeps_the_dark_viewer_palette() {
        let ctx = Context::default();
        theme::apply(&ctx, theme::chrome(&ctx), true, false);
        let _ = ctx.run(
            RawInput {
                system_theme: Some(Theme::Light),
                ..Default::default()
            },
            |ctx| {
                assert_eq!(ctx.system_theme(), Some(Theme::Light));
                assert_eq!(ctx.theme(), Theme::Dark);
                assert_eq!(ctx.style().visuals.text_color(), TEXT);
                assert_eq!(ctx.style().visuals.weak_text_color(), MUTED);
                assert_eq!(
                    ctx.style().visuals.text_edit_bg_color(),
                    ctx.style().visuals.extreme_bg_color
                );
            },
        );
    }

    #[test]
    fn number_keys_select_presets_only_when_the_viewer_can_use_them() {
        let run = |key, calibrated, text_focused, modifiers| {
            let ctx = Context::default();
            let mut selected = None;
            let _ = ctx.run(
                RawInput {
                    modifiers,
                    events: vec![Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    ..Default::default()
                },
                |ctx| {
                    if text_focused {
                        let id = Id::new("test_input");
                        TextEdit::store_state(ctx, id, Default::default());
                        ctx.memory_mut(|memory| memory.request_focus(id));
                    }
                    selected = preset_shortcut(ctx, calibrated);
                },
            );
            selected
        };
        for (key, expected) in PRESET_KEYS.into_iter().zip(Preset::ALL) {
            assert_eq!(run(key, true, false, Modifiers::NONE), Some(expected));
        }
        assert_eq!(run(Key::Num1, false, false, Modifiers::NONE), None);
        assert_eq!(
            run(Key::Num6, false, false, Modifiers::NONE),
            Some(Preset::Gray)
        );
        assert_eq!(run(Key::Num1, true, true, Modifiers::NONE), None);
        assert_eq!(run(Key::Num1, true, false, Modifiers::CTRL), None);
    }
}
