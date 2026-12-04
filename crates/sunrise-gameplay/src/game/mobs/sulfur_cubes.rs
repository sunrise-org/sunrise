//! Sulfur cubes on the game side (`SulfurCube.mobInteract`, `pickUpItem`,
//! `remove`): feeding babies, swallowing a held block, shearing it back
//! out, lighting an explosive one, swallowing blocks from the ground and
//! splitting into two babies.
use crate::game::ServerGame;
use sunrise_core::position::BlockPos;
use sunrise_game_data::text::Text;
use sunrise_gameplay_common::game::item_abilities::ability;
use sunrise_items::items::ItemStack;
use sunrise_sim::mobs::{Species, Who, sulfur_cube};

impl ServerGame<'_> {
    /// Spit the swallowed block out on top (`EntityAttachment.PASSENGER`).
    pub(in crate::game::server_side) fn eject_sulfur_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) {
        let m = &mut lp.common.lv.entities.mobs[index];
        let Some(item) = m.take_body_equipment() else {
            return;
        };
        let at = [
            m.core.position.x,
            m.core.position.y + f64::from(m.height()),
            m.core.position.z,
        ];
        self.spawn_item(lp, item, at, [0.0, 0.2, 0.0], 10);
    }
    /// `SulfurCube.mobInteract`. Returns whether the click was used.
    pub fn interact_sulfur_cube(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        item: &str,
    ) -> bool {
        let m = &lp.common.lv.entities.mobs[index];
        if m.species() != Species::SulfurCube || !m.alive() {
            return false;
        }
        if m.is_baby() {
            // Slime balls grow a baby up by a tenth (`canAgeUp`: not while an
            // age lock holds it).
            if !m.kind.food.iter().any(|f| f == item) || !sunrise_sim::mobs::ai::can_age_up(m) {
                return false;
            }
            let m = &mut lp.common.lv.entities.mobs[index];
            let secs = (-m.extra.age / 20) as f32 * 0.1;
            // AgeableMob.ageUp: a grown cube is size 2 (SulfurCube.ageBoundaryReached).
            sunrise_sim::mobs::ai::age_up(m, secs as i32, false);
            self.consume_held(lp);
            self.sulfur_sound(lp, index, "entity.small_sulfur_cube.eat");
            return true;
        }
        if sulfur_cube::primed(m) {
            return false;
        }
        let explosive = sulfur_cube::archetype(m).is_some_and(|a| a.explosion.is_some());
        if explosive && matches!(item, "minecraft:flint_and_steel" | "minecraft:fire_charge") {
            if !self
                .common
                .ui
                .rules
                .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES)
            {
                let message = Text::translate("block.minecraft.tnt.disabled", &[]);
                self.server_send_overlay_message(lp, message);
                return false;
            }
            sulfur_cube::prime(&mut lp.common.lv.entities.mobs[index], false);
            if item == "minecraft:flint_and_steel" {
                self.damage_held_tool(lp);
            } else {
                self.consume_held(lp);
            }
            self.award_stat(lp, "used", item, 1);
            return true;
        }
        if self.held_shears(lp, ability::SHEARS_REMOVE_ARMOR) && sulfur_cube::has_body(m) {
            // shear: out comes the block, and nothing is swallowed for 5 s.
            let sheared = lp.common.lv.entities.mobs[index]
                .extra
                .body_stack()
                .map(|s| s.item.clone());
            self.eject_sulfur_block(lp, index);
            lp.common.lv.entities.mobs[index].extra.ints[3] = sulfur_cube::PICKUP_TIMER;
            self.sulfur_sound(lp, index, "entity.sulfur_cube.eject");
            self.damage_held_tool(lp);
            // gameEvent(SHEAR, player).
            let at = lp.common.lv.entities.mobs[index].core.position;
            let ctx = self.who_context(lp, Some(Who::Player), None);
            self.post_game_event(lp, "minecraft:shear", [at.x, at.y, at.z], ctx);
            // CriteriaTriggers.PLAYER_SHEARED_EQUIPMENT with the body block.
            if let Some(body) = sheared {
                let target = self.mob_entity(lp, &lp.common.lv.entities.mobs[index]);
                self.trigger_item_entity(
                    lp,
                    "minecraft:player_sheared_equipment",
                    &ItemStack::new(&body, 1),
                    &target,
                );
            }
            return true;
        }
        if sulfur_cube::swallowable(m, item) {
            // equipItem: not the same block again; the old one comes out.
            if m.extra.body_id() == Some(item) {
                return false;
            }
            self.eject_sulfur_block(lp, index);
            let held = lp.common.pl.inventory[lp.common.pl.selected]
                .clone()
                .map(|s| ItemStack { count: 1, ..s });
            lp.common.lv.entities.mobs[index].extra.set_body_stack(held);
            self.consume_held(lp);
            self.sulfur_sound(lp, index, "entity.sulfur_cube.absorb");
            // Entity.gameEvent(ENTITY_INTERACT): the cube is the source.
            let (id, at) = (
                lp.common.lv.entities.mobs[index].core.id,
                lp.common.lv.entities.mobs[index].core.position,
            );
            let ctx = self.who_context(lp, Some(Who::Mob(id)), None);
            self.post_game_event(lp, "minecraft:entity_interact", [at.x, at.y, at.z], ctx);
            return true;
        }
        if item == "minecraft:bucket" {
            self.bucket_sulfur_cube(lp, index);
            return true;
        }
        false
    }

    /// `Bucketable.bucketMobPickup` for a sulfur cube
    /// (`SulfurCube.canBePickedUpWithBucket`: an empty bucket), as the water
    /// bucket's mobs are picked up in `interact_mob`.
    pub(in crate::game::server_side) fn bucket_sulfur_cube(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) {
        let held = self.common.held(&lp.common).cloned();
        let at = lp.common.lv.entities.mobs[index].center();
        self.server_play_sound("minecraft:item.bucket.fill_sulfur_cube", at, 1.0, 1.0);
        // getBucketItemStack, then saveToBucketTag.
        let mut filled = ItemStack::new("minecraft:sulfur_cube_bucket", 1);
        filled.extra = Some(Box::new(sunrise_sim::entity_nbt::bucket_components(
            &lp.common.lv.entities.mobs[index],
        )));
        self.trigger_item(lp, "minecraft:filled_bucket", &filled);
        // PlayerInteractTrigger: the bucket as it was, and the cube picked up.
        if let Some(stack) = &held {
            let target = self.mob_entity(lp, &lp.common.lv.entities.mobs[index]);
            self.trigger_item_entity(
                lp,
                "minecraft:player_interacted_with_entity",
                stack,
                &target,
            );
        }
        let id = lp.common.lv.entities.mobs[index].core.id;
        // Leashable.dropLeash, then discard.
        self.break_leash(lp, id, true, false);
        self.remove_mob_now(lp, id, false);
        // ItemUtils.createFilledResult.
        self.filled_result(lp, filled);
        if let (Some(player), Some(name)) = (
            self.server.players.actor_uuid(),
            self.server.players.actor_name().map(str::to_owned),
        ) {
            self.native_player_bucket_entity(lp, player, &name, id as i32, "minecraft:sulfur_cube");
        }
    }
    /// The resident sulfur cubes whose adopted body (`adopted_body`, the
    /// body `collectEquipmentChanges` last took) explodes, with its fuse:
    /// their cached `explosionData`, which `primeWhenOnPoweredPosition` may
    /// use this tick although the body has changed since.
    pub fn sulfur_cubes_adopted_explosive(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec<(u32, i32)> {
        lp.common
            .lv
            .entities
            .mobs
            .iter()
            .filter(|m| m.species() == Species::SulfurCube)
            .filter_map(|m| Some((m.core.id, sulfur_cube::adopted_explosion(m)?.0)))
            .collect()
    }
    /// `SulfurCube.primeWhenOnPoweredPosition`: an explosive cube standing in
    /// or next to redstone power lights its fuse (`getBestOwnOrNeighbourSignal`;
    /// no block has an own signal, so the neighbour signal is all there is).
    /// Only the cubes `primable` names (an adopted explosive body when the
    /// tick started) can: `canExplode` and `primeTime` both read the cached
    /// `explosionData`, so the fuse is that body's, not the live one's.
    pub fn sulfur_cube_power_priming(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        primable: &[(u32, i32)],
    ) {
        if !self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES)
        {
            return;
        }
        // Vanilla calls primeWhenOnPoweredPosition from SulfurCube.tick,
        // not from a block-change callback. Frozen descendants never poll power.
        let blocked = self.mobs_below_off_level(lp);
        for i in 0..lp.common.lv.entities.mobs.len() {
            let m = &lp.common.lv.entities.mobs[i];
            if blocked.contains(&m.core.id)
                || m.species() != Species::SulfurCube
                || !m.alive()
                || sulfur_cube::primed(m)
            {
                continue;
            }
            let Some(&(_, fuse)) = primable.iter().find(|(id, _)| *id == m.core.id) else {
                continue;
            };
            let at = BlockPos::new(
                m.core.position.x.floor() as i32,
                m.core.position.y.floor() as i32,
                m.core.position.z.floor() as i32,
            );
            let signal = self.with_level(lp, |b, level, ticks| {
                b.best_neighbor_signal(level, ticks, at)
            });
            if signal != 0 {
                sulfur_cube::prime_with_fuse(&mut lp.common.lv.entities.mobs[i], false, fuse);
            }
        }
    }
    /// `SulfurCubeSearchForItemsGoal` and `pickUpItem`: an adult with nothing
    /// inside hops to a block it can swallow within 8 and takes it in.
    pub fn sulfur_cube_pickups(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let griefing = self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::MOB_GRIEFING);
        for i in 0..lp.common.lv.entities.mobs.len() {
            let m = &lp.common.lv.entities.mobs[i];
            if m.species() != Species::SulfurCube
                || !self.common.creatures.ticked.contains(&m.core.id)
            {
                continue;
            }
            if !m.alive() || m.is_baby() || sulfur_cube::has_body(m) || m.extra.ints[3] > 0 {
                lp.common.lv.entities.mobs[i].extra.point = None;
                continue;
            }
            let reach = m
                .bounds()
                .inflate(sunrise_core::geometry::Vec3::new(8.0, 8.0, 8.0));
            let pos = m.core.position;
            let best = lp
                .common
                .lv
                .entities
                .dropped
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.pickup_delay == 0
                        && reach.contains(e.core.position)
                        && sulfur_cube::swallowable(m, &e.stack.item)
                })
                .map(|(j, e)| (j, e.core.position.distance_squared(pos)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((j, _)) = best else {
                lp.common.lv.entities.mobs[i].extra.point = None;
                continue;
            };
            // Mob.aiStep: items within the box grown by (1, 0, 1).
            let touch = m
                .bounds()
                .inflate(sunrise_core::geometry::Vec3::new(1.0, 0.0, 1.0));
            let e = &lp.common.lv.entities.dropped[j];
            let close = touch.contains(e.core.position);
            lp.common.lv.entities.mobs[i].extra.point =
                Some([e.core.position.x, e.core.position.y, e.core.position.z]);
            if !griefing || !close {
                continue;
            }
            let thrown_by_player = e
                .thrower
                .is_some_and(|uuid| Some(uuid) == self.common.level.player_uuid);
            let mut swallowed = e.stack.clone();
            swallowed.count = 1;
            let (taken_item, id) = (e.clone(), lp.common.lv.entities.mobs[i].core.id);
            self.server_mob_take_item(lp, &taken_item, id);
            let e = &mut lp.common.lv.entities.dropped[j];
            e.stack.count -= 1;
            if e.stack.count == 0 {
                self.remove_dropped(lp, j);
            }
            let m = &mut lp.common.lv.entities.mobs[i];
            m.extra.set_body_stack(Some(swallowed.clone()));
            m.extra.point = None;
            self.sulfur_sound(lp, i, "entity.sulfur_cube.absorb");
            if thrown_by_player {
                let target = self.mob_entity(lp, &lp.common.lv.entities.mobs[i]);
                self.trigger_item_entity(
                    lp,
                    "minecraft:thrown_item_picked_up_by_entity",
                    &swallowed,
                    &target,
                );
            }
        }
    }
}

impl ServerGame<'_> {
    pub(in crate::game::server_side) fn sulfur_sound(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        sound: &str,
    ) {
        let at = lp.common.lv.entities.mobs[index].center();
        self.server_play_sound(&format!("minecraft:{sound}"), at, 1.0, 1.0);
    }
}

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::item_use_stacks::ItemUseStacksGameExt1 as _;

use sunrise_gameplay_common::game::powder_snow::FilledResultGameExt as _;
