use super::*;
use crate::volume_engine::{
    disk_cache::{DiskSettings, Session, Ticket},
    governor::{Governor, Level, Pressure, Priority, Resource},
};

type WeakSeries = std::sync::Weak<Series>;
type Migration = std::sync::mpsc::Receiver<Result<(Arc<Session>, Ticket)>>;

struct Pending {
    id: u64,
    series: WeakSeries,
    cancel: Arc<AtomicBool>,
    result: Migration,
}

const MAX_RECENT_VOLUMES: usize = 5;

struct Resident {
    series: std::sync::Weak<Series>,
    volume: Arc<Volume>,
    elapsed: f32,
}

pub(super) struct Residency {
    entries: BTreeMap<u64, Resident>,
    disk: BTreeMap<u64, (WeakSeries, Ticket)>,
    session: Option<Arc<Session>>,
    pending: Option<Pending>,
    pub(super) settings: DiskSettings,
    pub(super) governor: Governor,
}

impl Default for Residency {
    fn default() -> Self {
        let settings = DiskSettings::load();
        settings.cleanup_abandoned();
        Self {
            entries: BTreeMap::new(),
            disk: BTreeMap::new(),
            session: None,
            pending: None,
            settings,
            governor: Governor::default(),
        }
    }
}

impl Residency {
    pub(super) fn park(
        &mut self,
        id: u64,
        series: &Arc<Series>,
        volume: Arc<Volume>,
        elapsed: f32,
    ) {
        let bytes = payload(&volume);
        let free = dicom::memory::available_memory();
        self.governor.observe(free, bytes, Instant::now());
        self.entries.insert(
            id,
            Resident {
                series: Arc::downgrade(series),
                volume,
                elapsed,
            },
        );
        self.governor.put(Resource {
            id,
            generation: id,
            dependencies: [0; 2],
            bytes,
            restore_ms: elapsed as u32,
            migration_ms: 0,
            level: Level::Ram,
            priority: Priority::Warm,
            pinned: false,
            recoverable: true,
        });
        self.reclaim();
    }

    pub(super) fn before_reconstruction(&mut self, estimated_working: usize) {
        self.governor.observe(
            dicom::memory::available_memory(),
            estimated_working,
            Instant::now(),
        );
        if self.governor.pressure >= Pressure::High {
            if let Some(pending) = &self.pending {
                pending.cancel.store(true, Ordering::Release);
            }
            // Foreground allocation has priority over background serialization.
            for id in self.governor.candidates(Level::Ram) {
                self.entries.remove(&id);
                self.governor.evict(id, "foreground_volume_admission");
                if dicom::memory::available_memory().is_none_or(|free| free >= estimated_working) {
                    break;
                }
            }
        }
    }

    pub(super) fn take(&mut self, series: &Arc<Series>) -> Option<(Arc<Volume>, f32)> {
        let key = self
            .entries
            .iter()
            .find(|(_, item)| item.series.ptr_eq(&Arc::downgrade(series)))
            .map(|(&id, _)| id);
        let Some(key) = key else {
            self.governor.activity.misses += 1;
            return None;
        };
        if !self.governor.access(key, key, [0; 2]) {
            return None;
        }
        let item = self.entries.remove(&key)?;
        self.governor.forget(key);
        self.governor.activity.restores += 1;
        Some((item.volume, item.elapsed))
    }

