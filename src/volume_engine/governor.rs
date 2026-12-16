use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pressure {
    #[default]
    Normal,
    Elevated,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Priority {
    Critical,
    Hot,
    Warm,
    Cold,
    Disposable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Gpu,
    Ram,
    Disk,
}

#[derive(Clone, Copy)]
pub(crate) struct Resource {
    pub id: u64,
    pub generation: u64,
    pub dependencies: [u64; 2],
    pub level: Level,
    pub priority: Priority,
    pub bytes: usize,
    pub restore_ms: u32,
    pub migration_ms: u32,
    pub pinned: bool,
    pub recoverable: bool,
}

struct Entry {
    resource: Resource,
    last: u64,
    hits: u32,
}

#[derive(Default, Serialize)]
pub(crate) struct Activity {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub migrations: u64,
    pub restores: u64,
    pub recomputed: u64,
    pub protected: u64,
    pub pending: usize,
    pub last_reason: Option<&'static str>,
}

#[derive(Default)]
pub(crate) struct Governor {
    entries: BTreeMap<u64, Entry>,
    clock: u64,
    pub pressure: Pressure,
    relief_since: Option<Instant>,
    pub activity: Activity,
}

impl Governor {
    pub fn observe(&mut self, free: Option<usize>, planned: usize, now: Instant) {
        let Some(free) = free else { return };
        let next = if free < planned / 2 {
            Pressure::Critical
        } else if free < planned {
            Pressure::High
        } else if free < planned.saturating_mul(2) {
            Pressure::Elevated
        } else {
            Pressure::Normal
        };
        if next < self.pressure {
            let since = self.relief_since.get_or_insert(now);
            if now.saturating_duration_since(*since) >= Duration::from_secs(2) {
                self.pressure = next;
                self.relief_since = None;
            }
        } else {
            self.pressure = next;
            self.relief_since = None;
        }
    }

    pub fn put(&mut self, resource: Resource) {
        self.clock += 1;
        let hits = self
            .entries
            .get(&resource.id)
            .filter(|entry| entry.resource.generation == resource.generation)
            .map_or(0, |entry| entry.hits);
        self.entries.insert(
            resource.id,
            Entry {
                resource,
                hits,
                last: self.clock,
            },
        );
    }

    pub fn access(&mut self, id: u64, generation: u64, dependencies: [u64; 2]) -> bool {
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&id)
            && entry.resource.generation == generation
            && entry.resource.dependencies == dependencies
        {
            entry.hits = entry.hits.saturating_add(1);
            entry.last = self.clock;
            self.activity.hits += 1;
            true
        } else {
            self.activity.misses += 1;
            false
        }
    }

    pub fn forget(&mut self, id: u64) {
        self.entries.remove(&id);
    }

    pub fn evict(&mut self, id: u64, reason: &'static str) {
        self.forget(id);
        self.activity.evictions += 1;
        self.activity.last_reason = Some(reason);
    }

    pub fn candidates(&self, level: Level) -> Vec<u64> {
        let mut entries: Vec<_> = self
            .entries
            .values()
            .filter(|e| {
                let r = e.resource;
                r.level == level && r.priority >= Priority::Warm && !r.pinned && r.recoverable
            })
            .collect();
        entries.sort_by_key(|e| {
            let r = e.resource;
            let value = u64::from(r.restore_ms)
                .saturating_mul(u64::from(e.hits) + 1)
                .saturating_add(u64::from(r.migration_ms));
            (
                std::cmp::Reverse(r.priority),
                value,
                e.last,
                std::cmp::Reverse(r.bytes),
            )
        });
        entries.into_iter().map(|e| e.resource.id).collect()
    }

    pub fn report(&self) -> serde_json::Value {
        let mut classes = [0; 5];
        let mut levels = [0_usize; 3];
        let mut pinned = 0;
        for entry in self.entries.values() {
            let resource = entry.resource;
            classes[resource.priority as usize] += 1;
            let level = &mut levels[resource.level as usize];
            *level = level.saturating_add(resource.bytes);
            pinned += usize::from(resource.pinned);
        }
        serde_json::json!({
            "pressure": self.pressure, "resource_count_per_priority": classes,
            "vram_resident_bytes": levels[0], "ram_resident_bytes": levels[1],
            "disk_resident_bytes": levels[2], "pinned_resources": pinned,
            "activity": self.activity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(id: u64, priority: Priority) -> Resource {
        Resource {
            id,
            priority,
            generation: 1,
            dependencies: [2, 3],
            level: Level::Ram,
            bytes: 800,
            restore_ms: 10,
            migration_ms: 2,
            pinned: false,
            recoverable: true,
        }
    }

    #[test]
    fn priorities_cost_and_pins_choose_eviction_without_destroying_active_work() {
        let mut g = Governor::default();
        for r in [
            resource(1, Priority::Cold),
            resource(2, Priority::Warm),
            resource(3, Priority::Hot),
            resource(4, Priority::Cold),
        ] {
            g.put(r);
        }
        g.put(Resource {
            pinned: true,
            ..resource(4, Priority::Cold)
        });
        assert_eq!(g.candidates(Level::Ram), [1, 2]);
        assert!(!g.access(1, 2, [2, 3]));
        assert!(!g.access(1, 1, [9, 3]));
        assert!(g.access(1, 1, [2, 3]));
        g.put(resource(5, Priority::Cold));
        assert_eq!(g.candidates(Level::Ram), [5, 1, 2]);
    }

    #[test]
    fn pressure_escalates_immediately_and_relaxes_only_after_sustained_relief() {
        let mut g = Governor::default();
        let now = Instant::now();
        g.observe(Some(20), 100, now);
        assert_eq!(g.pressure, Pressure::Critical);
        g.observe(Some(500), 100, now);
        g.observe(Some(500), 100, now + Duration::from_millis(500));
        assert_eq!(g.pressure, Pressure::Critical);
        g.observe(Some(500), 100, now + Duration::from_secs(3));
        assert_eq!(g.pressure, Pressure::Normal);
    }
}
