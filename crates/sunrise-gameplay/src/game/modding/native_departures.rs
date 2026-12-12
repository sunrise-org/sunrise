//! Leave notices owed by a level lifetime, delivered at safe boundaries only (I-SET.8); R-A has no producers.
use crate::game::ServerGame;
use crate::game::server_side::ServerTurn;
use std::cell::Cell;
use sunrise_gameplay_common::game::native_hooks::entity_leave_level::GameHooks as _;
use sunrise_gameplay_common::game::transactions::LevelKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum DrainReport {
    Drained(u32),
    Deferred,
    Reentrant,
    Empty,
}

thread_local! {
    static DRAINS: Cell<u32> = const { Cell::new(0) };
}

/// One drain in progress on this thread; guards against reentrant drains and closes during leave hooks.
struct DrainGuard;

impl DrainGuard {
    fn enter() -> Self {
        DRAINS.with(|depth| depth.set(depth.get() + 1));
        Self
    }

    fn active() -> bool {
        DRAINS.with(Cell::get) > 0
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        DRAINS.with(|depth| depth.set(depth.get() - 1));
    }
}

/// A leave hook is running on this thread: a close started from it is refused before any step runs.
pub(in crate::game) fn departures_draining() -> bool {
    DrainGuard::active()
}

fn kind_name(record: sunrise_sim::store::departures::LiveRecord) -> Option<mod_api::RegistryName> {
    mod_api::__private::entity_type_key_id(record.kind)
}

impl ServerGame<'_> {
    /// Tells the installed level's owed departures, each at most once, in removal order.
    pub(in crate::game) fn drain_departures(&mut self, lp: &mut ServerTurn) -> DrainReport {
        if DrainGuard::active() {
            return DrainReport::Reentrant;
        }
        if !self.common.transactions.is_empty() {
            return DrainReport::Deferred;
        }
        let mut events: Vec<_> = lp
            .common
            .lv
            .store
            .departures_mut()
            .drain_released()
            .collect();
        if events.is_empty() {
            return DrainReport::Empty;
        }
        let key = LevelKey::of(&lp.common.lv);
        let _guard = DrainGuard::enter();
        let mut told = 0;
        while !events.is_empty() {
            for event in events.drain(..) {
                let record = event.record();
                if let Some(kind) = kind_name(record) {
                    self.native_entity_leave_level(
                        lp,
                        key.dim.id(),
                        record.id.wire() as u32,
                        &kind,
                    );
                }
                if lp.common.lv.instance_id() != key.instance {
                    log::error!(
                        "a leave hook left {} installed elsewhere; the rest wait",
                        key.dim.id()
                    );
                    return DrainReport::Deferred;
                }
                told += 1;
            }
            events.extend(lp.common.lv.store.departures_mut().drain_released());
        }
        DrainReport::Drained(told)
    }

    /// Stop and faulted-close only: drains released departures with each hook in its own `catch_unwind`.
    pub(in crate::game) fn drain_departures_contained(
        &mut self,
        lp: &mut ServerTurn,
        key: LevelKey,
    ) -> DrainReport {
        if lp.common.lv.instance_id() != key.instance {
            return DrainReport::Deferred;
        }
        let mut events: Vec<_> = lp
            .common
            .lv
            .store
            .departures_mut()
            .drain_released()
            .collect();
        if events.is_empty() {
            return DrainReport::Empty;
        }
        let _guard = DrainGuard::enter();
        let mut told = 0;
        while !events.is_empty() {
            for event in events.drain(..) {
                let record = event.record();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(kind) = kind_name(record) {
                        self.native_entity_leave_level(
                            lp,
                            key.dim.id(),
                            record.id.wire() as u32,
                            &kind,
                        );
                    }
                }));
                if lp.common.lv.instance_id() != key.instance {
                    log::error!(
                        "a leave hook left {} installed elsewhere during its close",
                        key.dim.id()
                    );
                    return DrainReport::Deferred;
                }
                told += u32::from(outcome.is_ok());
            }
            events.extend(lp.common.lv.store.departures_mut().drain_released());
        }
        DrainReport::Drained(told)
    }
}
