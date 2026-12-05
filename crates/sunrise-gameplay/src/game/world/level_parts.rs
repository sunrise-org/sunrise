//! A level's two halves reached by `Dim`, installed or at home, and a mod handle resolved to them.

use super::{Dim, Levels, ServerLevel};
use crate::game::server_side::ServerTurn;
use mod_api::{LevelReadError, LevelRef};
use sunrise_gameplay_common::game::CommonLevel;

pub struct LevelParts<'a> {
    pub dim: Dim,
    pub common: &'a CommonLevel,
    pub server: &'a ServerLevel,
}

pub struct LevelPartsMut<'a> {
    pub dim: Dim,
    pub common: &'a mut CommonLevel,
    pub server: &'a mut ServerLevel,
}

impl Levels {
    /// The level `dim` names: the turn's when installed, else its home slot; never the closed shell.
    pub fn parts<'a>(&'a self, lp: &'a ServerTurn, dim: Dim) -> Option<LevelParts<'a>> {
        if self.closed_shell() == Some(dim) {
            return None;
        }
        if lp.common.lv.dim() == dim {
            return Some(LevelParts {
                dim,
                common: &lp.common.lv,
                server: &lp.lv,
            });
        }
        let home = self.home(dim)?;
        Some(LevelParts {
            dim,
            common: &home.common,
            server: &home.server,
        })
    }

    /// [`parts`](Self::parts) to change.
    pub fn parts_mut<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        dim: Dim,
    ) -> Option<LevelPartsMut<'a>> {
        if self.closed_shell() == Some(dim) {
            return None;
        }
        if lp.common.lv.dim() == dim {
            return Some(LevelPartsMut {
                dim,
                common: &mut lp.common.lv,
                server: &mut lp.lv,
            });
        }
        let home = self.home_mut(dim)?;
        Some(LevelPartsMut {
            dim,
            common: &mut home.common,
            server: &mut home.server,
        })
    }
}

impl crate::game::ServerGame<'_> {
    /// The level a handle names now: client, epoch, runtime generation, closed shell and open incarnation checked.
    pub(in crate::game) fn handle_dim(
        &self,
        lp: &ServerTurn,
        level: LevelRef,
    ) -> Result<Dim, LevelReadError> {
        if !self.common.is_logical_server() {
            return Err(LevelReadError::Unavailable);
        }
        if self.common.native_lifecycle.epoch() != Some(level.epoch()) {
            return Err(LevelReadError::Stale);
        }
        let dim = Dim::from_key(level.dimension());
        let levels = &self.server.levels.0;
        if level.generation() != levels.runtime.generation_of_dim(dim)
            || levels.closed_shell() == Some(dim)
            || levels.incarnation(dim).is_none()
            || (lp.common.lv.dim() != dim && !levels.is_home(dim))
        {
            return Err(LevelReadError::Stale);
        }
        Ok(dim)
    }

    /// The two halves of the level a handle names, installed or at home.
    pub(in crate::game) fn handle_parts<'a>(
        &'a self,
        lp: &'a ServerTurn,
        level: LevelRef,
    ) -> Result<LevelParts<'a>, LevelReadError> {
        let dim = self.handle_dim(lp, level)?;
        self.server
            .levels
            .0
            .parts(lp, dim)
            .ok_or(LevelReadError::Stale)
    }

    /// [`handle_parts`](Self::handle_parts) to change.
    pub(in crate::game) fn handle_parts_mut<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        level: LevelRef,
    ) -> Result<LevelPartsMut<'a>, LevelReadError> {
        let dim = self.handle_dim(lp, level)?;
        self.server
            .levels
            .0
            .parts_mut(lp, dim)
            .ok_or(LevelReadError::Stale)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum PartsMiss {
    /// Only for `LevelAt::Watched` whose `Weak` is dead or whose phase is `Retired`: a deliberate close or stop.
    Retired,
    /// `lp` does not hold this registry's turn.
    NotHeld,
    /// The lifetime is faulted or the registry is poisoned.
    Faulted,
    /// The lifetime is alive (or pinned) but no slot carries it: a registry fault; the registry is poisoned first.
    Missing,
}

/// The witness that lets the resolver tell a retired lifetime from a missing one.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(in crate::game) enum LevelAt<'w> {
    Pinned(&'w crate::game::server_side::level_life::LevelPin),
    Watched(&'w std::rc::Weak<crate::game::server_side::level_life::LevelLife>),
}

#[allow(dead_code)]
impl Levels {
    /// The exact lifetime's two halves, installed or at home; there is no by-name step and no `Dim` fallback.
    pub(in crate::game) fn physical_parts_mut<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        at: LevelAt<'_>,
    ) -> Result<LevelPartsMut<'a>, PartsMiss> {
        use crate::game::server_side::level_life::LifePhase;
        let (key, pinned) = match at {
            LevelAt::Watched(watch) => {
                let Some(life) = watch.upgrade() else {
                    return Err(PartsMiss::Retired);
                };
                if life.phase() == LifePhase::Retired {
                    return Err(PartsMiss::Retired);
                }
                (life.key, false)
            }
            LevelAt::Pinned(pin) => {
                if pin.life().phase() == LifePhase::Retired {
                    self.poison("a pinned lifetime retired");
                    return Err(PartsMiss::Missing);
                }
                (pin.key(), true)
            }
        };
        if !self.holds_turn(lp) {
            return Err(PartsMiss::NotHeld);
        }
        if self.poisoned().is_some() || self.life(key).is_some_and(|life| life.is_faulted()) {
            return Err(PartsMiss::Faulted);
        }
        if lp.common.lv.instance_id() == key.instance {
            return Ok(LevelPartsMut {
                dim: key.dim,
                common: &mut lp.common.lv,
                server: &mut lp.lv,
            });
        }
        let Some(slot) = self.slot_of_key(key) else {
            if pinned || self.life(key).is_some() {
                self.poison("a live lifetime has no slot");
                return Err(PartsMiss::Missing);
            }
            return Err(PartsMiss::Retired);
        };
        let Some(home) = self.get_mut(slot) else {
            return Err(PartsMiss::NotHeld);
        };
        Ok(LevelPartsMut {
            dim: key.dim,
            common: &mut home.common,
            server: &mut home.server,
        })
    }
}
