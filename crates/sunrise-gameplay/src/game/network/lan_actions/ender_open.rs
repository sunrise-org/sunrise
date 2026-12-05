//! Ender chest opens across player turns: the suspended actor's open handed back around a guest turn, and the exact open an action pins.
use super::*;
use crate::game::server_side::Players;
use crate::game::server_side::players::Member;
use sunrise_gameplay_common::game::transactions::{LevelKey, WindowGuard};
use sunrise_level::block_entities::BlockEntityIdentity;

/// One ender chest open, captured at the original open before any open hook runs.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct EnderOpen {
    pub level: LevelKey,
    pub pos: (i32, i32, i32),
    pub block_entity: BlockEntityIdentity,
    pub window: WindowGuard,
}

/// The suspended actor's ender open, taken before a guest turn and handed back after it.
#[derive(Clone, Copy)]
pub(in crate::game) struct OuterEnder(Option<(i32, i32, i32)>);

impl OuterEnder {
    pub(in crate::game) fn capture(outer: &PlayerRecord) -> Self {
        Self(outer.server.ender_open)
    }

    /// Closes the suspended actor's ender chest for the guest turn.
    pub(in crate::game) fn park(
        players: &mut Players,
        outer: Member,
        world: &mut sunrise_level::world::World,
    ) {
        let outer = players
            .record_mut(outer)
            .expect("a guest turn keeps its outer player's record");
        crate::game::server_side::storage_server::close_ender_chest_of(world, &mut outer.server);
    }

    /// Restores the suspended player's ender chest block entity and open state.
    pub(in crate::game) fn restore(
        self,
        players: &mut Players,
        outer: Member,
        world: &mut sunrise_level::world::World,
    ) {
        let Some(key) = self.0 else {
            return;
        };
        if world.block_entities.get(&key).is_none() {
            world
                .block_entities
                .insert(key, BlockEntity::Chest(vec![None; 27]));
        }
        players
            .record_mut(outer)
            .expect("a guest turn keeps its outer player's record")
            .server
            .ender_open = Some(key);
    }
}
