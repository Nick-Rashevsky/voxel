use crate::{
    dicom::{Frame, Series},
    i18n::tr,
    volume::{Volume, Window},
};
use eframe::egui::{ColorImage, Context, Pos2, Rect, TextureHandle, TextureOptions, Vec2, vec2};
use glam::Vec3;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Grid {
    #[default]
    Single,
    SideBySide,
    Stacked,
    Quad,
    Nine,
}

impl Grid {
    #[cfg(target_os = "android")]
    pub const ALL: [Self; 4] = [Self::Single, Self::SideBySide, Self::Stacked, Self::Quad];
    #[cfg(not(target_os = "android"))]
    pub const ALL: [Self; 5] = [Self::Single, Self::SideBySide, Self::Stacked, Self::Quad, Self::Nine];

    fn dimensions(self) -> (usize, usize) {
        match self {
            Self::Single => (1, 1),
            Self::SideBySide => (2, 1),
            Self::Stacked => (1, 2),
            Self::Quad => (2, 2),
            Self::Nine => (3, 3),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "1 × 1",
            Self::SideBySide => "2 × 1",
            Self::Stacked => "1 × 2",
            Self::Quad => "2 × 2",
            Self::Nine => "3 × 3",
        }
    }

    pub fn len(self) -> usize {
        let (columns, rows) = self.dimensions();
        columns * rows
    }

    pub fn rect(self, bounds: Rect, slot: usize) -> Rect {
        let (columns, rows) = self.dimensions();
        let gap = 5.0;
        let size = vec2(
            (bounds.width() + gap) / columns as f32 - gap,
            (bounds.height() + gap) / rows as f32 - gap,
        );
        let origin = bounds.min
            + vec2(
                (slot % columns) as f32 * (size.x + gap),
                (slot / columns) as f32 * (size.y + gap),
            );
        Rect::from_min_size(origin, size)
    }
}

pub(crate) const MAX_VIEWPORTS: usize = 9;

#[derive(Clone, Copy)]
pub struct ImageTransform {
    pub scale: f32,
    pub offset: Vec2,
}

impl Default for ImageTransform {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset: Vec2::ZERO,
        }
    }
}

impl ImageTransform {
    pub fn bounds(self, base: Rect) -> Rect {
        Rect::from_center_size(base.center() + self.offset, base.size() * self.scale)
    }

    pub fn zoom_at(&mut self, base: Rect, anchor: Pos2, scale: f32) {
        let anchor = anchor - base.center();
        self.offset = anchor + (self.offset - anchor) * (scale / self.scale);
        self.scale = scale;
    }
}

type FrameResult = Result<Arc<Frame>, String>;
type FrameQueue = mpsc::Receiver<(usize, FrameResult, Duration)>;

const DECODED_CACHE_FRAMES: usize = 12;
const DECODED_CACHE_BYTES: usize = 48 * 1024 * 1024;
const LINK_PREVIEW_SECONDS: f64 = 0.12;

fn frame_bytes(frame: &Frame) -> usize {
    frame.dimensions[0]
        .saturating_mul(frame.dimensions[1])
        .saturating_mul(4)
}

#[derive(Default)]
struct FrameReader {
    demand: Option<FrameQueue>,
    prefetch: Option<FrameQueue>,
    ready: VecDeque<(usize, FrameResult)>,
    target: Arc<AtomicUsize>,
    #[cfg(not(target_os = "android"))]
    memory_check: Option<std::time::Instant>,
    #[cfg(not(target_os = "android"))]
    pressure: bool,
    #[cfg(not(target_os = "android"))]
    last_query: Option<usize>,
    #[cfg(not(target_os = "android"))]
    hits: u64,
    #[cfg(not(target_os = "android"))]
    misses: u64,
    #[cfg(not(target_os = "android"))]
    last_decode_ms: Option<f64>,
}

impl FrameReader {
    #[cfg(target_os = "android")]
    fn between(&self, shown: usize, target: usize) -> Option<(usize, FrameResult)> {
        let toward = |index: usize| {
            if shown < target {
                (shown + 1..=target).contains(&index)
            } else {
                (target..shown).contains(&index)
            }
        };
        self.ready
            .iter()
            .filter(|(index, result)| toward(*index) && result.is_ok())
            .min_by_key(|(index, _)| index.abs_diff(target))
            .map(|(index, result)| (*index, result.clone()))
    }

    fn poll(&mut self) {
        for queue in [&mut self.prefetch, &mut self.demand] {
            let Some(rx) = queue.as_ref() else {
                continue;
            };
            loop {
                match rx.try_recv() {
                    Ok((number, result, elapsed)) => {
                        #[cfg(not(target_os = "android"))]
                        if number == self.target.load(Ordering::Relaxed) {
                            self.last_decode_ms = Some(elapsed.as_secs_f64() * 1000.0);
                        }
                        #[cfg(target_os = "android")]
                        let _ = elapsed;
                        self.ready.retain(|(index, _)| *index != number);
                        self.ready.push_front((number, result));
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        *queue = None;
                        break;
                    }
                }
            }
        }
        let mut bytes = 0_usize;
        let keep = self
            .ready
            .iter()
            .take(DECODED_CACHE_FRAMES)
            .take_while(|(_, result)| {
                bytes = bytes.saturating_add(result.as_ref().map_or(0, |frame| frame_bytes(frame)));
                bytes <= DECODED_CACHE_BYTES
            })
            .count()
            .max(1);
        self.ready.truncate(keep);
    }

