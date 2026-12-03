//! A level's two halves reached by `Dim`, installed or parked, and a mod handle resolved to them.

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
    /// The level `dim` names: the turn's when installed, else its parked slot; never the closed shell.
    pub fn parts<'a>(&'a self, lp: &'a ServerTurn, dim: Dim) -> Option<LevelParts<'a>> {
        if self.closed_shell == Some(dim) {
            return None;
        }
        if lp.common.lv.dim() == dim {
            return Some(LevelParts {
                dim,
                common: &lp.common.lv,
                server: &lp.lv,
            });
        }
        let parked = self.parked(dim)?;
        Some(LevelParts {
            dim,
            common: &parked.lv,
            server: &parked.server,
        })
    }

    /// [`parts`](Self::parts) to change.
    pub fn parts_mut<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        dim: Dim,
    ) -> Option<LevelPartsMut<'a>> {
        if self.closed_shell == Some(dim) {
            return None;
        }
        if lp.common.lv.dim() == dim {
            return Some(LevelPartsMut {
                dim,
                common: &mut lp.common.lv,
                server: &mut lp.lv,
            });
        }
        let parked = self.parked_mut(dim)?;
        Some(LevelPartsMut {
            dim,
            common: &mut parked.lv,
            server: &mut parked.server,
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
            || levels.closed_shell == Some(dim)
            || levels.incarnation(dim).is_none()
            || (lp.common.lv.dim() != dim && !levels.is_parked(dim))
        {
            return Err(LevelReadError::Stale);
        }
        Ok(dim)
    }

    /// The two halves of the level a handle names, installed or parked.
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
