use crate::game::ServerGame;
use sunrise_gameplay_common::game::item_abilities::{ItemAbilitiesGameExt1 as _, ability};
use sunrise_sim::mobs::{Species, Who};

impl ServerGame<'_> {
    /// `Armadillo.mobInteract`: a brush brushes a scute off an adult
    /// (`brushOffScute`) and loses 16 durability.
    pub(in crate::game) fn interact_armadillo(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        item: &str,
    ) -> bool {
        let m = &lp.common.lv.entities.mobs[index];
        if !self.common.held(&lp.common).is_some_and(|s| {
            self.stack_can_perform(lp, s, ability::BRUSH_BRUSH, item == "minecraft:brush")
        }) || m.species() != Species::Armadillo
            || !m.alive()
            || m.is_baby()
        {
            return false;
        }
        let (id, at) = (m.core.id, m.core.position);
        let feet = [at.x, at.y, at.z];
        let tool = self.common.held(&lp.common).cloned();
        let table = "minecraft:brush/armadillo";
        let target = self.target_loot_entity(lp, crate::game::commands::Target::Mob(id));
        let actor = self.interacting_loot_entity(lp);
        let mut stacks =
            self.entity_interact_loot_at(lp, table, target, Some(actor), tool.as_ref());
        let kind = crate::game::native_hooks::mob_kind(&lp.common.lv.entities.mobs[index]);
        let player = Some(self.native_acting_id(lp));
        self.native_use_drops(
            lp,
            table,
            feet,
            None,
            Some((id, &kind)),
            player,
            tool.as_ref(),
            &mut stacks,
        );
        for d in stacks {
            self.spawn_at_location(lp, at, 0.0, d);
        }
        self.server_play_sound("minecraft:entity.armadillo.brush", feet, 1.0, 1.0);
        let ctx = self.who_context(lp, Some(Who::Mob(id)), None);
        self.post_game_event(lp, "minecraft:entity_interact", feet, ctx);
        // ItemStack.hurtAndBreak(16).
        if !lp.common.pl.creative
            && let Some(stack) = tool
        {
            let max = self
                .common
                .res
                .items()
                .get(&stack.item)
                .map_or(0, |i| i.max_damage);
            if max > 0 {
                self.damage_held(lp, 16);
            }
        }
        true
    }
}

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;