    fn get(
        &mut self,
        ctx: &Context,
        number: usize,
        frames: &[Frame],
        step: isize,
    ) -> Option<FrameResult> {
        self.target.store(number, Ordering::Relaxed);
        self.poll();
        #[cfg(not(target_os = "android"))]
        let allow_speculation = {
            let now = std::time::Instant::now();
            if self
                .memory_check
                .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(500))
            {
                let needed = frame_bytes(&frames[number]).saturating_mul(DECODED_CACHE_FRAMES);
                self.pressure =
                    crate::dicom::memory::available_memory().is_some_and(|ram| ram < needed);
                self.memory_check = Some(now);
            }
            if self.pressure {
                self.prefetch = None;
                self.ready.retain(|(index, _)| index.abs_diff(number) <= 1);
            }
            !self.pressure
        };
        #[cfg(target_os = "android")]
        let allow_speculation = true;
        let result = self
            .ready
            .iter()
            .position(|(index, _)| *index == number)
            .map(|pos| {
                let entry = self.ready.remove(pos).unwrap();
                let result = entry.1.clone();
                self.ready.push_front(entry);
                result
            });
        #[cfg(not(target_os = "android"))]
        if self.last_query != Some(number) {
            self.last_query = Some(number);
            self.hits += u64::from(result.as_ref().is_some_and(Result::is_ok));
            self.misses += u64::from(result.is_none());
        }
        if result.is_none() && self.demand.is_none() {
            // A slow speculative read must not delay a jump or change of direction.
            self.demand = Some(self.start(ctx, number, vec![(number, frames[number].clone())]));
        }
        if allow_speculation
            && self.prefetch.is_none()
            && result.as_ref().is_some_and(Result::is_ok)
        {
            let mut jobs = Vec::new();
            let direction = step.signum();
            for offset in [
                step,
                direction,
                2 * step,
                2 * direction,
                -direction,
                3 * direction,
            ] {
                if let Some(next) = number.checked_add_signed(offset)
                    && let Some(frame) = frames.get(next)
                    && frame.prefetchable()
                    && frame_bytes(frame) <= DECODED_CACHE_BYTES / DECODED_CACHE_FRAMES
                    && !jobs.iter().any(|(index, _)| *index == next)
                    && !self.ready.iter().any(|(index, _)| *index == next)
                {
                    jobs.push((next, frame.clone()));
                }
            }
            if !jobs.is_empty() {
                self.prefetch = Some(self.start(ctx, number, jobs));
            }
        }
        result
    }

    fn start(&self, ctx: &Context, number: usize, jobs: Vec<(usize, Frame)>) -> FrameQueue {
        let target = Arc::clone(&self.target);
        let context = ctx.clone();
        let language = crate::i18n::Language::current();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            language.activate();
            for (index, frame) in jobs {
                let requested = target.load(Ordering::Relaxed);
                if requested != number && requested != index {
                    break;
                }
                let decode_start = std::time::Instant::now();
                let result = frame
                    .materialize_shared()
                    .map_err(|error| format!("{error:#}"));
                if tx.send((index, result, decode_start.elapsed())).is_err() {
                    return;
                }
                if index == target.load(Ordering::Relaxed) {
                    context.request_repaint();
                }
            }
            drop(tx);
            context.request_repaint();
        });
        rx
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct SourceRequest {
    pub index: usize,
    pub window: Window,
    pub overlay: u64,
    pub thickness: f32,
    pub limit: usize,
}

#[cfg(not(target_os = "android"))]
impl SourceRequest {
    fn same_rendering(self, other: Self) -> bool {
        Self {
            index: other.index,
            ..self
        } == other
    }
}

#[cfg(not(target_os = "android"))]
#[derive(Default)]
pub(crate) struct SourcePixels {
    entries: std::sync::Mutex<SourcePixelEntries>,
}

#[cfg(not(target_os = "android"))]
#[derive(Default)]
struct SourcePixelEntries {
    cache: VecDeque<SourcePixelEntry>,
    governor: crate::volume_engine::governor::Governor,
    checked: Option<std::time::Instant>,
}

#[cfg(not(target_os = "android"))]
struct SourcePixelEntry {
    series: std::sync::Weak<Series>,
    request: SourceRequest,
    bytes: usize,
    image: Arc<std::sync::OnceLock<Arc<ColorImage>>>,
}

#[cfg(not(target_os = "android"))]
impl SourcePixels {
    pub fn get(
        &self, series: &Arc<Series>, request: SourceRequest, size: [usize; 2],
        render: impl FnOnce() -> ColorImage,
    ) -> Arc<ColorImage> {
        use crate::volume_engine::governor::Pressure;
        let bytes = size[0].saturating_mul(size[1]).saturating_mul(4);
        let budget = DECODED_CACHE_BYTES;
        if bytes > budget / 3 {
            return Arc::new(render());
        }
        let entry = {
            let series = Arc::downgrade(series);
            let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = std::time::Instant::now();
            if entries.checked.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(500)) {
                entries.governor.observe(crate::dicom::memory::available_memory(), budget, now);
                entries.checked = Some(now);
            }
            if entries.governor.pressure >= Pressure::High {
                entries.cache.clear();
                None
            } else if let Some(index) = entries.cache.iter().position(|entry| {
                entry.series.ptr_eq(&series) && entry.request == request
            }) {
                let entry = entries.cache.remove(index).unwrap();
                let image = Arc::clone(&entry.image);
                entries.cache.push_front(entry);
                Some(image)
            } else {
                entries.cache.retain(|entry| entry.series.strong_count() > 0);
                let mut used = entries.cache.iter().map(|entry| entry.bytes).sum::<usize>();
                while entries.cache.len() >= DECODED_CACHE_FRAMES || used + bytes > budget {
                    used -= entries.cache.pop_back().expect("nonempty bounded cache").bytes;
                }
                let image = Arc::new(std::sync::OnceLock::new());
                entries.cache.push_front(SourcePixelEntry {
                    series, request, bytes, image: image.clone(),
                });
                Some(image)
            }
        };
        match entry {
            Some(image) => Arc::clone(image.get_or_init(|| Arc::new(render()))),
            None => Arc::new(render()),
        }
    }
}

#[cfg(not(target_os = "android"))]
struct PreparedSource {
    request: SourceRequest,
    frame: Arc<Frame>,
    pixels: Arc<ColorImage>,
    revision: usize,
    slab: Option<Arc<Volume>>,
    elapsed: Duration,
}

#[cfg(not(target_os = "android"))]
#[derive(Default, serde::Serialize)]
pub(crate) struct SourceStats {
    pub targets: u64,
    pub superseded_targets: u64,
    pub progress_updates: u64,
    pub starts: u64,
    pub discarded: u64,
    pub finished: u64,
    pub prefetch_hits: u64,
    pub cache_misses: u64,
    pub last_decode_ms: Option<f64>,
    pub last_prepare_ms: Option<f64>,
    pub last_upload_submit_ms: Option<f64>,
    pub last_input_to_texture_ms: Option<f64>,
}

pub struct DisplayedFrame {
    pub index: usize,
    pub texture: TextureHandle,
    pub window: Window,
    pub thickness: f32,
    #[cfg(not(target_os = "android"))]
    pub(crate) frame_data: Option<Arc<Frame>>,
    overlay: u64,
    preview: bool,
}

pub struct SliceView {
    pub frame: usize,
    pub window: Window,
    pub rotation: f32,
    pub inverted: bool,
    pub transform: ImageTransform,
    pub thickness: f32,
    pub slab_volume: Option<Arc<Volume>>,
    pub displayed: Option<DisplayedFrame>,
    pub drag_steps: i32,
    frames: FrameReader,
    read_step: isize,
    #[cfg(not(target_os = "android"))]
    preparation: Option<mpsc::Receiver<Option<PreparedSource>>>,
    #[cfg(not(target_os = "android"))]
    prepare_revision: Arc<AtomicUsize>,
    #[cfg(not(target_os = "android"))]
    source_stats: SourceStats,
    #[cfg(not(target_os = "android"))]
    last_request: Option<std::time::Instant>,
    #[cfg(not(target_os = "android"))]
    wanted_source: Option<SourceRequest>,
    #[cfg(not(target_os = "android"))]
    source_direction: std::cmp::Ordering,
    #[cfg(not(target_os = "android"))]
    source_continues: bool,
    #[cfg(not(target_os = "android"))]
    restart_index: Option<usize>,
}

#[derive(Clone, Copy)]
pub struct SlicePosition {
    frame: usize,
    window: Window,
    rotation: f32,
    inverted: bool,
    transform: ImageTransform,
    thickness: f32,
}

