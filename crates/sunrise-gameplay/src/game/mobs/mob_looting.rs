//! `Mob.aiStep`'s looting loop: a mob with `canPickUpLoot` takes what lies
//! within its box grown by `getPickupReach` (1, 0, 1) and wears or holds it
//! when it beats what it has (`equipItemIfPossible`), dropping the replaced
//! stack by its drop chance. The species whose `pickUpItem` does something
//! else keep their own loops (`pandas.rs`, `piglins.rs`, `villagers.rs`,
//! `allays.rs`, `sulfur_cubes.rs`).

use sunrise_gameplay::mob_looting::LootingLevel;
use sunrise_gameplay_common::game::equip_answers::EquipAnswersGameExt1;
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    entities::ItemEntity,
    mobs::{
        Mob,
        equip::{self, Facts, Slot},
    },
};

impl LootingLevel for crate::game::server_side::ServerAt<'_, '_> {
    fn grief_hooked(&self) -> bool {
        crate::game::ServerGame::grief_hooked(self.g)
    }
    fn equippable_in_slot(&self, stack: &ItemStack, slot: &str, kind: &str) -> bool {
        equip::equippable_in_slot(self.g.items(), stack, slot, kind)
    }
    fn can_equip(
        &self,
        stack: &ItemStack,
        slot: &str,
        entity: u32,
        kind: &str,
        data: bool,
    ) -> bool {
        let prepared = sunrise_gameplay_common::game::CommonGame::equip_stack(self.g, stack);
        EquipAnswersGameExt1::can_equip(self.g, &*self.lp, &prepared, slot, entity, kind, data)
    }
    fn mob_equip_event(&mut self, id: u32, at: [f64; 3], equip: bool) {
        crate::game::ServerGame::mob_equip_event(self.g, &mut *self.lp, id, at, equip);
    }
    fn stack_facts(&self, index: usize, stack: &ItemStack, slot: Slot) -> Facts {
        crate::game::ServerGame::stack_facts(
            self.g,
            &self.lp.common.lv.entities.mobs[index],
            stack,
            slot,
        )
    }
}