    pub(super) fn poll(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(pending) = &self.pending else { return };
        let result = match pending.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
            Ok(result) => result.ok(),
        };
        let pending = self.pending.take().expect("pending migration");
        self.governor.activity.pending = 0;
        if let Some((session, ticket)) = result {
            self.session = Some(session);
            if pending.series.strong_count() > 0 && !pending.cancel.load(Ordering::Acquire) {
                let bytes = usize::try_from(ticket.stored()).unwrap_or(usize::MAX);
                self.disk.insert(pending.id, (pending.series, ticket));
                self.governor.put(Resource {
                    id: pending.id,
                    generation: pending.id,
                    dependencies: [0; 2],
                    bytes,
                    restore_ms: 0,
                    migration_ms: 0,
                    level: Level::Disk,
                    priority: Priority::Cold,
                    pinned: false,
                    recoverable: true,
                });
                self.governor.activity.migrations += 1;
                self.governor.activity.last_reason = Some("migrated_inactive_volume");
            }
        } else {
            self.governor.activity.last_reason = Some("disk_migration_unavailable");
        }
    }

    pub(super) fn take_disk(&mut self, series: &Arc<Series>) -> Option<Ticket> {
        self.poll();
        let wanted = Arc::downgrade(series);
        if let Some(pending) = &self.pending
            && pending.series.ptr_eq(&wanted)
        {
            pending.cancel.store(true, Ordering::Release);
        }
        let (&id, _) = self.disk.iter().find(|(_, (key, _))| key.ptr_eq(&wanted))?;
        let (_, ticket) = self.disk.remove(&id)?;
        self.governor.access(id, id, [0; 2]);
        self.governor.forget(id);
        Some(ticket)
    }

    pub(super) fn report(&self, active: Option<&Volume>) -> serde_json::Value {
        serde_json::json!({
            "governor": self.governor.report(),
            "active_cpu_volume_bytes": active.map(payload),
            "disk_cache": self.disk_report(),
        })
    }

    pub(super) fn disk_report(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.settings.enabled, "max_gib": self.settings.max_gib,
            "location": if self.settings.directory.is_some() { "custom" } else { "application_cache" },
            "usage": self.session.as_ref().map(|session| session.report()),
        })
    }

    pub(super) fn clear_disk(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, Ordering::Release);
        }
        self.governor.activity.pending = 0;
        for &id in self.disk.keys() {
            self.governor.forget(id);
        }
        self.disk.clear();
        self.session = None;
    }

    fn migrate(&mut self, id: u64, item: Resident) {
        let Some(cache) = self.settings.enabled.then(|| self.settings.clone()) else {
            return;
        };
        if self.pending.is_some() {
            self.governor.activity.protected += 1;
            return;
        }
        let existing = self.session.clone();
        let (sender, result) = std::sync::mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("voxel-cache-write".into())
            .spawn(move || {
                let stored = (|| {
                    let session =
                        existing.map_or_else(|| Session::open(&cache).map(Arc::new), Ok)?;
                    let ticket = session.store(&item.volume, || !stop.load(Ordering::Acquire))?;
                    Ok((session, ticket))
                })();
                let _ = sender.send(stored);
            });
        if worker.is_ok() {
            self.governor.activity.pending = 1;
            self.pending = Some(Pending {
                id,
                series: item.series,
                cancel,
                result,
            });
        }
    }

    pub(super) fn forget_study(&mut self, uid: &str) {
        let discard = |weak: &WeakSeries| weak.upgrade().is_none_or(|s| s.key.study == uid);
        if self.pending.as_ref().is_some_and(|p| discard(&p.series)) {
            if let Some(pending) = self.pending.take() {
                pending.cancel.store(true, Ordering::Release);
            }
            self.governor.activity.pending = 0;
        }
        self.entries.retain(|id, item| {
            if !discard(&item.series) {
                return true;
            }
            self.governor.forget(*id);
            false
        });
        self.disk.retain(|id, (series, _)| {
            if !discard(series) {
                return true;
            }
            self.governor.forget(*id);
            false
        });
    }

    pub(super) fn clear(&mut self) {
        self.clear_disk();
        for &key in self.entries.keys() {
            self.governor.forget(key);
        }
        self.entries.clear();
    }

    pub(super) fn reclaim(&mut self) {
        self.poll();
        for id in self.governor.candidates(Level::Disk) {
            let stale = self
                .disk
                .get(&id)
                .is_some_and(|(key, _)| key.strong_count() == 0);
            if stale || self.disk.len() > MAX_RECENT_VOLUMES {
                self.disk.remove(&id);
                self.governor.evict(id, "disk_cache_trim");
            }
        }
        for id in self.governor.candidates(Level::Ram) {
            let stale = self
                .entries
                .get(&id)
                .is_some_and(|item| item.series.strong_count() == 0);
            let pressured = self.governor.pressure >= Pressure::High;
            if stale || pressured || self.entries.len() > MAX_RECENT_VOLUMES {
                if let Some(item) = self.entries.remove(&id)
                    && !stale
                {
                    self.migrate(id, item);
                }
                self.governor.evict(
                    id,
                    if stale {
                        "source_expired"
                    } else if pressured {
                        "available_system_ram"
                    } else {
                        "recent_volume_capacity"
                    },
                );
            }
        }
    }
}

pub(super) fn payload(volume: &Volume) -> usize {
    volume
        .slices
        .iter()
        .map(|plane| size_of_val(plane.values.as_ref()))
        .sum()
}
