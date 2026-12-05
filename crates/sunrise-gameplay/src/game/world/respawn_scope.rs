//! The respawn's one owning scope (§3.2): RA-4 adds the removed record and its unwind placement.
use super::level_life::LevelPin;
use crate::game::ServerGame;
use crate::game::server_side::ServerTurn;

/// What a revalidation after a hook found changed; nothing was removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum StaleWhich {
    Actor,
    Source,
    Dest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct RespawnStale {
    pub(in crate::game) which: StaleWhich,
}

pub(in crate::game) struct RespawnScope<'s, 'g> {
    pub(in crate::game) game: &'s mut ServerGame<'g>,
    pub(in crate::game) lp: &'s mut ServerTurn,
    pub(in crate::game) dest: LevelPin,
}
