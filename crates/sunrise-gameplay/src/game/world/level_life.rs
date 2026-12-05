//! One level lifetime's phase, holds, close progress and first fault (I-LVL.1, I-LVL.3, §3.3).
use super::lease_ledger::LeaseOwnerTag;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use sunrise_gameplay_common::game::transactions::LevelKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum CloseStep {
    HooksRunning,
    Saved,
    UnloadPublished,
    Settled,
}

/// Where a lifetime is: `Retired` once its close or stop finished, so a watched lookup reads it as gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum LifePhase {
    Opening,
    Live,
    Closing(CloseStep),
    Retired,
}

/// What a lifetime's open and close have done; kept through a fault, read by stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(in crate::game) struct CloseProgress(u16);

impl CloseProgress {
    pub(in crate::game) const LOAD_PUBLISHED: Self = Self(1);
    pub(in crate::game) const CHUNKS_TOLD: Self = Self(2);
    pub(in crate::game) const SAVED: Self = Self(4);
    pub(in crate::game) const UNLOAD_PUBLISHED: Self = Self(8);
    pub(in crate::game) const FAKE_PLAYERS_REMOVED: Self = Self(16);
    pub(in crate::game) const CAPABILITIES_INVALIDATED: Self = Self(32);
    pub(in crate::game) const ATTACHMENTS_RETIRED: Self = Self(64);
    pub(in crate::game) const DEPARTURES_DRAINED: Self = Self(128);
    pub(in crate::game) const BOOKKEEPING_DONE: Self = Self(256);
    pub(in crate::game) const SAVE_RETIRED: Self = Self(512);

    pub(in crate::game) const fn empty() -> Self {
        Self(0)
    }

    pub(in crate::game) const fn bits(self) -> u16 {
        self.0
    }

    pub(in crate::game) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for CloseProgress {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl std::ops::BitOrAssign for CloseProgress {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Why a slot stopped taking work; the first one is kept.
#[derive(Clone, Debug)]
pub(in crate::game) enum SlotFault {
    OpenSetup(String),
    CloseAfterHooks { step: CloseStep, error: String },
    RestCheck(String),
    LoanRestore { field: &'static str, error: String },
    AnchorOwner { list: &'static str },
    LeaseBroken { owner: LeaseOwnerTag },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum MarkOutcome {
    MarkedParked,
    MarkedInstalled,
    AlreadyFaulted,
    Retired,
}

/// Why `pin_key` gave no pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum PinMiss {
    Retired,
    Faulted,
}

#[derive(Debug)]
pub(in crate::game) struct LevelLife {
    pub(in crate::game) key: LevelKey,
    phase: Cell<LifePhase>,
    pins: Cell<u32>,
    progress: Cell<CloseProgress>,
    fault: RefCell<Option<SlotFault>>,
    later_faults: Cell<u32>,
}

impl LevelLife {
    pub(in crate::game) fn new(key: LevelKey, phase: LifePhase) -> Rc<Self> {
        Rc::new(Self {
            key,
            phase: Cell::new(phase),
            pins: Cell::new(0),
            progress: Cell::new(CloseProgress::empty()),
            fault: RefCell::new(None),
            later_faults: Cell::new(0),
        })
    }

    pub(in crate::game) fn is_faulted(&self) -> bool {
        self.fault.borrow().is_some()
    }

    pub(in crate::game) fn phase(&self) -> LifePhase {
        self.phase.get()
    }

    /// Moves the phase on; nothing moves `Closing` back to `Live` or out of `Retired`.
    pub(in crate::game) fn set_phase(&self, next: LifePhase) {
        let forward = match (self.phase.get(), next) {
            (LifePhase::Retired, _) => false,
            (LifePhase::Closing(_), LifePhase::Opening | LifePhase::Live) => false,
            (LifePhase::Live, LifePhase::Opening) => false,
            _ => true,
        };
        debug_assert!(forward, "{:?} cannot move to {next:?}", self.phase.get());
        if forward {
            self.phase.set(next);
        }
    }

    pub(in crate::game) fn pins(&self) -> u32 {
        self.pins.get()
    }

    pub(in crate::game) fn progress(&self) -> CloseProgress {
        self.progress.get()
    }

    pub(in crate::game) fn add_progress(&self, done: CloseProgress) {
        self.progress.set(self.progress.get() | done);
    }

    pub(in crate::game) fn fault(&self) -> Option<SlotFault> {
        self.fault.borrow().clone()
    }

    pub(in crate::game) fn later_faults(&self) -> u32 {
        self.later_faults.get()
    }

    /// Records the first fault; a later one only counts. True when this call recorded it.
    pub(in crate::game) fn record_fault(&self, fault: SlotFault) -> bool {
        let mut slot = self.fault.borrow_mut();
        if slot.is_some() {
            self.later_faults
                .set(self.later_faults.get().saturating_add(1));
            return false;
        }
        *slot = Some(fault);
        true
    }
}

/// An owned hold on one lifetime. While any exists, close and stop of that lifetime refuse with `Busy`.
#[derive(Debug)]
pub(in crate::game) struct LevelPin {
    life: Rc<LevelLife>,
}

impl LevelPin {
    /// Only the registry pins (`Levels::pin`, `Levels::pin_key`).
    pub(in crate::game) fn new(life: &Rc<LevelLife>) -> Self {
        life.pins.set(life.pins.get() + 1);
        Self {
            life: Rc::clone(life),
        }
    }

    pub(in crate::game) fn key(&self) -> LevelKey {
        self.life.key
    }

    pub(in crate::game) fn watch(&self) -> Weak<LevelLife> {
        Rc::downgrade(&self.life)
    }

    pub(in crate::game) fn life(&self) -> &LevelLife {
        &self.life
    }
}

impl Clone for LevelPin {
    fn clone(&self) -> Self {
        Self::new(&self.life)
    }
}

impl Drop for LevelPin {
    fn drop(&mut self) {
        self.life.pins.set(self.life.pins.get() - 1);
    }
}