impl Default for SliceView {
    fn default() -> Self {
        Self {
            frame: 0,
            window: Window::linear(40.0, 120.0),
            rotation: 0.0,
            inverted: false,
            transform: ImageTransform::default(),
            thickness: 0.0,
            slab_volume: None,
            displayed: None,
            drag_steps: 0,
            frames: FrameReader::default(),
            read_step: 1,
            #[cfg(not(target_os = "android"))]
            preparation: None,
            #[cfg(not(target_os = "android"))]
            prepare_revision: Arc::new(AtomicUsize::new(0)),
            #[cfg(not(target_os = "android"))]
            source_stats: SourceStats::default(),
            #[cfg(not(target_os = "android"))]
            last_request: None,
            #[cfg(not(target_os = "android"))]
            wanted_source: None,
            #[cfg(not(target_os = "android"))]
            source_direction: std::cmp::Ordering::Equal,
            #[cfg(not(target_os = "android"))]
            source_continues: false,
            #[cfg(not(target_os = "android"))]
            restart_index: None,
        }
    }
}

impl SliceView {
    pub fn new(series: &Series) -> Self {
        Self {
            frame: series.frames.len() / 2,
            window: series.window,
            ..Self::default()
        }
    }

    pub fn set_frame(&mut self, frame: usize) {
        if self.frame != frame {
            self.read_step = (frame as isize - self.frame as isize).clamp(-16, 16);
            self.frames.target.store(frame, Ordering::Relaxed);
            self.frame = frame;
            #[cfg(not(target_os = "android"))]
            { self.last_request = Some(std::time::Instant::now()); }
        }
    }

    pub fn linked_preview_frame(&self) -> usize {
        let Some(shown) = self.displayed.as_ref().map(|image| image.index) else {
            return self.frame;
        };
        // Present real slices while catching up without queuing a long jump.
        match shown.cmp(&self.frame) {
            std::cmp::Ordering::Less => (shown + 1).max(self.frame.saturating_sub(2)),
            std::cmp::Ordering::Greater => (shown - 1).min(self.frame.saturating_add(2)),
            std::cmp::Ordering::Equal => self.frame,
        }
    }

    pub fn read_frame(
        &mut self,
        ctx: &Context,
        frames: &[Frame],
        scrubbing: bool,
        preview_frame: usize,
    ) -> Option<(usize, FrameResult)> {
        let current = self.frames.get(ctx, self.frame, frames, self.read_step);
        if let Some(result) = current {
            #[cfg(target_os = "android")]
            if preview_frame != self.frame
                && result.is_ok()
                && let Some((index, frame)) = self
                    .frames
                    .ready
                    .iter()
                    .find(|(index, frame)| *index == preview_frame && frame.is_ok())
            {
                return Some((*index, frame.clone()));
            }
            return Some((self.frame, result));
        }
        #[cfg(not(target_os = "android"))]
        let _ = (scrubbing, preview_frame);
        #[cfg(target_os = "android")]
        if scrubbing && let Some(shown) = &self.displayed {
            return self.frames.between(shown.index, self.frame);
        }
        None
    }

