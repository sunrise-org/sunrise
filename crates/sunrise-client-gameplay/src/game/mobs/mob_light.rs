//! The light a mob is drawn with.
use crate::game::ClientGame;
use sunrise_sim::mobs::Mob;

impl ClientGame<'_> {
    /// `EntityRenderer.getPackedLightCoords`: the light `mob` is drawn with at `alpha`.
    pub(in crate::game::client_side) fn mob_packed_light(
        &self,
        lp: &crate::game::ClientTurn,
        mob: &Mob,
        alpha: f64,
    ) -> u32 {
        sunrise_client_gameplay::mob_light::packed_light(
            &lp.common.lv.world,
            mob,
            alpha,
            self.tracked_entity_on_fire(mob.core.id),
        )
    }
}
