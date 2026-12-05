//! Level entry: the one locator both entries run first, the staged exact entries, and frame settlement (§3.1, §3.3).
use super::{LevelId, LevelResidence, LevelSlotId, Levels, NotEntered};
use crate::game::server_side::ServerTurn;
use sunrise_gameplay_common::game::transactions::{LevelKey, TransactionsGameExt as _};

pub(in crate::game) enum Located {
    Installed,
    Home(LevelSlotId),
}

pub(in crate::game) struct LevelLocator;

impl LevelLocator {
    /// The one check both entries run first, fast path included; the client-role refusal comes before it.
    pub(in crate::game) fn check(
        levels: &Levels,
        lp: &ServerTurn,
        id: LevelId,
    ) -> Result<Located, NotEntered> {
        use crate::game::server_side::level_life::LifePhase;
        if levels.poisoned().is_some() {
            return Err(NotEntered::Poisoned);
        }
        if !levels.holds_turn(lp) || id.scope != levels.scope {
            return Err(NotEntered::Stale);
        }
        if let Some(life) = levels.life(id.key) {
            if life.is_faulted() {
                return Err(NotEntered::Faulted);
            }
            match life.phase() {
                LifePhase::Opening => return Err(NotEntered::Opening),
                LifePhase::Closing(_) => return Err(NotEntered::Closing),
                LifePhase::Retired => return Err(NotEntered::Stale),
                LifePhase::Live => {}
            }
        }
        match levels.locate_exact(id, id.epoch, LevelKey::of(&lp.common.lv)) {
            Some(LevelResidence::Installed) => Ok(Located::Installed),
            Some(LevelResidence::Home(_)) => Ok(Located::Home(id.slot)),
            None if levels.is_live_shell_id(id, id.epoch) => Err(NotEntered::ShellLevel),
            None => Err(NotEntered::Stale),
        }
    }
}

/// Why `settle_frames` stopped before the depth it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum SettleFault {
    Abort(&'static str),
    NoFrame { depth: usize, len: usize },
}

impl crate::game::ServerGame<'_> {
    /// Abort any storage transactions left open above `depth`.
    pub fn abort_abandoned_transactions(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        depth: usize,
    ) {
        while self.common.transactions.len() > depth {
            let _ = self.close_storage_transaction(lp, false);
        }
    }

    /// Runs `f` with the level `key` names in place, or not at all when that storage lifetime is gone or closed.
    pub(in crate::game) fn in_level_key<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: LevelKey,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        if self.server.levels.0.level_instance(&lp.common.lv, key.dim) != Some(key.instance) {
            return None;
        }
        if lp.common.lv.instance_id() == key.instance {
            return Some(f(self, lp));
        }
        let id = LevelId::loaded(lp, self, key.dim)?;
        self.run_in_level(lp, id, f).ok()
    }

    /// Aborts every frame above `depth`; a frame that does not settle cleanly stops it with the fault.
    pub(in crate::game) fn settle_frames(
        &mut self,
        lp: &mut ServerTurn,
        depth: usize,
    ) -> Result<(), SettleFault> {
        while self.common.transactions.len() > depth {
            match self.close_storage_transaction(lp, false) {
                Some(settlement) if settlement.is_clean() => {}
                Some(settlement) => return Err(SettleFault::Abort(settlement.failure_summary())),
                None => {
                    return Err(SettleFault::NoFrame {
                        depth,
                        len: self.common.transactions.len(),
                    });
                }
            }
        }
        Ok(())
    }

    /// The staged `run_in_level`: every refusal comes from `LevelLocator::check`.
    pub(in crate::game) fn run_in_level_exact<R>(
        &mut self,
        lp: &mut ServerTurn,
        id: LevelId,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> Result<R, NotEntered> {
        if self.common.options.execution_role.is_client() {
            return Err(NotEntered::ClientRole);
        }
        if id.epoch != self.common.native_lifecycle.epoch() {
            return Err(NotEntered::Stale);
        }
        match LevelLocator::check(&self.server.levels.0, lp, id)? {
            Located::Installed => Ok(f(self, lp)),
            Located::Home(slot) => self.run_in_slot(lp, slot, f),
        }
    }

    /// The staged `in_level_key`: the exact storage lifetime `key` names, or why it was not entered.
    pub(in crate::game) fn in_level_key_exact<R>(
        &mut self,
        lp: &mut ServerTurn,
        key: LevelKey,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> Result<R, NotEntered> {
        if self.common.options.execution_role.is_client() {
            return Err(NotEntered::ClientRole);
        }
        let id = LevelId::loaded(lp, self, key.dim).ok_or(NotEntered::Stale)?;
        if id.key.instance != key.instance {
            return Err(NotEntered::Stale);
        }
        self.run_in_level_exact(lp, id, f)
    }
}
