//! Removing an entity for native server mods, through an `EntityRef`
//! (docs/modding/src/how-to/native-mods.md, "Entity and level handles", #7387): `Entity.discard`
//! and `Entity.remove` with a reason. Nothing dies and nothing drops loot.
//! `Entity.spawnAtLocation` drops an item at one.
//! `Entity.setRemoved` tells the world at the call: the handle and selectors stop finding it,
//! passengers get off and mods hear it leave. Inside a transaction the handle stops finding it at
//! the call and the rest waits for the root commit (`transactions/entities.rs`); an abort leaves
//! it as it was. A mob's list entry is marked at once too; the other
//! kinds stay in their lists until the level's next sweep of departed
//! entities, a few times per tick, so a hook that removes one never shifts the
//! lists the game is walking. A container vehicle spills before its logical removal;
//! only taking the row out of its list waits for the sweep.
use super::commands::Target;
use crate::game::server_side::lan_entities::candidate_entity_id;
use mod_api::{EntityRef, LevelWriteError, RemovalReason};
use sunrise_core::geometry::Vec3;
use sunrise_items::items::ItemStack;
use sunrise_sim::entities::ItemEntity;

impl crate::game::ServerGame<'_> {
    /// Removes the entity with no death and no loot (`Entity.discard`): a
    /// chest boat or a minecart with a chest still drops what it holds, and
    /// a boat its lead, as vanilla's `remove` does. False for a player, a dragon part,
    /// or a stale handle.
    pub fn entity_discard(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> bool {
        self.entity_remove(lp, entity, RemovalReason::Discarded)
    }
    /// Removes the entity for `reason` (`Entity.remove`): `Discarded`, as
    /// `discard`, or `Killed`, which also runs a mob's effects that act on
    /// removal (Oozing's slimes, Weaving's cobwebs, Wind Charged's burst),
    /// still with no death and no loot. False for a player, a dragon part, or a stale
    /// handle. An entity of a parked level is removed in that level, entered for the removal as
    /// `kill_target` enters it; a transaction does not refuse it, and the removal journals under
    /// that level's key.
    pub fn entity_remove(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        reason: RemovalReason,
    ) -> bool {
        if let Some(t) = self.parked_entity_target(lp, entity) {
            return self
                .in_target_level(lp, t, |game, lp| game.entity_remove(lp, entity, reason))
                .unwrap_or(false);
        }
        let killed = reason == RemovalReason::Killed;
        match self.native_entity_target(lp, entity) {
            // A part leaves the level with its dragon, never alone.
            None | Some(Target::Player | Target::Guest(_) | Target::DragonPart(_)) => false,
            Some(t) if lp.common.lv.persist.preparing_vehicle_removals.contains(&t) => false,
            Some(t)
                if self
                    .common
                    .journal_removal(&mut lp.common, entity, t, killed) =>
            {
                true
            }
            Some(Target::Mob(id)) => {
                self.remove_mob_now(lp, id, killed);
                true
            }
            Some(t) => {
                self.remove_target_now(lp, entity, t);
                true
            }
        }
    }
    /// Kills the entity as `/kill` does (`Entity.kill(ServerLevel)` and
    /// `LivingEntity.kill(ServerLevel)` -> `hurtServer(level, damageSources().genericKill(), Float.MAX_VALUE)`):
    /// a living entity falls and drops its loot, and any other entity is removed
    /// and posts `minecraft:entity_die`. Reaches entities in parked dimensions.
    /// An open transaction stages the kill in its level; its effects wait for
    /// the root commit. A live target that refuses the kill returns `Ok(false)`.
    pub fn entity_kill(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Result<bool, LevelWriteError> {
        if !self.common.is_logical_server() {
            return Err(LevelWriteError::Unavailable);
        }
        if self.common.native_lifecycle.epoch() != Some(entity.epoch())
            || self.server.held_out.contains(&entity.id())
        {
            return Err(LevelWriteError::Stale);
        }
        let sunrise_sim::join_seq::residency::table::EntityLookup::Found { location, value } =
            self.server_resident_entity(lp, entity.id())
        else {
            return Err(LevelWriteError::Stale);
        };
        if matches!(value, Target::DragonPart(_)) {
            return Ok(false);
        }
        let dimension = location.owner.dimension;
        // A level whose commit is still telling takes the kill behind it, as the level in place does.
        if self.common.transactions.is_empty() && !self.common.is_telling(dimension) {
            return Ok(self.kill_target(lp, value));
        }
        if dimension == lp.common.lv.dim().key() {
            if !self.can_kill_target_in_level(lp, value) {
                return Ok(false);
            }
            if self.journal_kill(&mut lp.common, dimension, entity) {
                Ok(true)
            } else {
                Ok(self.kill_target(lp, value))
            }
        } else {
            Ok(self
                .in_target_level(lp, value, |game, lp| {
                    if !game.can_kill_target_in_level(lp, value) {
                        return false;
                    }
                    if game.journal_kill(&mut lp.common, dimension, entity) {
                        true
                    } else {
                        game.kill_target(lp, value)
                    }
                })
                .unwrap_or(false))
        }
    }
    /// `Entity.setRemoved` of `t`, which `entity` names and is no mob, player or dragon part.
    pub(in crate::game::server_side) fn remove_target_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        t: Target,
    ) {
        let id = entity.id();
        if matches!(t, Target::Boat(_) | Target::Cart(_)) {
            self.with_vehicle_removal_effects(
                lp,
                t,
                |game, lp| game.prepare_vehicle_removal(lp, t, id),
                |game, lp| {
                    // Keep the logical removal visible after the guard is released.
                    lp.common.lv.persist.removals.push(t);
                    lp.common.lv.persist.notified_vehicle_removals.insert(id);
                    game.score_destroyed_vehicle_once(lp, id);
                    game.native_entity_left(lp, id);
                },
            );
            return;
        }
        let position = self.target_position(lp, t);
        // `Entity.setRemoved`: the reason first, so the hooks below see
        // it removed; then the riding links are ended and the level is told.
        let mount = self.native_vehicle_id(lp, t);
        lp.common.lv.persist.removals.push(t);
        if let Some(vehicle) = mount {
            // The object is already leaving even if its dismount is vetoed.
            self.native_mob_may_ride(lp, entity.id(), vehicle, false);
            self.release_removed_vehicle(lp, vehicle);
        }
        self.retire_vehicle_registration(lp, t);
        if matches!(
            t,
            Target::Stand(_) | Target::Tnt(_) | Target::Other(_) | Target::Cushion(_)
        ) {
            // The physical sweep uses the same destruction paths, but a
            // passenger veto here must not trigger another attempt there.
            lp.common
                .lv
                .persist
                .notified_vehicle_removals
                .insert(entity.id());
        }
        if let Some([_, y, _]) = position {
            self.dismount_removed_passengers(lp, entity.id(), y);
        }
        self.native_entity_left(lp, entity.id());
    }
    /// Drops `stack` at the entity's feet, `y_offset` above
    /// (`Entity.spawnAtLocation`), or 0.15 out along a frame or painting's
    /// horizontal facing (`HangingEntity.spawnAtLocation`), moving as a new item does, with the
    /// default pickup delay: the item entity. None for an empty stack or an
    /// unknown item, a stale handle, a player in another level, or an item a
    /// mod kept out.
    pub(in crate::game) fn entity_spawn_at_location(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        stack: ItemStack,
        y_offset: f32,
    ) -> Option<EntityRef> {
        if self.entity_ids_exhausted() {
            return None;
        }
        if !self.stack_spawns(&stack) {
            return None;
        }
        let target = self.native_entity_target(lp, entity)?;
        if let Target::Guest(conn) = target
            && self.command_guest(conn)?.dimension != lp.common.lv.dim().id()
        {
            return None;
        }
        let at = self.target_position(lp, target)?;
        let [x, y, z] = match target {
            Target::Frame(id) => {
                let frame = lp
                    .common
                    .lv
                    .entities
                    .item_frames
                    .iter()
                    .find(|frame| frame.id == id)?;
                super::frames::hanging_drop_position(at, frame.step())
            }
            Target::Painting(id) => {
                let painting = lp
                    .common
                    .lv
                    .entities
                    .paintings
                    .iter()
                    .find(|painting| painting.id == id)?;
                super::frames::hanging_drop_position(at, painting.step())
            }
            _ => at,
        };
        // Found by its id: the hooks the spawn runs may add entities after it.
        let id = candidate_entity_id(self.server.next_entity);
        self.spawn_at_location(lp, Vec3::new(x, y, z), f64::from(y_offset), stack);
        lp.common
            .lv
            .entities
            .dropped
            .iter()
            .rev()
            .any(|d| d.core.id == id)
            .then(|| EntityRef::new(entity.epoch(), id))
    }
    /// A mob leaves the level: its effects act first when it was killed.
    pub fn remove_mob_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        killed: bool,
    ) {
        self.remove_mob_after(lp, id, killed, |_, _lp| {});
    }

    /// Run the caller's preparation and the killed effects while the mob still resolves.
    pub(in crate::game::server_side) fn remove_mob_after(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        killed: bool,
        prepare: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn),
    ) {
        if !lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| m.core.id == id && !m.removed)
        {
            return;
        }
        if self
            .with_removal_preparation(lp, Target::Mob(id), |game, lp| {
                prepare(game, lp);
                if killed {
                    game.mob_removal_effects(lp, id);
                }
            })
            .is_some()
            && lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .any(|m| m.core.id == id && !m.removed)
        {
            self.finish_mob_removal(lp, id);
        }
    }

    /// `Entity.setRemoved` for a mob, also reached by the tick and the root
    /// transaction commit. A departing rider gets off before its own passengers.
    pub(in crate::game::server_side) fn finish_mob_removal(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        let Some(mob) = self.mob_object_mut(lp, id) else {
            return;
        };
        mob.removed = true;
        let position = mob.core.position;
        self.server.last_hurt_by_player.remove(&id);
        self.dismount_mob(lp, id);
        self.dismount_removed_passengers(lp, id, position.y);
        if self.has_seated_passengers(lp, id)
            && let Some(mob) = self.common.mob_object(&lp.common, id)
        {
            let vehicle = sunrise_gameplay_common::game::entity_memory::RemovedVehicle::Mob {
                position,
                kind: crate::game::native_hooks::mob_kind(mob),
            };
            self.retain_removed_vehicle(lp, id, vehicle);
        }
        self.native_entity_left(lp, id);
    }
    /// What a killed mob's effects do on removal (Oozing's slimes, Weaving's cobwebs, Wind
    /// Charged's burst).
    pub(in crate::game::server_side) fn mob_removal_effects(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        let Some(i) = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .position(|m| m.core.id == id)
        else {
            return;
        };
        if !lp.common.lv.entities.mobs[i].extra.effects.is_empty() {
            let m = &lp.common.lv.entities.mobs[i];
            let names: Vec<&'static str> = m
                .extra
                .effects
                .iter()
                .map(|e| e.id.trim_start_matches("minecraft:"))
                .collect();
            let (bounds, silent, mut random) = (m.bounds(), m.silent, m.random.clone());
            self.effects_on_death(lp, &names, bounds, silent, Some(id), Some(&mut random));
            if let Some(m) = lp
                .common
                .lv
                .entities
                .mobs
                .iter_mut()
                .find(|m| m.core.id == id)
            {
                m.random = random;
            }
        }
    }

    /// Retires the item rows for removals already announced by `remove_target_now`. The item pass
    /// also sweeps these while its rows are resident, before it can tick, merge or pick them up.
    pub(in crate::game) fn native_item_removals_flush(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut retired: impl FnMut(&ItemEntity),
    ) {
        #[cfg(feature = "state-digest")]
        let dim = lp.common.lv.dim();
        let dropped = &mut lp.common.lv.entities.dropped;
        lp.common.lv.persist.removals.retain(|target| {
            let Target::Item(id) = *target else {
                return true;
            };
            if let Some(i) = dropped.iter().position(|item| item.core.id == id) {
                retired(&dropped.remove(i));
                crate::game::record_departure!(dim, id, "minecraft:item", Some("discarded"));
            }
            false
        });
    }
    /// Takes out the entities mods removed since the last sweep.
    pub fn native_removals_flush(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        self.native_item_removals_flush(lp, |_| {});
        if lp.common.lv.persist.removals.is_empty() {
            return;
        }
        // Keep every deferred vehicle logically removed while callbacks in
        // this sweep can inspect the remaining physical owning slots.
        let pending = std::mem::take(&mut lp.common.lv.persist.removals);
        let already_marked = self.retire_projectiles_and_mark_deferred_vehicles(lp, &pending);
        self.retire_remaining_deferred_entities(lp, pending, &already_marked);
    }

    #[inline(always)]
    fn retire_projectiles_and_mark_deferred_vehicles(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pending: &[Target],
    ) -> Vec<Target> {
        let mut already_marked = Vec::new();
        for &target in pending {
            match target {
                // Discard already announced the leave. Remove these owning rows
                // before any callback in the sweep can resolve them again.
                Target::Projectile(id) => self.remove_projectile(lp, id),
                Target::Trident(id) => {
                    #[cfg(feature = "state-digest")]
                    if crate::game::state_transcript::is_recording()
                        && lp
                            .common
                            .lv
                            .entities
                            .tridents
                            .iter()
                            .any(|t| t.core.id == id)
                    {
                        crate::game::state_transcript::record_departure(
                            lp.common.lv.dim(),
                            id,
                            "minecraft:trident",
                            Some("discarded"),
                        );
                    }
                    lp.common.lv.entities.tridents.retain(|t| t.core.id != id);
                    self.forget_entity(lp, id);
                }
                Target::Boat(_) | Target::Cart(_)
                    if !lp.common.lv.persist.destroying_vehicles.insert(target) =>
                {
                    already_marked.push(target);
                }
                _ => {}
            }
        }
        already_marked
    }

    #[inline(always)]
    fn retire_remaining_deferred_entities(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pending: Vec<Target>,
        already_marked: &[Target],
    ) {
        for t in pending {
            match t {
                Target::Projectile(_) | Target::Trident(_) => {}
                Target::Crystal(id) => {
                    #[cfg(feature = "state-digest")]
                    if crate::game::state_transcript::is_recording()
                        && lp.common.lv.entities.crystals.iter().any(|c| c.id == id)
                    {
                        crate::game::state_transcript::record_departure(
                            lp.common.lv.dim(),
                            id,
                            "minecraft:end_crystal",
                            Some("discarded"),
                        );
                    }
                    lp.common.lv.entities.crystals.retain(|c| c.id != id);
                }
                Target::Dragon(id) => {
                    if lp
                        .common
                        .lv
                        .entities
                        .dragon
                        .as_ref()
                        .is_some_and(|d| d.id == id)
                    {
                        crate::game::record_departure!(
                            lp.common.lv.dim(),
                            id,
                            "minecraft:ender_dragon",
                            Some("discarded")
                        );
                        self.discard_resident_dragon(lp);
                    }
                }
                Target::Boat(id) | Target::Cart(id) => {
                    let marked = !already_marked.contains(&t);
                    if lp.common.lv.persist.notified_vehicle_removals.remove(&id) {
                        self.take_destroyed_vehicle_row(lp, t, id);
                    } else if marked {
                        // A raw deferred entry still needs the whole removal.
                        lp.common.lv.persist.destroying_vehicles.remove(&t);
                        self.kill_vehicle_object(lp, t);
                    }
                    self.score_destroyed_vehicle_once(lp, id);
                    if marked {
                        lp.common.lv.persist.destroying_vehicles.remove(&t);
                    }
                    self.native_entity_left(lp, id);
                }
                Target::Player | Target::Guest(_) | Target::Mob(_) => {}
                // Both command kill and handle removal already notified this row's
                // leave. Retire its owning slot so tracking drops the row too.
                Target::General(id) => {
                    let rows = &mut lp.common.lv.entities.general.rows;
                    if let Some(index) = rows.iter().position(|row| row.core.id == id) {
                        #[cfg(feature = "state-digest")]
                        let kind = crate::game::state_transcript::is_recording().then(|| {
                            sunrise_gameplay_common::game::entity::Entity::native_type(&rows[index])
                                .into_owned()
                        });
                        rows.remove(index);
                        #[cfg(feature = "state-digest")]
                        if let Some(kind) = kind {
                            crate::game::state_transcript::record_departure(
                                lp.common.lv.dim(),
                                id,
                                kind,
                                Some("discarded"),
                            );
                        }
                        self.forget_entity(lp, id);
                    }
                }
                // The remaining kinds `/kill` already removes with no death.
                t => {
                    self.kill_target_in_level(lp, t);
                }
            }
        }
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

#[cfg(test)]
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt2 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

#[cfg(test)]
mod tests {
    use sunrise_gameplay_common::game::SideGame as _;
    use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
    use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
    use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;
    use {
        sunrise_gameplay_common::game::api_values::StackReadError,
        sunrise_gameplay_common::game::api_values::TryIntoApi,
        sunrise_gameplay_common::game::api_values::test_snapshot,
    };
    #[test]
    #[ignore = "daily"]
    fn pending_item_removal_retracts_membership_before_the_retirement_callback() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_gameplay_common::game::commands_common::Target;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::join_seq::residency::Change;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:diamond", 1),
                    [0.5, 64.0, 0.5],
                    [0.0; 3],
                    0,
                );
                let id = lp.common.lv.entities.dropped[0].core.id;
                let journal = game
                    .common
                    .resident_entities
                    .table
                    .borrow()
                    .producer()
                    .observe_structural_events();
                lp.common.lv.persist.removals.push(Target::Item(id));
                let mut retired = Vec::new();
                game.native_item_removals_flush(lp, |item| {
                    let mut events = Vec::new();
                    journal.drain_into(&mut events);
                    assert!(events.iter().any(|event| matches!(
                        event.change,
                        Change::Remove(identity) if identity.id.get() == item.core.id
                    )));
                    retired.push(item.core.id);
                });
                assert_eq!(retired, [id]);
                assert!(lp.common.lv.entities.dropped.is_empty());
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn destroying_a_cart_spills_all_slots_before_removing_its_row() {
        use super::super::{
            minecarts::{CartKind, Minecart},
            native_entity_refs::tests::with_resident_game,
        };
        use super::*;
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let mut cart = Minecart::new(600, CartKind::Chest, Vec3::new(1.0, 70.0, 2.0));
                cart.items[0] = Some(ItemStack::new("minecraft:stone", 64));
                cart.items[5] = Some(ItemStack::new("minecraft:stone", 19));
                cart.items[26] = Some(ItemStack::new("minecraft:sand", 7));
                lp.common.lv.entities.carts.push(cart);
                let entity = game.entity(lp, 600).unwrap();
                assert!(game.entity_remove(lp, entity, RemovalReason::Killed));
                assert!(game.entity(lp, 600).is_none());
                assert_eq!(lp.common.lv.entities.carts.len(), 1);
                let mut totals = std::collections::BTreeMap::new();
                for item in lp.common.lv.entities.dropped.iter() {
                    *totals.entry(item.stack.item.to_string()).or_insert(0) += item.stack.count;
                }
                assert_eq!(
                    totals,
                    std::collections::BTreeMap::from([
                        ("minecraft:stone".to_owned(), 83),
                        ("minecraft:sand".to_owned(), 7),
                    ])
                );
                let count = lp.common.lv.entities.dropped.len();
                game.native_removals_flush(lp);
                assert!(lp.common.lv.entities.carts.is_empty());
                assert_eq!(lp.common.lv.entities.dropped.len(), count);
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn selectors_stop_matching_a_discarded_entity_before_the_sweep() {
        use super::super::{
            commands::OtherEntity,
            native_entity_refs::tests::{fixture_resident_column, with_game},
        };
        use sunrise_core::geometry::Vec3;

        with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                lp.lv.others.0.push(OtherEntity {
                    size_answer: None,
                    attachment_lifetime: Default::default(),
                    knot_check: None,
                    eye: None,
                    join: Default::default(),
                    display: None,
                    interaction: None,
                    id: 12,
                    kind: "minecraft:marker".into(),
                    position: Vec3::ZERO,
                    yaw: 0.0,
                    pitch: 0.0,
                });
                game.ui.registries.permission = 4;
                let selector = "execute if entity @e[type=minecraft:marker]";
                assert!(game.run_command(lp, selector));
                let entity = game.entity(lp, 12).unwrap();
                assert!(entity.discard(&mut game.at(lp)));
                // No sweep has run, as in the hook that discarded it.
                assert_eq!(lp.lv.others.0.len(), 1);
                assert!(!game.run_command(lp, selector));
                assert!(game.level_entity(lp, 12).is_none());
                game.native_removals_flush(lp);
                assert!(lp.lv.others.0.is_empty());
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn removal_dismounts_and_tells_mods_once_at_the_call() {
        use super::super::{boats_common::Boat, native_entity_refs::tests::with_resident_game};
        use mod_api::{EntityLeaveLevelEvent, EntityRef, Hooks};
        use std::sync::{Arc, Mutex};
        use sunrise_core::geometry::Vec3;
        use sunrise_sim::mobs::Mob;

        #[derive(Clone, Default)]
        struct Observer {
            rider: Arc<Mutex<Option<EntityRef>>>,
            notices: Arc<Mutex<Vec<(u32, bool, bool)>>>,
        }
        #[mod_api::__subscriptions]
        impl Hooks for Observer {
            fn entity_leave_level(
                &self,
                host: mod_api::HostSide<'_>,
                event: &mut EntityLeaveLevelEvent<'_>,
            ) {
                let mod_api::HostSide::Server(host) = host else {
                    return;
                };
                let gone = host.entity(event.entity).is_none();
                let dismounted = self
                    .rider
                    .lock()
                    .unwrap()
                    .is_some_and(|rider| rider.is_passenger(host) == Some(false));
                self.notices
                    .lock()
                    .unwrap()
                    .push((event.entity, gone, dismounted));
            }
        }
        let observer = Observer::default();
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "removal-observer",
            Box::new(observer.clone()),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_resident_game(|game| {
                game.with_turn(|game, lp| {
                    game.native_joins_skip(lp);
                    let boat_id = game.take_entity_id();
                    lp.common.lv.entities.boats.push(Boat::new(
                        boat_id,
                        "oak".into(),
                        Vec3::new(0.0, 64.0, 0.0),
                        0.0,
                    ));
                    let mob_id = game.take_entity_id();
                    let cow = game.res.mob_types().get("minecraft:cow").unwrap().clone();
                    lp.common.lv.entities.mobs.push(Mob::new(
                        mob_id,
                        cow,
                        Vec3::new(0.0, 64.0, 0.0),
                        0.0,
                    ));
                    game.native_joins_flush(lp, false, 0);
                    let boat = game.entity(lp, boat_id).unwrap();
                    let mob = game.entity(lp, mob_id).unwrap();
                    assert!(game.entity_start_riding(lp, mob, boat, true).is_ok());
                    assert_eq!(game.entity_vehicle(lp, mob), Some(boat));

                    *observer.rider.lock().unwrap() = Some(mob);
                    assert!(boat.discard(&mut game.at(lp)));
                    // Told, and off the vehicle, with the boat still in its list.
                    assert!(
                        lp.common
                            .lv
                            .entities
                            .boats
                            .iter()
                            .any(|b| b.core.id == boat_id)
                    );
                    assert_eq!(
                        *observer.notices.lock().unwrap(),
                        vec![(boat_id, true, true)]
                    );
                    assert_eq!(game.entity_vehicle(lp, mob), None);
                    assert!(
                        !lp.common
                            .lv
                            .entities
                            .mobs
                            .iter()
                            .any(|m| m.extra.mount == Some(boat_id))
                    );

                    game.native_leaves_flush(lp);
                    assert!(
                        !lp.common
                            .lv
                            .entities
                            .boats
                            .iter()
                            .any(|b| b.core.id == boat_id)
                    );
                    assert_eq!(
                        *observer.notices.lock().unwrap(),
                        vec![(boat_id, true, true)]
                    );
                })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn discard_other_clears_nbt_and_saved_entity() {
        use super::super::{commands::OtherEntity, native_entity_refs::tests::with_game};
        use std::sync::Arc;
        use sunrise_core::geometry::Vec3;
        use sunrise_core::nbt::{Compound, Tag};
        use sunrise_level::chunk::Chunk;
        use sunrise_sim::save::SaveDir;

        with_game(|game| {
            game.with_turn(|game, lp| {
                let root = std::path::PathBuf::from(format!(
                    "target/discard-save-test-{}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&root);
                let shape = lp.lv.save.0.shape;
                lp.lv.save.0 =
                    Arc::new(SaveDir::new(root.clone(), shape, Some(Default::default())));
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
                lp.lv.others.0.push(OtherEntity {
                    size_answer: None,
                    attachment_lifetime: Default::default(),
                    knot_check: None,
                    eye: None,
                    join: Default::default(),
                    display: None,
                    interaction: None,
                    id: 12,
                    kind: "minecraft:text_display".into(),
                    position: Vec3::new(1.0, 70.0, 1.0),
                    yaw: 0.0,
                    pitch: 0.0,
                });
                let mut tag = Compound::new();
                tag.insert("teleport_duration".into(), Tag::Int(4));
                lp.common.lv.persist.raw.insert(12, Tag::Compound(tag));
                game.save_entities(lp, true).unwrap();
                assert_eq!(
                    SaveDir::new(root.clone(), shape, None)
                        .load_entities(0, 0)
                        .unwrap()
                        .len(),
                    1
                );
                let entity = game.entity(lp, 12).unwrap();
                assert!(entity.discard(&mut game.at(lp)));
                assert!(!entity.discard(&mut game.at(lp)));
                game.native_removals_flush(lp);
                assert!(!lp.common.lv.persist.raw.contains_key(&12));
                game.save_entities(lp, true).unwrap();
                assert!(
                    SaveDir::new(root.clone(), shape, None)
                        .load_entities(0, 0)
                        .unwrap()
                        .is_empty()
                );
                std::fs::remove_dir_all(root).unwrap();
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn discard_mob_and_refuse_players_and_stale_handles() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;
        use sunrise_sim::{mobs::Mob, motion::PlayerMotion};

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game
                    .res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(12, kind, Vec3::ZERO, 0.0));
                let mob = game.entity(lp, 12).unwrap();
                assert!(mob.discard(&mut game.at(lp)));
                assert!(lp.common.lv.entities.mobs[0].removed);
                assert!(!mob.discard(&mut game.at(lp)));
                let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
                game.with_console_body(lp, console_body, |game, lp| {
                    crate::game::native_entity_refs::tests::bind_local_player(game, lp, 20, 123);
                    let player = game.entity(lp, 20).unwrap();
                    assert!(!player.discard(&mut game.at(lp)));
                    assert!(lp.common.pl.player.is_some());
                })
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn spawn_at_location_drops_an_item_above_the_entity() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::mobs::Mob;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game
                    .res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone();
                lp.common.lv.entities.mobs.push(Mob::new(
                    12,
                    kind,
                    Vec3::new(3.5, 70.0, -2.5),
                    0.0,
                ));
                let mob = game.entity(lp, 12).unwrap();
                let item = mob
                    .spawn_at_location(
                        &mut game.at(lp),
                        test_snapshot(&ItemStack::new("minecraft:carrot", 2)),
                        0.5,
                    )
                    .unwrap()
                    .unwrap();
                let dropped = lp
                    .common
                    .lv
                    .entities
                    .dropped
                    .iter()
                    .find(|d| d.core.id == item.id())
                    .unwrap();
                assert_eq!(&*dropped.stack.item, "minecraft:carrot");
                assert_eq!(dropped.stack.count, 2);
                assert_eq!(dropped.core.position, Vec3::new(3.5, 70.5, -2.5));
                assert_eq!(dropped.pickup_delay, 10);
                // Invalid engine values are refused before an API value can exist.
                let before = lp.common.lv.entities.dropped.len();
                assert_eq!(
                    ItemStack::new("minecraft:carrot", 0).try_into_api(),
                    Err(StackReadError::Empty)
                );
                assert_eq!(
                    ItemStack::new("minecraft:no_such_item", 1).try_into_api(),
                    Err(StackReadError::UnknownItem)
                );
                assert!(mob.discard(&mut game.at(lp)));
                assert_eq!(
                    mob.spawn_at_location(
                        &mut game.at(lp),
                        test_snapshot(&ItemStack::new("minecraft:carrot", 1)),
                        0.0
                    ),
                    Ok(None)
                );
                assert_eq!(lp.common.lv.entities.dropped.len(), before);
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn spawn_at_location_offsets_hanging_entities_out_from_the_wall() {
        use super::super::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::entities::{ItemFrame, Painting};

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                for (id, glow, facing) in [(12, false, 5), (13, true, 4)] {
                    lp.common.lv.entities.item_frames.push(ItemFrame {
                        attachment_lifetime: Default::default(),
                        join: Default::default(),
                        id,
                        pos: [0, 64, 0],
                        facing,
                        glow,
                        item: None,
                        rotation: 0,
                        drop_chance: 1.0,
                        fixed: false,
                        invisible: false,
                        check_interval: 0,
                        ticks: 0,
                        custom_name: None,
                        random: sunrise_core::random::LegacyRandom::new(0),
                    });
                }
                lp.common.lv.entities.paintings.push(Painting {
                    attachment_lifetime: Default::default(),
                    join: Default::default(),
                    id: 14,
                    pos: [0, 64, 0],
                    facing: 2,
                    variant: Some("minecraft:kebab".into()),
                    asset: None,
                    width: 1,
                    height: 1,
                    check_interval: 0,
                    ticks: 0,
                });
                let offset = f64::from(0.15_f32);
                for (id, expected) in [
                    (12, Vec3::new(0.03125 + offset, 65.0, 0.5)),
                    (13, Vec3::new(0.96875 - offset, 65.0, 0.5)),
                    (14, Vec3::new(0.5, 65.0, 0.96875 - offset)),
                ] {
                    let entity = game.entity(lp, id).unwrap();
                    let item = entity
                        .spawn_at_location(
                            &mut game.at(lp),
                            test_snapshot(&ItemStack::new("minecraft:carrot", 2)),
                            0.5,
                        )
                        .unwrap()
                        .unwrap();
                    let dropped = lp
                        .common
                        .lv
                        .entities
                        .dropped
                        .iter()
                        .find(|d| d.core.id == item.id())
                        .unwrap();
                    assert_eq!(dropped.core.position, expected);
                    assert_eq!(dropped.stack.count, 2);
                    assert_eq!(dropped.pickup_delay, 10);
                }
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn kill_command_forgets_other_entity_data() {
        use super::super::{commands::OtherEntity, native_entity_refs::tests::with_game};
        use sunrise_core::geometry::Vec3;
        use sunrise_core::nbt::{Compound, Tag};

        with_game(|game| {
            game.with_turn(|game, lp| {
                lp.lv.others.0.push(OtherEntity {
                    size_answer: None,
                    attachment_lifetime: Default::default(),
                    knot_check: None,
                    eye: None,
                    join: Default::default(),
                    display: None,
                    interaction: None,
                    id: 12,
                    kind: "minecraft:marker".into(),
                    position: Vec3::ZERO,
                    yaw: 0.0,
                    pitch: 0.0,
                });
                lp.common
                    .lv
                    .persist
                    .raw
                    .insert(12, Tag::Compound(Compound::new()));
                game.ui.registries.permission = 4;
                assert!(game.run_command(lp, "kill @e[type=minecraft:marker]"));
                assert!(lp.lv.others.0.is_empty());
                assert!(!lp.common.lv.persist.raw.contains_key(&12));
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn entity_kill_kills_mobs_non_mobs_parked_entities_and_refuses_stale() {
        use super::super::native_entity_refs::tests::{fixture_resident_column, with_game};
        use super::*;
        use sunrise_sim::{entities::ExperienceOrb, mobs::Mob};

        with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                // Killing a living mob in the current level kills it; a second kill
                // while already dead returns Ok(false).
                let zombie_kind = game
                    .res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone();
                let zombie_id = game.take_entity_id();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(zombie_id, zombie_kind, Vec3::ZERO, 0.0));
                let zombie = game.entity(lp, zombie_id).unwrap();
                assert_eq!(zombie.kill(&mut game.at(lp)), Ok(true));
                assert!(
                    !lp.common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .find(|m| m.core.id == zombie_id)
                        .unwrap()
                        .alive()
                );
                assert_eq!(zombie.kill(&mut game.at(lp)), Ok(false));

                // Killing a non-mob entity (experience orb) removes it and makes
                // the handle stale afterwards.
                let orb_id = game.take_entity_id();
                lp.common.lv.entities.orbs.push(ExperienceOrb::new(
                    orb_id,
                    Vec3::new(1.0, 70.0, 1.0),
                    Vec3::ZERO,
                    5,
                ));
                let orb = game.entity(lp, orb_id).unwrap();
                assert_eq!(orb.kill(&mut game.at(lp)), Ok(true));
                assert!(
                    lp.common
                        .lv
                        .entities
                        .orbs
                        .iter()
                        .all(|o| o.core.id != orb_id)
                );
                assert_eq!(orb.kill(&mut game.at(lp)), Err(LevelWriteError::Stale));

                // Stale handle from another epoch is refused with Stale.
                let stale_epoch = mod_api::WorldEpoch::new(
                    game.native_lifecycle.epoch().unwrap().get().wrapping_add(1),
                );
                let stale = EntityRef::new(stale_epoch, zombie_id);
                assert_eq!(stale.kill(&mut game.at(lp)), Err(LevelWriteError::Stale));

                // Parked-level kills route there and journal under that level inside a transaction.
                let cow_kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
                let cow_id = game.take_entity_id();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(cow_id, cow_kind, Vec3::ZERO, 0.0));
                let cow = game.entity(lp, cow_id).unwrap();
                let nether = super::super::Dim::Nether;
                (lp.common.lv.dim() != nether && !game.common.options.execution_role.is_client())
                    .then_some(lp.common.lv.dim())
                    .filter(|_| game.set_root_dim(lp, nether).is_ok())
                    .expect("entered nether");

                game.storage_scope(lp, |game, lp, _| {
                    assert_eq!(cow.kill(&mut game.at(lp)), Ok(true));
                    ((), false)
                });

                assert_eq!(cow.kill(&mut game.at(lp)), Ok(true));
                assert_eq!(lp.common.lv.dim(), nether);
                assert!(
                    !game
                        .server
                        .levels
                        .0
                        .home(super::super::Dim::Overworld)
                        .map(|l| &*l.common.entities.mobs)
                        .unwrap()
                        .iter()
                        .find(|m| m.core.id == cow_id)
                        .unwrap()
                        .alive()
                );
                assert_eq!(cow.kill(&mut game.at(lp)), Ok(false));

                // Client side is refused with Unavailable.
                let role = game.options.execution_role;
                game.options.execution_role =
                    sunrise_gameplay_common::game::execution_role::ExecutionRole::Client;
                assert_eq!(
                    cow.kill(&mut game.at(lp)),
                    Err(LevelWriteError::Unavailable)
                );
                game.options.execution_role = role;
            })
        });
    }
}

#[cfg(test)]
mod departure_order_tests {
    use super::*;
    use crate::game::native_entity_refs::tests::with_resident_game;
    use mod_api::{EntityLeaveLevelEvent, Hooks};
    use std::sync::{Arc, Mutex};
    use sunrise_gameplay_common::game::boats_common::Boat;
    use sunrise_sim::{
        join_seq::residency::{Change, Journal},
        projectiles::{Projectile, ProjectileKind},
    };

    #[derive(Default)]
    struct Observations {
        setup: Option<(u32, u32, Journal)>,
        at_first_leave: Option<(Vec<u32>, bool)>,
    }

    struct Observer(Arc<Mutex<Observations>>);

    #[mod_api::__subscriptions]
    impl Hooks for Observer {
        fn entity_leave_level(
            &self,
            host: mod_api::HostSide<'_>,
            event: &mut EntityLeaveLevelEvent<'_>,
        ) {
            let mod_api::HostSide::Server(host) = host else {
                return;
            };
            let mut observations = self.0.lock().unwrap();
            let Some((first, second, journal)) = &observations.setup else {
                return;
            };
            if event.entity != *first {
                return;
            }
            let mut events = Vec::new();
            journal.drain_into(&mut events);
            let removed = events
                .into_iter()
                .filter_map(|event| match event.change {
                    Change::Remove(identity) => Some(identity.id.get()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            observations.at_first_leave = Some((removed, host.entity(*second).is_none()));
        }
    }

    #[test]
    #[ignore = "daily"]
    fn pending_sweep_retracts_projectiles_before_earlier_queued_non_projectiles() {
        let observations = Arc::new(Mutex::new(Observations::default()));
        mod_platform::testing::with_mods(
            vec![mod_api::ModEntry::new(
                "departure-order",
                Box::new(Observer(observations.clone())),
            )]
            .into(),
            || {
                with_resident_game(|game| {
                    game.with_turn(|game, lp| {
                        let first = game.take_entity_id();
                        let second = game.take_entity_id();
                        let projectile = game.take_entity_id();
                        let at = Vec3::new(0.5, 64.0, 0.5);
                        for id in [first, second] {
                            lp.common
                                .lv
                                .entities
                                .boats
                                .push(Boat::new(id, "oak".into(), at, 0.0));
                        }
                        let mut shot = Projectile::new(ProjectileKind::Snowball, at, None);
                        shot.core.id = projectile;
                        lp.common.lv.entities.projectiles.push(shot);
                        game.native_joins_flush(lp, false, 0);
                        assert!(game.entity(lp, second).is_some());
                        let journal = game
                            .common
                            .resident_entities
                            .table
                            .borrow()
                            .producer()
                            .observe_structural_events();
                        observations.lock().unwrap().setup = Some((first, second, journal));
                        lp.common.lv.persist.removals.extend([
                            Target::Boat(first),
                            Target::Projectile(projectile),
                            Target::Boat(second),
                        ]);

                        game.native_removals_flush(lp);

                        assert_eq!(
                            observations.lock().unwrap().at_first_leave,
                            Some((vec![projectile, first], true))
                        );
                        assert!(lp.common.lv.entities.boats.is_empty());
                    })
                })
            },
        );
    }
}
