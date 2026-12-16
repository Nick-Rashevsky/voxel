//! Optional numeric navigation log. No paths, DICOM tags, pixel values or images.
//! Each sample is a CPU observation in the pane, not a GPU presentation timestamp.
use super::{Plane, Slice, SliceView};
use std::{
    fs::File,
    io::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Instant,
};

struct Trace {
    epoch: Instant,
    queue: SyncSender<Sample>,
    sequence: AtomicU64,
}

struct Sample {
    seq: u64,
    at: u128,
    pane_us: u128,
    slot: usize,
    mode: &'static str,
    link: bool,
    paged: bool,
    target: i64,
    shown: i64,
    pending: usize,
    starts: u64,
    published: u64,
    rejected: u64,
    misses: u64,
    prepare_us: i64,
    decode_us: i64,
}

fn open() -> Option<Trace> {
    let path = std::env::var_os("VOXEL_NAV_CSV")?;
    let mut file = File::create_new(path).ok()?;
    writeln!(file,"seq,time_us,pane_us,slot,mode,link,paged,target,shown,pending,starts,published,rejected,misses,last_prepare_us,last_decode_us").ok()?;
    let (queue, rx) = mpsc::sync_channel::<Sample>(1024);
    std::thread::Builder::new()
        .name("voxel-nav-log".into())
        .spawn(move || {
            for r in rx {
                if writeln!(
                    file,
                    "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                    r.seq,
                    r.at,
                    r.pane_us,
                    r.slot,
                    r.mode,
                    r.link as u8,
                    r.paged as u8,
                    r.target,
                    r.shown,
                    r.pending,
                    r.starts,
                    r.published,
                    r.rejected,
                    r.misses,
                    r.prepare_us,
                    r.decode_us
                )
                .is_err()
                {
                    break;
                }
            }
        })
        .ok()?;
    Some(Trace {
        epoch: Instant::now(),
        queue,
        sequence: AtomicU64::new(0),
    })
}

pub(super) struct Pass(&'static Trace, Instant);

pub(super) fn begin() -> Option<Pass> {
    static LOG: OnceLock<Option<Trace>> = OnceLock::new();
    LOG.get_or_init(open)
        .as_ref()
        .map(|t| Pass(t, Instant::now()))
}

impl Pass {
    fn send(self, mut sample: Sample) {
        sample.at = self.0.epoch.elapsed().as_micros();
        sample.pane_us = self.1.elapsed().as_micros();
        sample.seq = self.0.sequence.fetch_add(1, Ordering::Relaxed);
        // Never block a viewer on diagnostics. Sequence gaps expose dropped samples.
        let _ = self.0.queue.try_send(sample);
    }
    pub(super) fn source(self, slot: usize, view: &SliceView, link: bool, paged: bool) {
        let (s, pending) = view.source_stats();
        let us = |x: Option<f64>| x.map_or(-1, |ms| (ms * 1000.).round() as i64);
        self.send(Sample {
            seq: 0,
            at: 0,
            pane_us: 0,
            slot,
            mode: "2d",
            link,
            paged,
            target: view.frame as i64,
            shown: view.displayed.as_ref().map_or(-1, |d| d.index as i64),
            pending,
            starts: s.starts,
            published: s.finished,
            rejected: s.discarded,
            misses: s.cache_misses,
            prepare_us: us(s.last_prepare_ms),
            decode_us: us(s.last_decode_ms),
        });
    }
    pub(super) fn mpr(
        self,
        slot: usize,
        plane: Plane,
        target: Slice,
        shown: Option<Slice>,
        pending: bool,
    ) {
        let index = |s| match s {
            Slice::Mpr(_, i) | Slice::Oblique(_, _, i) => i as i64,
            _ => -1,
        };
        let mode = match plane {
            Plane::Axial => "axial",
            Plane::Coronal => "coronal",
            Plane::Sagittal => "sagittal",
        };
        self.send(Sample {
            seq: 0,
            at: 0,
            pane_us: 0,
            slot,
            mode,
            link: false,
            paged: false,
            target: index(target),
            shown: shown.map_or(-1, index),
            pending: usize::from(pending),
            starts: 0,
            published: 0,
            rejected: 0,
            misses: 0,
            prepare_us: -1,
            decode_us: -1,
        });
    }
}
