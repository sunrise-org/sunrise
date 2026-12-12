//! Hub inputs the game binds at host start.
use super::*;

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn bind_payload_epoch(&self, hub: &mut Hub) {
        hub.payload_player_epoch = self.common.native_lifecycle.epoch();
    }
}

impl crate::game::ServerGame<'_> {
    /// The start of a phase vanilla runs before ChunkMap.tick and Sunrise
    /// among the entities' ticks (ServerChunkCache.tickChunks' spawning and
    /// thunder, the raids): the counter to give `lan_synced_since`.
    pub(in crate::game::server_side) fn lan_synced_from(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<i32> {
        self.lan_ids_so_far(lp)
    }
}
