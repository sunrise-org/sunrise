use crate::game::ServerGame;
use sunrise_gameplay_common::game::item_abilities::ability;
use sunrise_sim::mobs::happy_ghast;

impl ServerGame<'_> {
    /// `HappyGhast.mobInteract`. Returns whether the click was used.
    pub fn interact_happy_ghast(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        item: &str,
    ) -> bool {
        let m = &lp.common.lv.entities.mobs[index];
        if !m.alive() || Some(m.core.id) == lp.common.pl.riding {
            return false;
        }
        if m.is_baby() {
            // Animal.mobInteract: food grows it up.
            return false;
        }
        let at = m.center();
        let sneaking = self.server_acting_sneak(lp);
        let harnessed = m.extra.body_id().is_some();
        // Equippable.equipOnInteract: a harness goes on a bare adult.
        if item.ends_with("_harness") && item.starts_with("minecraft:") && !harnessed {
            let held = lp.common.pl.inventory[lp.common.pl.selected]
                .clone()
                .map(|mut stack| {
                    stack.count = 1;
                    stack
                });
            lp.common.lv.entities.mobs[index].extra.set_body_stack(held);
            self.server_play_sound("minecraft:entity.happy_ghast.equip", at, 1.0, 1.0);
            self.consume_held(lp);
            let id = lp.common.lv.entities.mobs[index].core.id;
            let pos = lp.common.lv.entities.mobs[index].core.position;
            self.mob_equip_event(lp, id, [pos.x, pos.y, pos.z], true);
            return true;
        }
        // Equippable.canBeSheared: shears take the harness off again.
        if self.held_shears(lp, ability::SHEARS_REMOVE_ARMOR)
            && harnessed
            && !sneaking
            && let Some(harness) = lp.common.lv.entities.mobs[index].take_body_equipment()
        {
            self.server_play_sound("minecraft:entity.happy_ghast.unequip", at, 1.0, 1.0);
            self.spawn_item(lp, harness, at, [0.0, 0.2, 0.0], 10);
            self.damage_held_tool(lp);
            let id = lp.common.lv.entities.mobs[index].core.id;
            let pos = lp.common.lv.entities.mobs[index].core.position;
            self.mob_equip_event(lp, id, [pos.x, pos.y, pos.z], false);
            return true;
        }
        if harnessed && !sneaking {
            // doPlayerRide: `player.startRiding(this)`, which keeps the
            // rider's view (`ServerPlayer.startRiding`'s `Relative.ROTATION`).
            let id = lp.common.lv.entities.mobs[index].core.id;
            // `startRiding` without `force` asks `canAddPassenger`: a fifth rider is refused.
            let aboard = self.seated_passenger_count(lp, id);
            if !sunrise_sim::mobs::riders::can_add_passenger(
                &lp.common.lv.entities.mobs[index],
                aboard,
            ) || !self.native_may_board(lp, id)
            {
                return true;
            }
            self.break_leash(lp, id, true, false);
            let was_empty = lp.common.lv.entities.mobs[index].rider.is_none();
            // addPassenger: the rider is not standing on top, so no still
            // timeout.
            lp.common.lv.entities.mobs[index].extra.counter = 0;
            lp.common.pl.mount.reset_jump();
            if was_empty {
                let down = happy_ghast::goggles(true, &lp.common.lv.entities.mobs[index]);
                let _ = self.handle_mob_events(lp, vec![down]);
            }
            self.start_riding(lp, id);
            return true;
        }
        false
    }
}

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;

use sunrise_gameplay_common::game::item_use_stacks::ItemUseStacksGameExt1 as _;