impl crate::game::ServerGame<'_> {
    /// `Mob.aiStep`'s looting block, once per mob per tick.
    pub(in crate::game) fn tick_mob_looting(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let mut near = std::mem::take(&mut self.server.item_areas);
        let mut scan_buf = std::mem::take(&mut self.server.item_scan_buf);
        sunrise_gameplay::mob_looting::tick_mob_looting(
            &mut crate::game::server_side::ServerAt {
                g: &mut *self,
                lp: &mut *lp,
            },
            &mut near,
            &mut scan_buf,
        );
        self.server.item_areas = near;
        self.server.item_scan_buf = scan_buf;
    }

    /// `Mob.equipItemIfPossible`, as the tests ask it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn equip_item_if_possible(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        stack: &ItemStack,
    ) -> Option<u32> {
        sunrise_gameplay::mob_looting::equip_item_if_possible(
            &mut crate::game::server_side::ServerAt { g: self, lp },
            index,
            stack,
        )
    }

    /// The numbers `Mob.compareArmor` and `compareWeapons` read off `stack`
    /// in `slot` for the mob `m`.
    pub(in crate::game::server_side) fn stack_facts(
        &self,
        m: &Mob,
        stack: &ItemStack,
        slot: Slot,
    ) -> Facts {
        let (armor, toughness, attack) = self.attributes(m, stack, slot);
        Facts {
            armor,
            armor_toughness: toughness,
            attack_damage: attack,
            enchantments: stack.enchantments().len(),
            damage: stack.damage as i32,
            custom_name: stack.custom_name().is_some(),
            prevents_armor_change: world_stations!(self)
                .enchantments
                .prevents_armor_change(stack),
        }
    }

    /// `Mob.getApproximateAttributeWith` for `stack` in `slot`: each
    /// attribute starts from the mob's own value. (armour, toughness, damage)
    fn attributes(&self, m: &Mob, stack: &ItemStack, slot: Slot) -> (f64, f64, f64) {
        let modifiers = sunrise_sim::item_attributes::attribute_modifiers(stack, self.items());
        let modifiers = &*modifiers;
        (
            equip::attribute_with(modifiers, "minecraft:armor", f64::from(m.kind.armor), slot),
            equip::attribute_with(
                modifiers,
                "minecraft:armor_toughness",
                f64::from(m.kind.armor_toughness),
                slot,
            ),
            equip::attribute_with(
                modifiers,
                "minecraft:attack_damage",
                f64::from(m.attrs.attack_damage),
                slot,
            ),
        )
    }

    /// `LivingEntity.onItemPickup`: the advancement of whoever threw the item,
    /// whichever mob took it.
    pub(in crate::game::server_side) fn mob_item_pickup_trigger(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        e: &ItemEntity,
    ) {
        let Some(owner) = e.thrower else {
            return;
        };
        let stack = e.stack.clone();
        let target = self.mob_entity(lp, &lp.common.lv.entities.mobs[index]);
        self.for_each_player(lp, |g, lp| {
            if g.acting_uuid(lp) == owner {
                g.trigger_item_entity(
                    lp,
                    "minecraft:thrown_item_picked_up_by_entity",
                    &stack,
                    &target,
                );
            }
        });
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    };
    use sunrise_core::geometry::Vec3;
    use sunrise_items::items::ItemStack;
    use sunrise_sim::mobs::{Mob, equip::Slot, finalize};

    struct MoveDropOnEquip {
        drop_id: Arc<AtomicU32>,
        moved: Arc<AtomicBool>,
        target_pos: [f64; 3],
    }

    #[mod_api::__subscriptions]
    impl mod_api::Hooks for MoveDropOnEquip {
        fn vanilla_game_event(
            &self,
            host: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::VanillaGameEventEvent<'_>,
        ) -> mod_api::Flow {
            if event.event == "minecraft:equip" && !self.moved.swap(true, Ordering::SeqCst) {
                let id = self.drop_id.load(Ordering::SeqCst);
                let entity = host
                    .entity(id)
                    .expect("later unindexed drop should resolve during equip hook");
                entity
                    .set_pos(host, self.target_pos)
                    .expect("equip hook should move later drop into reach");
            }
            mod_api::Flow::Continue
        }
    }

    #[test]
    #[ignore = "daily"]
    fn equip_hook_moving_unindexed_drop_into_reach_is_picked_in_same_pass() {
        let near_pos = [4.0, 66.0, 4.0];
        let far_pos = [12.0, 66.0, 4.0];
        let drop_id = Arc::new(AtomicU32::new(0));
        let moved = Arc::new(AtomicBool::new(false));
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "move-drop-on-equip",
            Box::new(MoveDropOnEquip {
                drop_id: Arc::clone(&drop_id),
                moved: Arc::clone(&moved),
                target_pos: near_pos,
            }),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::native_entity_refs::tests::with_resident_game(|game| {
                game.with_turn(|game, lp| {
                    game.server.next_entity = game.server.next_entity.max(10);
                    let zombie_id = {
                        game.server.next_entity += 1;
                        game.server.next_entity
                    };
                    let kind = game
                        .res
                        .mob_types()
                        .get("minecraft:zombie")
                        .unwrap()
                        .clone();
                    let mut zombie = Mob::new(
                        zombie_id,
                        kind,
                        Vec3::new(near_pos[0], near_pos[1], near_pos[2]),
                        0.0,
                    );
                    zombie.extra.pick_up_loot = true;
                    lp.common.lv.entities.mobs.push(zombie);
                    game.common.creatures.ticked.insert(zombie_id);
                    game.spawn_item_own(
                        lp,
                        ItemStack::new("minecraft:iron_helmet", 1),
                        near_pos,
                        0,
                    );
                    game.spawn_item_own(
                        lp,
                        ItemStack::new("minecraft:iron_chestplate", 1),
                        far_pos,
                        0,
                    );
                    assert_eq!(lp.common.lv.entities.dropped.len(), 2);
                    drop_id.store(lp.common.lv.entities.dropped[1].core.id, Ordering::SeqCst);
                    game.reset_entity_residency(lp);

                    // Verify the initial scan takes the indexed path and skips row 1.
                    let reach = lp.common.lv.entities.mobs[0]
                        .bounds()
                        .inflate(Vec3::new(1.0, 0.0, 1.0));
                    let mut probe = sunrise_gameplay_common::item_areas::ItemAreas::default();
                    let len = lp.common.lv.entities.dropped.len();
                    let stamp = lp.common.lv.entities.dropped.stamp();
                    let mut initial_scan =
                        probe.scan_with(&lp.common.lv.entities.dropped, reach, Vec::new());
                    assert_eq!(initial_scan.next_from(0, len, stamp), 0);
                    assert_eq!(initial_scan.next_from(1, len, stamp), len);
                    assert_eq!(initial_scan.into_buf(), vec![0]);

                    game.tick_mob_looting(lp);

                    assert!(moved.load(Ordering::SeqCst), "equip hook must have fired");
                    assert_eq!(
                        finalize::item(&lp.common.lv.entities.mobs[0], Slot::Head.index())
                            .as_deref(),
                        Some("minecraft:iron_helmet")
                    );
                    assert_eq!(
                        finalize::item(&lp.common.lv.entities.mobs[0], Slot::Chest.index())
                            .as_deref(),
                        Some("minecraft:iron_chestplate")
                    );
                    assert!(
                        lp.common.lv.entities.dropped.is_empty(),
                        "both drops must be consumed in the same looting pass"
                    );
                });
            });
        });
    }
}