    pub fn waiting_for_frame(&self, frame: &Frame) -> bool {
        frame.deferred()
            && self
                .displayed
                .as_ref()
                .is_none_or(|image| image.index != self.frame)
            && !self
                .frames
                .ready
                .iter()
                .any(|(index, result)| *index == self.frame && result.is_err())
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn set_source_request(&mut self, request: SourceRequest) {
        use std::cmp::Ordering::{Equal, Greater, Less};

        if self.wanted_source == Some(request) {
            return;
        }

        let previous = self.wanted_source.replace(request);
        let same_rendering = previous.is_some_and(|previous| previous.same_rendering(request));
        let direction = previous.map_or(Equal, |previous| {
            request.index.cmp(&previous.index)
        });
        let unfinished = previous.is_some_and(|previous| {
            self.displayed.as_ref().is_none_or(|image| {
                image.index != previous.index
                    || image.window != previous.window
                    || image.overlay != previous.overlay
                    || image.thickness != previous.thickness
            })
        });
        // A single jump requests its exact destination. Consecutive movement
        // in one direction while work is pending can display a forward result.
        self.source_continues = same_rendering
            && direction != Equal
            && direction == self.source_direction
            // The previous target can still be in the decoder. Waiting for
            // an RGBA job here starves paged series when input outruns decode.
            && unfinished;
        let reverses = matches!(
            (self.source_direction, direction),
            (Less, Greater) | (Greater, Less)
        );
        // A jump can be followed by a drag back before its first image arrives.
        // In that case the old display is ahead of the entire new run. Only
        // accept a first step from the new generation, within the new run.
        if !self.source_continues {
            self.restart_index = (same_rendering && reverses && unfinished)
                .then_some(request.index);
        }
        if !same_rendering || reverses {
            self.prepare_revision.fetch_add(1, Ordering::Relaxed);
        }
        self.source_direction = direction;
        self.source_stats.targets += 1;
        self.source_stats.superseded_targets += u64::from(unfinished);
        self.last_request = Some(std::time::Instant::now());
    }

    #[cfg(not(target_os = "android"))]
    fn advances_toward_target(&self, finished: usize, target: usize) -> bool {
        use std::cmp::Ordering;

        if !self.source_continues {
            return false;
        }
        if let (Some(first), Some(shown)) = (self.restart_index, &self.displayed)
            && target.abs_diff(finished) < target.abs_diff(shown.index)
            && ((first..target).contains(&finished) || (target < finished && finished <= first))
        {
            return true;
        }
        match self.source_direction {
            Ordering::Greater => {
                finished < target && self.displayed.as_ref().is_none_or(|image| image.index < finished)
            }
            Ordering::Less => {
                finished > target && self.displayed.as_ref().is_none_or(|image| image.index > finished)
            }
            Ordering::Equal => false,
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn update_source_target(&mut self, ctx: &Context, request: SourceRequest) {
        self.set_source_request(request);
        let Some(result) = self.preparation.as_ref().map(|queue| queue.try_recv()) else {
            return;
        };
        match result {
            Ok(Some(prepared)) => {
                self.preparation = None;
                let index = prepared.request.index;
                let exact = prepared.request == request;
                let current_epoch = self.prepare_revision.load(Ordering::Relaxed);
                let admissible = prepared.revision == current_epoch
                    && (exact
                        || prepared.request.same_rendering(request)
                            && self.advances_toward_target(index, request.index));
                if !admissible {
                    self.source_stats.discarded += 1;
                    // The slab volume is immutable and this view still owns the same series.
                    if request.thickness > 0.0 && self.slab_volume.is_none() {
                        self.slab_volume = prepared.slab;
                    }
                    return;
                }
                self.source_stats.finished += 1;
                self.source_stats.progress_updates += u64::from(!exact);
                self.source_stats.prefetch_hits = self.frames.hits;
                self.source_stats.cache_misses = self.frames.misses;
                self.source_stats.last_decode_ms = self.frames.last_decode_ms;
                if request.thickness > 0.0 && prepared.slab.is_none() {
                    self.thickness = 0.0;
                }
                self.source_stats.last_prepare_ms = Some(prepared.elapsed.as_secs_f64() * 1000.0);
                let start = std::time::Instant::now();
                self.publish_texture(ctx, index, prepared.pixels, request.overlay, false);
                self.slab_volume = prepared.slab;
                let image = self.displayed.as_mut().expect("published image");
                image.frame_data = Some(prepared.frame);
                self.source_stats.last_upload_submit_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
                if exact {
                    self.source_stats.last_input_to_texture_ms = self
                        .last_request
                        .map(|at| at.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Ok(None) => {
                self.preparation = None;
                self.source_stats.discarded += 1;
            }
            Err(mpsc::TryRecvError::Disconnected) => self.preparation = None,
            Err(mpsc::TryRecvError::Empty) => (),
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn preparation_frame(
        &self,
        request: SourceRequest,
        requested: &Frame,
        reading: Option<&(usize, FrameResult)>,
    ) -> Option<(SourceRequest, Arc<Frame>)> {
        if self.preparation.is_some()
            || !self.needs_texture(request.index, request.overlay, false)
        {
            return None;
        }
        // Clone resident data only when starting work. In particular Rgb owns
        // a Vec, so cloning on every idle/repaint pass copied a whole image.
        if !requested.deferred() {
            return Some((request, Arc::new(requested.clone())));
        }
        if let Some((index, result)) = reading {
            let frame = result.as_ref().ok()?;
            return (*index == request.index).then(|| (request, Arc::clone(frame)));
        }
        self.progress_frame(request)
    }

    #[cfg(not(target_os = "android"))]
    fn progress_frame(&self, request: SourceRequest) -> Option<(SourceRequest, Arc<Frame>)> {
        // get() has already scheduled the exact target. Only real native
        // slices can advance the display. Publication rechecks the generation
        // and rendering parameters without changing wanted_source or Link.
        let target = request.index;
        let (index, frame) = self.frames.ready.iter()
            .filter_map(|(i, result)| Some((*i, result.as_ref().ok()?)))
            .filter(|(i, _)| self.advances_toward_target(*i, target))
            .min_by_key(|(i, _)| i.abs_diff(target))?;
        Some((SourceRequest { index, ..request }, Arc::clone(frame)))
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn prepare_source(
        &mut self, ctx: &Context, request: SourceRequest, frame: Arc<Frame>,
        render: impl FnOnce(&Frame) -> (Arc<ColorImage>, Option<Arc<Volume>>) + Send + 'static,
    ) {
        if self.preparation.is_some() || !self.needs_texture(request.index, request.overlay, false) {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        let pending = Arc::downgrade(&self.prepare_revision);
        let revision = self.prepare_revision.load(Ordering::Relaxed);
        self.preparation = Some(receiver);
        self.source_stats.starts += 1;
        rayon::spawn_fifo(move || {
            let prepared = pending.upgrade()
                .filter(|latest| latest.load(Ordering::Relaxed) == revision)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let (pixels, slab) = render(&frame);
                    PreparedSource { request, revision, frame, pixels, slab, elapsed: started.elapsed() }
                });
            if sender.send(prepared).is_ok() {
                repaint.request_repaint();
            }
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn source_stats(&self) -> (&SourceStats, usize) {
        (&self.source_stats, usize::from(self.preparation.is_some())+usize::from(self.frames.demand.is_some())+usize::from(self.frames.prefetch.is_some()))
    }

    pub fn needs_texture(&self, index: usize, overlay: u64, preview: bool) -> bool {
        self.displayed.as_ref().is_none_or(|image| {
            image.index != index
                || image.window != self.window
                || image.thickness != self.thickness
                || image.overlay != overlay
                || image.preview != preview
        })
    }

    pub fn publish_texture(
        &mut self,
        ctx: &Context,
        index: usize,
        rendering: impl Into<eframe::egui::ImageData>,
        overlay: u64,
        preview: bool,
    ) {
        let rendering = rendering.into();
        let texture = if let Some(image) = &mut self.displayed
            && image.texture.size() == rendering.size()
        {
            image
                .texture
                .set_partial([0, 0], rendering, TextureOptions::LINEAR);
            image.texture.clone()
        } else {
            ctx.load_texture("source", rendering, TextureOptions::LINEAR)
        };
        #[cfg(not(target_os = "android"))]
        {
            self.restart_index = None;
        }
        self.displayed = Some(DisplayedFrame {
            index,
            texture,
            overlay,
            #[cfg(not(target_os = "android"))]
            frame_data: None,
            window: self.window,
            thickness: self.thickness,
            preview,
        });
    }

    pub fn position(&self) -> SlicePosition {
        SlicePosition {
            frame: self.frame,
            window: self.window,
            rotation: self.rotation,
            inverted: self.inverted,
            transform: self.transform,
            thickness: self.thickness,
        }
    }

    pub fn restore(&mut self, position: SlicePosition, frames: usize) {
        self.set_frame(position.frame.min(frames - 1));
        self.window = position.window;
        self.rotation = position.rotation;
        self.inverted = position.inverted;
        self.transform = position.transform;
        self.thickness = position.thickness;
        self.slab_volume = None;
        self.displayed = None;
        #[cfg(not(target_os = "android"))]
        {
            self.preparation = None;
            self.wanted_source = None;
            self.source_direction = std::cmp::Ordering::Equal;
            self.source_continues = false;
            self.restart_index = None;
            self.prepare_revision.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct ComparisonPane {
    pub series: Arc<Series>,
    pub view: SliceView,
}

impl ComparisonPane {
    pub fn new(series: Arc<Series>) -> Self {
        let view = SliceView::new(&series);
        Self { series, view }
    }
}

struct StackPositions {
    by_frame: Vec<f32>,
    ordered: Vec<usize>,
    monotonic: bool,
}

impl StackPositions {
    fn bounds(&self) -> [f32; 2] {
        [
            self.by_frame[self.ordered[0]],
            self.by_frame[*self.ordered.last().unwrap()],
        ]
    }

    fn nearest(&self, position: f32) -> usize {
        let after = self
            .ordered
            .partition_point(|&index| self.by_frame[index] < position);
        let before = self.ordered[after.saturating_sub(1)];
        let after = self.ordered[after.min(self.ordered.len() - 1)];
        let closest = [before, after]
            .into_iter()
            .min_by(|&a, &b| {
                (self.by_frame[a] - position)
                    .abs()
                    .total_cmp(&(self.by_frame[b] - position).abs())
                    .then(a.cmp(&b))
            })
            .unwrap();
        // Multiple acquisitions can include a plane more than once. Keep a stable
        // target for that plane while scrolling either stack.
        let plane = self.by_frame[closest];
        let first = self
            .ordered
            .partition_point(|&index| self.by_frame[index] < plane);
        self.ordered[first]
    }
}

struct Anchor {
    frame: usize,
    count: usize,
    positions: Option<StackPositions>,
    reference: Option<String>,
    group: usize,
}

impl Anchor {
    fn new(series: &Series, frame: usize, positions: Option<StackPositions>, group: usize) -> Self {
        Self {
            frame,
            count: series.frames.len(),
            positions,
            reference: series.frame_of_reference.clone(),
            group,
        }
    }

    fn shares_coordinates(&self, other: &Self) -> bool {
        self.reference.is_some() && self.reference == other.reference
    }
}

pub struct Link {
    anchors: Vec<Option<Anchor>>,
    scroll: Option<(usize, f64)>,
}

impl Link {
    pub fn new<const N: usize>(series: [Option<(&Series, usize)>; N]) -> Result<Self, &'static str> {
        let normals = || {
            series
                .iter()
                .flatten()
                .filter(|(series, _)| series.frames.len() > 1)
                .flat_map(|(series, _)| series.frames.iter().filter_map(|frame| frame.geometry))
                .filter_map(|geo| geo.column.cross(geo.row).try_normalize())
        };
        let normal = normals().next();
        if normal.is_some_and(|normal| normals().any(|other| normal.dot(other).abs() < 0.995)) {
            return Err(tr(
                "Для Link нужны параллельные срезы",
                "Link requires parallel slices",
            ));
        }
        let anchors = series.into_iter().map(|item| {
            let (series, frame) = item.filter(|(series, _)| series.frames.len() > 1)?;
            let positions = normal.and_then(|normal| stack_positions(series, normal));
            Some(Anchor::new(series, frame, positions, 0))
        }).collect();
        Ok(Self {
            anchors,
            scroll: None,
        })
    }

    pub fn automatic<const N: usize>(series: [Option<(&Series, usize)>; N]) -> Option<Self> {
        let mut anchors: Vec<Option<Anchor>> = (0..N).map(|_| None).collect();
        for (group, candidate) in series.iter().enumerate() {
            let Some((reference, frame)) = *candidate else {
                continue;
            };
            if anchors[group].is_some() || reference.frames.len() < 2 {
                continue;
            }
            let Some(geometry) = reference.frames[frame].geometry else {
                continue;
            };
            let normal = geometry.column.cross(geometry.row).normalize_or_zero();
            let Some(positions) = stack_positions(reference, normal) else {
                continue;
            };
            let mut paired = false;
            for i in group + 1..series.len() {
                if anchors[i].is_some() {
                    continue;
                }
                let Some((other, index)) = series[i] else {
                    continue;
                };
                if !same_region(reference, other) {
                    continue;
                }
                let Some(other_positions) = stack_positions(other, normal) else {
                    continue;
                };
                if !overlaps(positions.bounds(), other_positions.bounds())
                    || ![geometry.column, geometry.row].into_iter().all(|axis| {
                        extent(reference, axis)
                            .zip(extent(other, axis))
                            .is_some_and(|(a, b)| overlaps(a, b))
                    })
                {
                    continue;
                }
                paired = true;
                anchors[i] = Some(Anchor::new(other, index, Some(other_positions), group));
            }
            if paired {
                anchors[group] = Some(Anchor::new(reference, frame, Some(positions), group));
            }
        }
        anchors.iter().any(Option::is_some).then_some(Self {
            anchors,
            scroll: None,
        })
    }

    pub fn label(&self) -> &'static str {
        let mut anchors = self.anchors.iter().flatten();
        let Some(first) = anchors.next() else { return tr("Связать", "Link"); };
        let aligned = first.positions.is_some() && anchors.all(|item|
            item.positions.is_some() && first.shares_coordinates(item));
        if aligned { tr("Связать · мм", "Link · mm") }
        else { tr("Связать · от опорных срезов", "Link · anchored") }
    }

    pub fn reference_slot(&self, slot: usize) -> Option<usize> {
        self.anchors.get(slot)?.as_ref().map(|anchor| anchor.group)
    }

    pub fn scroll_from(&mut self, slot: usize, now: f64) {
        if self.anchors.get(slot).is_some_and(Option::is_some) {
            self.scroll = Some((slot, now + LINK_PREVIEW_SECONDS));
        }
    }

    pub fn scroll_preview(&self, slot: usize, now: f64) -> Option<(Duration, bool)> {
        let (driver, until) = self.scroll?;
        let target = self.anchors.get(slot)?.as_ref()?;
        if now >= until || self.reference_slot(driver) != Some(target.group) {
            return None;
        }
        let following = slot != driver
            && target
                .positions
                .as_ref()
                .is_none_or(|positions| positions.monotonic);
        Some((Duration::from_secs_f64(until - now), following))
    }

    pub fn frames(&self, slot: usize, frame: usize) -> Vec<Option<usize>> {
        let Some(source) = self.anchors.get(slot).and_then(Option::as_ref) else {
            return vec![None; self.anchors.len()];
        };
        if frame >= source.count {
            return vec![None; self.anchors.len()];
        }
        self.anchors.iter().enumerate().map(|(target, anchor)| {
            let anchor = anchor.as_ref()?;
            if slot == target || source.group != anchor.group {
                return None;
            }
            match (&source.positions, &anchor.positions) {
                (Some(from), Some(to)) => {
                    let position = if source.shares_coordinates(anchor) {
                        from.by_frame[frame]
                    } else {
                        to.by_frame[anchor.frame] + from.by_frame[frame]
                            - from.by_frame[source.frame]
                    };
                    Some(to.nearest(position))
                }
                _ => Some(
                    (anchor.frame as isize + frame as isize - source.frame as isize)
                        .clamp(0, anchor.count as isize - 1) as usize,
                ),
            }
        }).collect()
    }
}

fn same_region(a: &Series, b: &Series) -> bool {
    a.key.study == b.key.study
        && a.modality == b.modality
        && a.frames.len() > 1
        && b.frames.len() > 1
        && match (&a.frame_of_reference, &b.frame_of_reference) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
}

fn stack_positions(series: &Series, normal: Vec3) -> Option<StackPositions> {
    let by_frame: Vec<_> = series
        .frames
        .iter()
        .map(|frame| {
            let geometry = frame.geometry?;
            let parallel = geometry
                .column
                .cross(geometry.row)
                .try_normalize()?
                .dot(normal)
                .abs();
            let position = geometry.origin.dot(normal);
            (parallel >= 0.995 && position.is_finite()).then_some(position)
        })
        .collect::<Option<_>>()?;
    if by_frame.len() < 2 {
        return None;
    }
    let mut ordered: Vec<_> = (0..by_frame.len()).collect();
    ordered.sort_by(|&a, &b| by_frame[a].total_cmp(&by_frame[b]).then(a.cmp(&b)));
    let monotonic = by_frame.is_sorted() || by_frame.iter().rev().is_sorted();
    let positions = StackPositions {
        by_frame,
        ordered,
        monotonic,
    };
    let [low, high] = positions.bounds();
    (high - low > 0.001).then_some(positions)
}

fn extent(series: &Series, axis: Vec3) -> Option<[f32; 2]> {
    let frame = series.frames.first()?;
    let geometry = frame.geometry?;
    let [width, height] = frame.dimensions;
    let origin = geometry.origin.dot(axis);
    let u = geometry.column.dot(axis) * geometry.spacing[0] * width as f32;
    let v = geometry.row.dot(axis) * geometry.spacing[1] * height as f32;
    Some([
        origin + u.min(0.0) + v.min(0.0),
        origin + u.max(0.0) + v.max(0.0),
    ])
}

fn overlaps(a: [f32; 2], b: [f32; 2]) -> bool {
    let [a0, a1] = [a[0].min(a[1]), a[0].max(a[1])];
    let [b0, b1] = [b[0].min(b[1]), b[0].max(b[1])];
    let overlap = a1.min(b1) - a0.max(b0);
    overlap > 0.0 && overlap >= 0.5 * (a1 - a0).min(b1 - b0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dicom::{Frame, Pixels},
        study::SeriesKey,
        volume::Geometry,
    };
    use glam::Vec3;

    fn series(positions: &[f32], row: Vec3) -> Series {
        let frames = positions
            .iter()
            .map(|&position| Frame {
                dimensions: [1, 1],
                pixels: Pixels::Gray(vec![0.0].into()),
                geometry: Some(Geometry {
                    origin: Vec3::Z * position,
                    column: Vec3::X,
                    row,
                    spacing: [1.0; 2],
                }),
                spacing: Some([1.0; 2]),
                thickness: None,
                inverse: false,
                window: None,
                hu: true,
                padding: None,
            })
            .collect();
        Series {
            incomplete: false,
            title: String::new(),
            study: String::new(),
            study_id: None,
            number: None,
            key: SeriesKey {
                study: String::new(),
                series: String::new(),
            },
            frame_of_reference: None,
            anatomy: String::new(),
            recorded: None,
            patient: Default::default(),
            modality: "CT".into(),
            frames,
            window: Window::linear(40.0, 400.0),
            fill: -1024.0,
            value_magnitude: 1024.0,
            frame_ms: 50.0,
        }
    }

    #[test]
    fn scrolling_keeps_the_published_slice_until_a_new_texture_is_ready() {
        use eframe::egui::Color32;

        let ctx = Context::default();
        let series = series(&[0.0, 2.0, 4.0, 6.0], Vec3::Y);
        let mut view = SliceView::new(&series);
        let image = |color| ColorImage::filled([1, 1], color);
        view.publish_texture(&ctx, 2, image(Color32::GRAY), 0, false);
        let first = view.displayed.as_ref().unwrap().texture.id();
        assert_eq!(view.displayed.as_ref().unwrap().index, 2);
        assert!(!view.needs_texture(view.frame, 0, false));

        view.set_frame(3);
        view.window = Window::linear(80.0, 600.0);
        assert!(view.needs_texture(view.frame, 0, false));
        let still_shown = view.displayed.as_ref().unwrap();
        assert_eq!(still_shown.index, 2);
        assert_eq!(still_shown.texture.id(), first);
        assert_eq!(still_shown.window, series.window);
        assert_eq!(view.read_step, 1);

        view.publish_texture(&ctx, 3, image(Color32::WHITE), 0, false);
        assert_eq!(view.displayed.as_ref().unwrap().index, 3);
        assert_eq!(view.displayed.as_ref().unwrap().texture.id(), first);
        assert_eq!(view.displayed.as_ref().unwrap().window, view.window);
        assert!(!view.needs_texture(view.frame, 0, false));
        view.set_frame(2);
        assert_eq!(view.read_step, -1);
        assert!(view.needs_texture(view.frame, 0, false));
    }

    #[test]
    fn touch_scrubbing_presents_ready_frames_towards_the_target() {
        let ctx = Context::default();
        let positions: Vec<_> = (0..10).map(|i| i as f32 * 2.0).collect();
        let series = series(&positions, Vec3::Y);
        let mut view = SliceView::new(&series);
        let image = || ColorImage::filled([2, 2], eframe::egui::Color32::GRAY);
        view.publish_texture(&ctx, 3, image(), 0, false);
        let (worker, rx) = mpsc::channel();
        view.frames.demand = Some(rx);
        for index in [1, 4, 6, 9] {
            worker
                .send((index, Ok(Arc::new(series.frames[index].clone())), Duration::ZERO))
                .unwrap();
        }

        view.set_frame(8);
        assert!(
            view.read_frame(&ctx, &series.frames, false, view.frame)
                .is_none()
        );
        if cfg!(not(target_os = "android")) {
            assert!(view.read_frame(&ctx, &series.frames, true, view.frame).is_none());
            assert_eq!(view.displayed.as_ref().unwrap().index, 3);
            return;
        }
        let (index, frame) = view
            .read_frame(&ctx, &series.frames, true, view.frame)
            .unwrap();
        assert_eq!(frame.unwrap().geometry.unwrap().origin.z, 12.0);
        assert_eq!(index, 6);
        view.publish_texture(&ctx, index, image(), 0, true);
        assert_eq!(view.frame, 8);

        view.set_frame(2);
        let (index, _) = view
            .read_frame(&ctx, &series.frames, true, view.frame)
            .unwrap();
        assert_eq!(index, 4);
        worker
            .send((2, Ok(Arc::new(series.frames[2].clone())), Duration::ZERO))
            .unwrap();
        let preview = view.linked_preview_frame();
        let (index, _) = view
            .read_frame(&ctx, &series.frames, true, preview)
            .unwrap();
        assert_eq!(index, 4);
        let (index, _) = view
            .read_frame(&ctx, &series.frames, false, view.frame)
            .unwrap();
        assert_eq!(index, 2);
        view.publish_texture(&ctx, index, image(), 0, false);
        assert!(!view.needs_texture(2, 0, false));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn obsolete_prepared_texture_cannot_replace_the_visible_frame() {
        let ctx = Context::default();
        let series = series(&[0.0, 1.0, 2.0], Vec3::Y);
        let mut view = SliceView::new(&series);
        let pixels = || ColorImage::filled([2, 2], eframe::egui::Color32::GRAY);
        view.publish_texture(&ctx, 0, pixels(), 0, false);
        let old = SourceRequest { index: 1, window: view.window, overlay: 0, thickness: 0.0, limit: 64 };
        let latest = SourceRequest { index: 2, ..old };
        view.set_source_request(old);
        let revision = view.prepare_revision.load(Ordering::Relaxed);
        let (sender, receiver) = mpsc::sync_channel(1);
        view.preparation = Some(receiver);
        sender.send(Some(PreparedSource {
            request: old, revision, frame: Arc::new(series.frames[1].clone()),
            pixels: Arc::new(pixels()), slab: None, elapsed: Duration::ZERO,
        })).unwrap();
        view.set_frame(2);
        view.update_source_target(&ctx, latest);
        assert_eq!(view.displayed.as_ref().unwrap().index, 0);
        view.prepare_source(&ctx, latest, Arc::new(series.frames[2].clone()),
            move |_| (Arc::new(pixels()), None));
        let started = std::time::Instant::now();
        while view.displayed.as_ref().unwrap().index != 2 {
            assert!(started.elapsed() < Duration::from_secs(2));
            view.update_source_target(&ctx, latest);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(view.source_stats().0.discarded, 1);
        assert_eq!(view.source_stats().0.finished, 1);
    }

    #[cfg(not(target_os = "android"))]
    fn pending_source(
        view: &mut SliceView,
        series: &Series,
        request: SourceRequest,
    ) -> (
        mpsc::SyncSender<Option<PreparedSource>>,
        Option<PreparedSource>,
    ) {
        let (sender, receiver) = mpsc::sync_channel(1);
        assert!(view.preparation.is_none());
        view.preparation = Some(receiver);
        let prepared = PreparedSource {
            request,
            revision: view.prepare_revision.load(Ordering::Relaxed),
            frame: Arc::new(series.frames[request.index].clone()),
            pixels: Arc::new(ColorImage::filled([2, 2], eframe::egui::Color32::GRAY)),
            slab: None,
            elapsed: Duration::ZERO,
        };
        (sender, Some(prepared))
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn source_burst_advances_only_toward_latest_target_and_reverses() {
        let ctx = Context::default();
        let series = series(&[0.0, 1.0, 2.0, 3.0, 4.0], Vec3::Y);
        let mut view = SliceView::new(&series);
        let request = SourceRequest {
            index: 0,
            window: view.window,
            overlay: 0,
            thickness: 0.0,
            limit: 64,
        };
        let at = |index| SourceRequest { index, ..request };
        let shown = |view: &SliceView| view.displayed.as_ref().unwrap().index;
        view.set_frame(0);
        view.set_source_request(at(0));
        let (sender, initial) = pending_source(&mut view, &series, at(0));
        sender.send(initial).unwrap();
        view.update_source_target(&ctx, at(0));
        assert_eq!(shown(&view), 0);

        view.set_frame(1);
        view.update_source_target(&ctx, at(1));
        let (sender, first) = pending_source(&mut view, &series, at(1));
        for index in 2..=4 {
            view.set_frame(index);
            view.update_source_target(&ctx, at(index));
            assert_eq!(view.source_stats().1, 1);
            assert_eq!(shown(&view), 0);
        }
        sender.send(first).unwrap();
        view.update_source_target(&ctx, at(4));
        assert_eq!(shown(&view), 1);
        assert_eq!(view.frame, 4);
        let frame = view.displayed.as_ref().unwrap().frame_data.as_ref().unwrap();
        assert_eq!(frame.geometry.unwrap().origin.z, 1.0);
        assert_eq!(view.source_stats().0.progress_updates, 1);
        assert_eq!(view.source_stats().1, 0);

        let (sender, last_forward) = pending_source(&mut view, &series, at(4));
        view.set_frame(0);
        view.update_source_target(&ctx, at(0));
        sender.send(last_forward).unwrap();
        view.update_source_target(&ctx, at(0));
        assert_eq!(shown(&view), 1);
        assert_eq!(view.source_stats().0.discarded, 1);
        let (sender, first_backward) = pending_source(&mut view, &series, at(0));
        sender.send(first_backward).unwrap();
        view.update_source_target(&ctx, at(0));
        view.update_source_target(&ctx, at(0));
        assert_eq!(shown(&view), 0);
        assert_eq!(view.source_stats().1, 0);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn source_rejects_pending_appearance_and_releases_work_on_restore_or_close() {
        let ctx = Context::default();
        let series = series(&[0.0, 1.0, 2.0], Vec3::Y);
        let mut view = SliceView::new(&series);
        let request = SourceRequest {
            index: 1,
            window: view.window,
            overlay: 0,
            thickness: 0.0,
            limit: 64,
        };
        view.set_source_request(SourceRequest {
            index: 0,
            ..request
        });
        view.set_source_request(request);
        let (sender, old) = pending_source(&mut view, &series, request);
        let latest = SourceRequest {
            index: 2,
            overlay: 1,
            ..request
        };
        view.update_source_target(&ctx, latest);
        sender.send(old).unwrap();
        view.update_source_target(&ctx, latest);
        assert!(view.displayed.is_none());
        assert_eq!(view.source_stats().0.discarded, 1);

        let (sender, prepared) = pending_source(&mut view, &series, latest);
        view.restore(view.position(), series.frames.len());
        assert!(sender.send(prepared).is_err());
        assert_eq!(view.source_stats().1, 0);

        view.set_source_request(latest);
        let (sender, prepared) = pending_source(&mut view, &series, latest);
        let epoch = Arc::downgrade(&view.prepare_revision);
        drop(view);
        assert!(sender.send(prepared).is_err());
        assert!(epoch.upgrade().is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn paged_burst_progresses_before_any_rgba_task_and_keeps_exact_target() {
        let ctx = Context::default();
        let series = series(&[0., 1., 2., 3., 4., 5., 6.], Vec3::Y);
        let mut view = SliceView::new(&series);
        let zero = SourceRequest {
            index: 0,
            window: view.window,
            overlay: 0,
            thickness: 0.,
            limit: 64,
        };
        let at = |index| SourceRequest { index, ..zero };
        view.set_frame(0);
        view.set_source_request(zero);
        let (sender, initial) = pending_source(&mut view, &series, zero);
        sender.send(initial).unwrap();
        view.update_source_target(&ctx, zero);
        for i in [1, 2, 6] {
            view.frames.ready.push_front((i, Ok(Arc::new(series.frames[i].clone()))));
        }
        view.set_frame(3);
        view.update_source_target(&ctx, at(3));
        assert!(view.progress_frame(at(3)).is_none());
        view.set_frame(4);
        view.update_source_target(&ctx, at(4));
        let (progress, frame) = view.progress_frame(at(4)).unwrap();
        assert_eq!(progress.index, 2);
        assert_eq!(frame.geometry.unwrap().origin.z, 2.);
        let (sender, partial) = pending_source(&mut view, &series, progress);
        sender.send(partial).unwrap();
        view.update_source_target(&ctx, at(4));
        assert_eq!(view.displayed.as_ref().unwrap().index, 2);
        assert_eq!(view.wanted_source.unwrap().index, 4);
        assert_eq!(view.frame, 4);
        assert!(view.progress_frame(at(4)).is_none());
        let (sender, done) = pending_source(&mut view, &series, at(4));
        sender.send(done).unwrap();
        view.update_source_target(&ctx, at(4));
        assert_eq!(view.displayed.as_ref().unwrap().index, 4);
        view.set_frame(0);
        view.update_source_target(&ctx, zero);
        assert!(view.progress_frame(zero).is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn jump_then_reverse_uses_only_new_run_until_first_publication() {
        let ctx = Context::default();
        for (start, jump, first, next, stale) in [(6, 0, 1, 3, 5), (0, 6, 5, 3, 1)] {
            let series = series(&[0., 1., 2., 3., 4., 5., 6.], Vec3::Y);
            let mut view = SliceView::new(&series);
            let window = view.window;
            let at = |index| SourceRequest { index, window, overlay: 0, thickness: 0., limit: 64 };
            view.set_frame(start);
            view.set_source_request(at(start));
            let (sender, initial) = pending_source(&mut view, &series, at(start));
            sender.send(initial).unwrap();
            view.update_source_target(&ctx, at(start));
            for i in [jump, first, next] {
                view.set_frame(i);
                view.update_source_target(&ctx, at(i));
            }
            for i in [jump, stale, first] {
                view.frames.ready.push_front((i, Ok(Arc::new(series.frames[i].clone()))));
            }
            let (request, _) = view.progress_frame(at(next)).unwrap();
            assert_eq!(request.index, first);
            let (sender, prepared) = pending_source(&mut view, &series, request);
            sender.send(prepared).unwrap();
            view.update_source_target(&ctx, at(next));
            assert_eq!(view.displayed.as_ref().unwrap().index, first);
            assert_eq!(view.frame, next);
            assert!(view.progress_frame(at(next)).is_none());
        }
    }

    #[test]
    fn background_frames_are_reusable_and_bounded() {
        let ctx = Context::default();
        let positions: Vec<_> = (0..16).map(|i| i as f32 * 2.0).collect();
        let series = series(&positions, Vec3::Y);
        let mut reader = FrameReader::default();
        for (index, frame) in series.frames.iter().enumerate() {
            let (tx, rx) = mpsc::channel();
            tx.send((index, Ok(Arc::new(frame.clone())), Duration::ZERO)).unwrap();
            drop(tx);
            reader.demand = Some(rx);
            reader.poll();
        }
        assert_eq!(reader.ready.len(), DECODED_CACHE_FRAMES);
        assert!(!reader.ready.iter().any(|(index, _)| *index == 0));
        let cached = reader.get(&ctx, 4, &series.frames, -1).unwrap().unwrap();
        assert_eq!(cached.geometry.unwrap().origin.z, 8.0);
        assert_eq!(reader.ready.front().unwrap().0, 4);
        assert!(reader.demand.is_none());

        let mut large = series.frames[0].clone();
        large.dimensions = [4096, 4096];
        let large = Arc::new(large);
        let (tx, rx) = mpsc::channel();
        tx.send((0, Ok(Arc::clone(&large)), Duration::ZERO)).unwrap();
        drop(tx);
        reader.demand = Some(rx);
        reader.poll();
        assert_eq!(reader.ready.len(), 1);
        assert!(Arc::ptr_eq(
            reader.ready.front().unwrap().1.as_ref().unwrap(),
            &large
        ));
    }

    #[test]
    fn frame_request_can_finish_while_speculation_is_still_in_flight() {
        let ctx = Context::default();
        let series = series(&[0.0, 2.0, 4.0, 6.0, 8.0], Vec3::Y);
        let mut reader = FrameReader::default();
        let (slow, rx) = mpsc::channel();
        reader.prefetch = Some(rx);
        assert!(reader.get(&ctx, 4, &series.frames, 4).is_none());
        let (index, frame, _) = reader
            .demand
            .as_ref()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(index, 4);
        assert_eq!(frame.unwrap().geometry.unwrap().origin.z, 8.0);
        assert!(reader.prefetch.is_some());
        drop(slow);
    }

    #[test]
    fn automatically_links_overlapping_series_in_patient_coordinates() {
        let mut a = series(&[0.0, 2.0, 4.0, 6.0], Vec3::Y);
        let mut b = series(&[8.0, 6.0, 4.0, 2.0], Vec3::Y);
        let mut different_reference = series(&[0.0, 2.0, 4.0, 6.0], Vec3::Y);
        let mut different_region = series(&[80.0, 82.0, 84.0, 86.0], Vec3::Y);
        for series in [&mut a, &mut b, &mut different_region] {
            series.frame_of_reference = Some("1.2.3".into());
        }
        different_reference.frame_of_reference = Some("1.2.4".into());
        let link = Link::automatic([
            Some((&a, 2)),
            Some((&b, 0)),
            Some((&different_reference, 1)),
            Some((&different_region, 0)),
        ])
        .unwrap();
        assert_eq!(link.frames(0, 2), [None, Some(2), None, None]);
        assert_eq!(link.frames(1, 1), [Some(3), None, None, None]);
    }

    #[test]
    fn aligns_238_and_634_slices_in_both_directions_without_using_frame_numbers() {
        let head_positions: Vec<_> = (0..238).map(|i| 12.0 + 1.2 * i as f32).collect();
        let mut bone_positions: Vec<_> = (0..634).rev().map(|i| 0.5 * i as f32).collect();
        bone_positions.swap(68, 421);
        bone_positions[510] = bone_positions[509];
        let mut head = series(&head_positions, Vec3::Y);
        let mut bone = series(&bone_positions, Vec3::Y);
        head.anatomy = "HEAD".into();
        bone.anatomy = "BRAIN".into();
        head.frame_of_reference = Some("1.2.3".into());
        bone.frame_of_reference = head.frame_of_reference.clone();
        let slots = [Some((&head, 30)), Some((&bone, 60)), None, None];
        for link in [Link::automatic(slots).unwrap(), Link::new(slots).unwrap()] {
            for (i, &position) in head_positions.iter().enumerate() {
                let target = link.frames(0, i)[1].unwrap();
                assert!((bone_positions[target] - position).abs() <= 0.51);
            }
            for (i, &position) in bone_positions.iter().enumerate() {
                let target = link.frames(1, i)[0].unwrap();
                let covered = position.clamp(head_positions[0], head_positions[237]);
                assert!((head_positions[target] - covered).abs() <= 0.61);
            }
        }
    }

    #[test]
    fn links_by_relative_distance_with_unequal_spacing_and_reversed_order() {
        let a = series(&[0.0, 4.0, 8.0, 12.0], Vec3::Y);
        let b = series(&[110.0, 108.0, 106.0, 104.0, 102.0], Vec3::Y);
        let link = Link::new([Some((&a, 1)), Some((&b, 2)), None, None]).unwrap();
        assert!(link.anchors[0].as_ref().unwrap().positions.is_some());
        assert_eq!(link.frames(0, 1)[1], Some(2));
        assert_eq!(link.frames(0, 2)[1], Some(0));
        assert_eq!(link.frames(1, 4)[0], Some(0));
        assert_eq!(link.frames(0, 3)[1], Some(0));
    }

    #[test]
    fn falls_back_to_frames_for_missing_geometry_and_rejects_perpendicular_planes() {
        let a = series(&[0.0, 2.0, 4.0, 6.0], Vec3::Y);
        let mut b = series(&[100.0, 101.0, 102.0, 103.0], Vec3::Y);
        b.frames[0].geometry = None;
        let link = Link::new([Some((&a, 1)), Some((&b, 2)), None, None]).unwrap();
        assert!(link.anchors[1].as_ref().unwrap().positions.is_none());
        assert_eq!(link.frames(0, 0)[1], Some(1));
        assert_eq!(link.frames(0, 3)[1], Some(3));
        let c = series(&[0.0, 1.0], Vec3::Z);
        assert!(Link::new([Some((&a, 0)), Some((&b, 0)), Some((&c, 0)), None]).is_err());
    }
}
