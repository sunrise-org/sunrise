use crate::game::server_side::trading::mob_ref;
use sunrise_gameplay_common::game::lan_actions::guest_within_entity_range;

impl crate::game::ServerGame<'_> {
    /// `AbstractMountInventoryMenu.stillValid`: the mount is alive and the
    /// guest's eyes are within its live entity interaction range plus 4 of the
    /// mount's box (`Player.isWithinEntityInteractionRange(mount, 4.0)`).
    pub fn lan_mount_valid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        g: &sunrise_sim::lan::guest::Guest,
        mob: u32,
    ) -> bool {
        mob_ref(lp, mob).is_some_and(|(m, base)| {
            !base.is_removed()
                && m.alive()
                && guest_within_entity_range(&self.live_guest_view(lp, g), &m.bounds(base), 4.0)
        })
    }
}
