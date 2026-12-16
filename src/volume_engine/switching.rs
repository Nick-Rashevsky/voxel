use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DEVICE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Startup {
    #[default]
    Normal,
    Safe,
}

impl Startup {
    pub fn request(
        self,
        preferred: super::settings::EngineVersion,
        volume: Option<u64>,
    ) -> Option<u64> {
        match (self, preferred) {
            (Self::Normal, super::settings::EngineVersion::Re2) => volume,
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Capabilities,
    Grid(super::re2::GridError),
    UnsupportedTextureLayout,
    Validation,
    Resource,
    Budget,
    OutOfMemory,
    Preparation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Re1,
    Waiting,
    Preparing,
    Re2,
    Fallback(Failure),
    DeviceLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneKey {
    pub volume: u64,
    pub scalar: u64,
    pub mask: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    device: u64,
    serial: u64,
    scene: SceneKey,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub initializations: u64,
    pub uploads: u64,
    pub switches: u64,
    pub cancelled: u64,
}

enum Stage<R> {
    Re1,
    Preparing(Ticket),
    Prepared(Ticket, u64, R),
    Active(Ticket, R),
    Failed(Failure),
    Lost,
}

pub enum Prepare {
    None,
    Begin(Ticket),
    Activated,
}

pub struct Controller<R> {
    device: u64,
    requested: Option<u64>,
    serial: u64,
    stage: Stage<R>,
    counters: Counters,
}

impl<R> Default for Controller<R> {
    fn default() -> Self {
        Self {
            device: NEXT_DEVICE.fetch_add(1, Ordering::Relaxed),
            requested: None,
            serial: 0,
            stage: Stage::Re1,
            counters: Counters::default(),
        }
    }
}

impl<R> Controller<R> {
    pub fn status(&self) -> Status {
        match self.stage {
            Stage::Re1 if self.requested.is_some() => Status::Waiting,
            Stage::Re1 => Status::Re1,
            Stage::Preparing(_) | Stage::Prepared(..) => Status::Preparing,
            Stage::Active(..) => Status::Re2,
            Stage::Failed(failure) => Status::Fallback(failure),
            Stage::Lost => Status::DeviceLost,
        }
    }

    pub(crate) fn device_generation(&self) -> u64 {
        self.device
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    pub fn requested(&self) -> Option<u64> {
        self.requested
    }

    pub fn record_upload(&mut self) {
        self.counters.uploads += 1;
    }

    pub fn request(&mut self, volume: Option<u64>) -> bool {
        if self.requested == volume || matches!(self.stage, Stage::Lost) {
            return false;
        }
        self.requested = volume;
        self.cancel()
    }

    pub(crate) fn fail_active(&mut self, reason: Failure) {
        if matches!(self.stage, Stage::Active(..)) {
            self.stage = Stage::Failed(reason);
            self.counters.switches += 1;
        }
    }

    pub fn retry(&mut self) {
        if matches!(self.stage, Stage::Failed(_)) {
            self.stage = Stage::Re1;
        }
    }

    pub fn lose_device(&mut self) {
        if matches!(self.stage, Stage::Preparing(_) | Stage::Prepared(..)) {
            self.counters.cancelled += 1;
        }
        self.requested = None;
        self.stage = Stage::Lost;
    }

    pub fn active(&self) -> Option<&R> {
        match &self.stage {
            Stage::Active(_, resources) => Some(resources),
            _ => None,
        }
    }

    fn cancel(&mut self) -> bool {
        match self.stage {
            Stage::Preparing(_) | Stage::Prepared(..) => {
                self.counters.cancelled += 1;
                self.stage = Stage::Re1;
                false
            }
            Stage::Active(..) => {
                self.counters.switches += 1;
                self.stage = Stage::Re1;
                true
            }
            Stage::Re1 | Stage::Failed(_) | Stage::Lost => false,
        }
    }

    pub fn advance(&mut self, key: SceneKey, frame: u64) -> Prepare {
        if self.requested != Some(key.volume) {
            return Prepare::None;
        }
        match &self.stage {
            Stage::Preparing(ticket) | Stage::Prepared(ticket, ..) | Stage::Active(ticket, _)
                if ticket.scene != key =>
            {
                self.cancel();
            }
            _ => {}
        }
        match self.stage {
            Stage::Re1 => {
                self.serial += 1;
                self.counters.initializations += 1;
                let ticket = Ticket {
                    device: self.device,
                    serial: self.serial,
                    scene: key,
                };
                self.stage = Stage::Preparing(ticket);
                Prepare::Begin(ticket)
            }
            Stage::Prepared(_, created, _) if frame != created => {
                let Stage::Prepared(ticket, _, resources) =
                    std::mem::replace(&mut self.stage, Stage::Re1)
                else {
                    unreachable!();
                };
                self.stage = Stage::Active(ticket, resources);
                self.counters.switches += 1;
                Prepare::Activated
            }
            _ => Prepare::None,
        }
    }

    pub fn complete(&mut self, ticket: Ticket, frame: u64, result: Result<R, Failure>) {
        if !matches!(self.stage, Stage::Preparing(current) if current == ticket) {
            self.counters.cancelled += 1;
            return;
        }
        self.stage = match result {
            Ok(resources) => Stage::Prepared(ticket, frame, resources),
            Err(failure) => Stage::Failed(failure),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume_engine::settings::EngineVersion;
    use std::rc::Rc;

    fn key(volume: u64) -> SceneKey {
        SceneKey {
            volume,
            scalar: 1,
            mask: 0,
        }
    }

    fn begin<R>(switcher: &mut Controller<R>, key: SceneKey, frame: u64) -> Ticket {
        let Prepare::Begin(ticket) = switcher.advance(key, frame) else {
            panic!("expected preparation");
        };
        ticket
    }

    #[test]
    fn startup_overrides_preference_for_one_run() {
        let preference = EngineVersion::Re2;
        assert_eq!(Startup::Safe.request(preference, Some(1)), None);
        assert_eq!(Startup::Normal.request(preference, Some(1)), Some(1));
        assert_eq!(Startup::Normal.request(preference, None), None);
    }

    #[test]
    fn no_initialization_until_requested_ready_volume() {
        let mut switcher = Controller::<()>::default();
        for frame in 0..4 {
            assert!(matches!(switcher.advance(key(1), frame), Prepare::None));
        }
        assert_eq!(switcher.counters().initializations, 0);
        switcher.request(Some(2));
        assert!(matches!(switcher.advance(key(1), 4), Prepare::None));
        assert_eq!(switcher.counters().initializations, 0);
        begin(&mut switcher, key(2), 5);
        assert_eq!(switcher.counters().initializations, 1);
    }

    #[test]
    fn publishes_on_next_frame_and_switches_back() {
        let mut switcher = Controller::default();
        assert_eq!(switcher.status(), Status::Re1);
        switcher.request(Some(1));
        let ticket = begin(&mut switcher, key(1), 2);
        switcher.complete(ticket, 2, Ok("resources"));
        assert!(matches!(switcher.advance(key(1), 2), Prepare::None));
        assert_eq!(switcher.status(), Status::Preparing);
        assert!(matches!(switcher.advance(key(1), 3), Prepare::Activated));
        assert_eq!(switcher.active(), Some(&"resources"));
        assert!(switcher.request(None));
        assert_eq!(switcher.status(), Status::Re1);
        assert_eq!(switcher.counters().switches, 2);
        assert!(switcher.active().is_none());
    }

    #[test]
    fn rapid_switch_close_and_stale_results_drop_resources() {
        let mut switcher = Controller::default();
        switcher.request(Some(1));
        let cancelled = begin(&mut switcher, key(1), 0);
        switcher.request(None);
        switcher.request(Some(1));
        let prepared = begin(&mut switcher, key(1), 1);
        let value = Rc::new(());
        switcher.complete(cancelled, 1, Ok(value.clone()));
        assert_eq!(Rc::strong_count(&value), 1);
        switcher.complete(prepared, 1, Ok(value.clone()));
        assert_eq!(Rc::strong_count(&value), 2);
        switcher.request(None);
        assert_eq!(Rc::strong_count(&value), 1);
        assert_eq!(switcher.status(), Status::Re1);
        assert!(matches!(switcher.advance(key(1), 2), Prepare::None));
        assert_eq!(switcher.counters().cancelled, 3);
    }

    #[test]
    fn volume_and_mask_changes_invalidate_independently() {
        let mut switcher = Controller::default();
        switcher.request(Some(1));
        let first = begin(&mut switcher, key(1), 0);
        switcher.request(Some(2));
        let base = SceneKey {
            scalar: 7,
            mask: 2,
            ..key(2)
        };
        let second = begin(&mut switcher, base, 1);
        switcher.complete(first, 1, Ok(1));
        switcher.complete(second, 1, Ok(2));
        let changed_mask = SceneKey { mask: 3, ..base };
        let third = begin(&mut switcher, changed_mask, 2);
        switcher.complete(third, 2, Ok(3));
        assert!(matches!(
            switcher.advance(changed_mask, 3),
            Prepare::Activated
        ));
        let changed_scalar = SceneKey {
            scalar: 8,
            ..changed_mask
        };
        begin(&mut switcher, changed_scalar, 4);
        assert!(switcher.active().is_none());
    }

    #[test]
    fn local_failure_latches_until_explicit_retry() {
        let mut switcher = Controller::default();
        switcher.request(Some(1));
        let ticket = begin(&mut switcher, key(1), 0);
        switcher.complete(ticket, 0, Err(Failure::Preparation));
        for n in 1..4 {
            switcher.request(Some(n));
            assert!(matches!(switcher.advance(key(n), n), Prepare::None));
        }
        assert_eq!(switcher.status(), Status::Fallback(Failure::Preparation));
        assert_eq!(switcher.counters().initializations, 1);
        switcher.retry();
        let second = begin(&mut switcher, key(3), 4);
        switcher.complete(second, 4, Ok(()));
        assert!(matches!(switcher.advance(key(3), 5), Prepare::Activated));
    }

    #[test]
    fn device_loss_invalidates_and_cannot_be_retried() {
        let mut switcher = Controller::default();
        switcher.request(Some(1));
        let ticket = begin(&mut switcher, key(1), 0);
        switcher.lose_device();
        switcher.complete(ticket, 1, Ok(()));
        switcher.retry();
        switcher.request(Some(2));
        assert!(matches!(switcher.advance(key(2), 2), Prepare::None));
        assert_eq!(switcher.status(), Status::DeviceLost);
        let mut replacement = Controller::default();
        replacement.request(Some(1));
        let next = begin(&mut replacement, key(1), 2);
        assert_ne!(ticket, next);
        replacement.complete(ticket, 2, Ok(()));
        assert_eq!(replacement.status(), Status::Preparing);
    }
}
