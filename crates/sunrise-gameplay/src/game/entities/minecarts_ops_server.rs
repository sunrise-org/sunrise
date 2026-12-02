//! Server-side minecart operations split from common `minecarts.rs`, `minecarts/hit.rs`, and `minecarts/save_lending.rs`.
use crate::game::ServerGame;
use crate::game::minecarts_server::CartHit;
use sunrise_core::{geometry::Vec3, random::RandomSource};
use sunrise_game_data::sound_source::BLOCKS;
use sunrise_gameplay_common::game::minecarts::{
    CART_KEY_Y, CartKind, Minecart, TNT_PRIME_EVENT, cart_is_destroyed,
};
use sunrise_items::items::ItemStack;
use sunrise_level::containers::BlockEntity;

impl ServerGame<'_> {
    #[inline(always)]
    fn with_extracted_cart_global_lease<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        work: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn, &mut Minecart) -> R,
    ) -> R {
        let _save_lease = sunrise_sim::join_seq::visibility::PassLease::enter();
        let mut cart = lp
            .common
            .lv
            .entities
            .carts
            .extract(lp.common.lv.entities.carts[index].core.join)
            .unwrap();
        let result = work(self, lp, &mut cart);
        lp.common.lv.entities.carts.put_back(index, cart);
        result
    }
    /// `getDismountLocationForPassenger`: beside the cart's motion direction,
    /// else on top.
    pub(in crate::game) fn dismount_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) {
        let id = lp.common.lv.entities.carts[i].core.id;
        if lp.common.pl.riding == Some(id) && !self.native_may_leave(lp, id) {
            return;
        }
        lp.common.pl.riding = None;
        if self.dismount_in_portal(lp, lp.common.lv.entities.carts[i].core.position) {
            return;
        }
        let target = self.cart_player_dismount_target(lp, i);
        let from = lp.common.pl.player.as_ref().map(|player| player.position);
        if let Some(p) = lp.common.pl.player.as_mut() {
            p.position = target;
            p.velocity = Vec3::ZERO;
        }
        super::minecarts_server::section_steps::tell_player(
            lp,
            self,
            from.map(|from| (from, target)),
        );
    }

    /// The slots of the cart `id`, for a command: `getChestVehicleItem` and
    /// `setChestVehicleItem` first unpack its loot table with no player, so
    /// no `player_generates_container_loot` fires later. While its menu is
    /// open the live slots are the placeholder copy (`open_cart_container`).
    pub fn edit_cart_slots<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        edit: impl FnOnce(&mut Vec<Option<ItemStack>>) -> R,
    ) -> Option<R> {
        let i = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .position(|c| c.core.id == id)?;
        self.unpack_loot(
            lp,
            sunrise_gameplay_common::game::container_loot_level::LootTarget::Cart(id),
            None,
        );
        match lp
            .common
            .lv
            .world
            .block_entities
            .get_mut(&(i32::MAX - 15, CART_KEY_Y, id as i32))
        {
            Some(BlockEntity::Chest(open)) => Some(edit(open)),
            _ => Some(
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(i, |c| edit(&mut c.items)),
            ),
        }
    }

    /// `Containers.dropContents`: spill a vehicle's inventory from the entity
    /// position `at`: each slot (an empty one too) from a spot in its block,
    /// in pieces of 10 to 30 with the level random's scatter, no pickup
    /// delay. `AbstractChestBoat.remove` and `AbstractMinecartContainer.remove`
    /// spill this way for a destroying removal (kill or discard), and
    /// `chestVehicleDestroyed` again for the emptied container.
    pub(in crate::game) fn drop_vehicle_contents(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        items: &[Option<ItemStack>],
    ) {
        for stack in items {
            let count = stack.as_ref().map_or(0, |s| s.count);
            let pieces = sunrise_world::level::removal::drop_item_stack_at(
                &mut lp.common.lv.world.random,
                at,
                count,
            );
            if let Some(stack) = stack {
                for piece in pieces {
                    let piece_stack = ItemStack {
                        count: piece.count,
                        ..stack.clone()
                    };
                    self.spawn_item(lp, piece_stack, piece.pos, piece.motion, 0);
                }
            }
        }
    }

    /// `MinecartTNT.primeFuse`: fuse 80, then `Level.broadcastEntityEvent`
    /// (`EntityEvent.TNT_PRIME`, 70) and, unless the cart is silent,
    /// `SoundEvents.TNT_PRIMED` on `SoundSource.BLOCKS`. A client that
    /// receives 70 only sets the fuse (`handleEntityEvent`).
    pub(in crate::game) fn prime_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        c: &mut Minecart,
    ) {
        if !self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES)
        {
            return;
        }
        c.fuse = 80;
        let at = [c.core.position.x, c.core.position.y, c.core.position.z];
        let id = c.core.id as i32;
        self.lan_entity_event(lp, id, TNT_PRIME_EVENT, at);
        if !self.entity_silent(lp, c.core.id) {
            self.server_play_sound_on(BLOCKS, "minecraft:entity.tnt.primed", at, 1.0, 1.0);
        }
    }

    /// `VehicleEntity.hurtServer`: shake, add the damage, break past 40 (at
    /// once for creative players); TNT minecarts prime instead when moving
    /// or hurt by fire or an explosion (`damageSourceIgnitesTnt`).
    pub fn hurt_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        damage: f32,
        creative: bool,
        fire: bool,
        hit: CartHit,
    ) {
        self.hurt_cart_result(lp, i, damage, creative, fire, hit);
    }

    /// `VehicleEntity.destroy(level, dropItem)`: the cart's item, carrying the
    /// vehicle's `CustomName` as `DataComponents.CUSTOM_NAME`.
    pub(in crate::game) fn cart_drop(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        kind: CartKind,
        id: u32,
    ) -> ItemStack {
        let mut stack = ItemStack::new(kind.item(), 1);
        if let Some(name) = self
            .common
            .persist_raw(&lp.common, id)
            .and_then(|raw| raw.get("CustomName"))
        {
            let text = sunrise_sim::entity_nbt::name_text(name);
            stack.data_mut().custom_name = Some(sunrise_game_data::scoreboard::component_tag(
                &text.component(),
            ));
        }
        stack
    }

    /// `chestVehicleDestroyed`'s `angerNearbyPiglins`, for a container cart
    /// (`AbstractMinecartContainer`) that the hit's direct entity, a player,
    /// broke.
    pub(in crate::game) fn cart_destroy_angers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        hit: CartHit,
        kind: CartKind,
    ) {
        if hit.by_player && kind.slots() > 0 {
            self.anger_piglins(lp, true);
        }
    }

    /// Accepted damage is distinct from survival, destruction, or TNT priming.
    pub fn hurt_cart_result(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        mut damage: f32,
        creative: bool,
        fire: bool,
        hit: CartHit,
    ) -> bool {
        let id = lp.common.lv.entities.carts[i].core.id;
        let join = lp.common.lv.entities.carts[i].core.join;
        let target = crate::game::commands::Target::Cart(id);
        if lp.common.lv.persist.destroying_vehicles.contains(&target)
            || lp
                .common
                .lv
                .persist
                .preparing_vehicle_removals
                .contains(&target)
        {
            return false;
        }
        let kind = lp.common.lv.entities.carts[i].kind.id();
        let mut cancel = false;
        self.native_vehicle_damage(lp, kind, &mut damage, &mut cancel);
        if cancel {
            return false;
        }
        let Some(i) = lp.common.lv.entities.carts.iter().position(|c| {
            c.core.id == id
                && c.core.join == join
                && !lp
                    .common
                    .lv
                    .persist
                    .removals
                    .contains(&crate::game::commands::Target::Cart(id))
        }) else {
            return true;
        };
        let destroyed = lp.common.lv.entities.carts.update(i, |c| {
            c.hurt_dir = -c.hurt_dir;
            c.hurt_time = 10;
            c.damage += damage * 10.0;
            // MinecartTNT.shouldSourceDestroy: fire and explosions destroy
            // (so ignite) a TNT cart whatever damage it has taken.
            cart_is_destroyed(creative, c.damage, fire && c.kind == CartKind::Tnt)
        });
        // VehicleEntity.hurtServer: `gameEvent(ENTITY_DAMAGE, source.getEntity())`.
        let hurt_at = lp.common.lv.entities.carts[i].core.position.components();
        self.entity_event_by(lp, "minecraft:entity_damage", hurt_at, hit.by);
        if destroyed {
            let speed = lp.common.lv.entities.carts[i].core.velocity.x
                * lp.common.lv.entities.carts[i].core.velocity.x
                + lp.common.lv.entities.carts[i].core.velocity.z
                    * lp.common.lv.entities.carts[i].core.velocity.z;
            let tnt_prime = lp.common.lv.entities.carts[i].kind == CartKind::Tnt
                && (fire || speed >= f64::from(0.01f32));
            if tnt_prime {
                self.with_extracted_cart_global_lease(lp, i, |game, lp, c| {
                    // MinecartTNT.destroy: prime instead of breaking.
                    if c.fuse < 0 {
                        game.prime_cart(lp, c);
                        c.fuse = c.random.next_int_bound(20).unwrap_or(0)
                            + c.random.next_int_bound(20).unwrap_or(0);
                    }
                });
            } else {
                let join = lp.common.lv.entities.carts[i].core.join;
                let at = lp.common.lv.entities.carts[i].core.position.components();
                self.native_vehicle_destroy(lp, lp.common.lv.entities.carts[i].kind.id(), at);
                if !lp.common.lv.entities.carts.iter().any(|c| {
                    c.core.id == id
                        && c.core.join == join
                        && !lp.common.lv.persist.removals.contains(&target)
                }) {
                    return true;
                }
                let Some(cart) = lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .find(|c| c.core.id == id && c.core.join == join)
                else {
                    return true;
                };
                let (kind, slots) = (cart.kind, cart.items.len());
                let _save_lease = sunrise_sim::join_seq::visibility::PassLease::enter();
                if self.kill_vehicle_object(lp, target) && !creative {
                    self.entity_killed_event(lp, at, false);
                    if self
                        .common
                        .ui
                        .rules
                        .bool_at(sunrise_game_data::gamerules::vanilla::ENTITY_DROPS)
                    {
                        self.spawn_item_own(lp, self.cart_drop(lp, kind, id), at, 10);
                        self.drop_vehicle_contents(lp, at, &vec![None; slots]);
                        // ...and angers the piglins that see the player who broke it.
                        self.cart_destroy_angers(lp, hit, kind);
                    }
                }
            }
        }
        true
    }
}

use sunrise_gameplay_common::game::minecarts::CartDismountGameExt as _;
