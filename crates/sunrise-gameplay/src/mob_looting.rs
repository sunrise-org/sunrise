//! `Mob.aiStep`'s looting block: what a mob that can pick up loot takes and wears, on `MobLevel`.
use crate::mob_level::MobLevel;
use sunrise_core::{geometry::Vec3, random::RandomSource};
use sunrise_gameplay_common::item_areas::ItemAreas;
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    entities::ItemEntity,
    join_seq::{JoinList, JoinSeq},
    mobs::{
        Species,
        equip::{self, Facts, ItemTags, Slot},
        finalize::{self, set_drop_chance, set_item_stack, stored_drop_chance},
    },
};

/// Record the live-list join identities before and after slot `idx`.
pub(crate) fn record_surrounding_joins(
    dropped: &JoinList<ItemEntity>,
    idx: usize,
    prefix: &mut Vec<JoinSeq>,
    suffix: &mut Vec<JoinSeq>,
) {
    prefix.clear();
    prefix.extend(dropped[..idx].iter().map(|e| e.core.join));
    suffix.clear();
    suffix.extend(dropped[idx + 1..].iter().map(|e| e.core.join));
}

/// Next scan index in live list order when the selected row is no longer present.
pub(crate) fn next_after_missing(
    dropped: &JoinList<ItemEntity>,
    prefix: &[JoinSeq],
    suffix: &[JoinSeq],
) -> usize {
    for &join in suffix {
        if let Some(pos) = dropped.locate(join) {
            return pos;
        }
    }
    if let Some(max_pos) = prefix.iter().filter_map(|&join| dropped.locate(join)).max() {
        return max_pos + 1;
    }
    0
}

/// What looting asks of the level beyond `MobLevel`: the mod hooks and the tables only the game holds.
pub trait LootingLevel: MobLevel {
    /// `EntityMobGriefingEvent` has listeners: `Game::grief_hooked`, `fn(&self) -> bool`.
    fn grief_hooked(&self) -> bool;
    /// `Mob.isEquippableInSlot`'s own answer: `Game::stations().enchantments.entity_tags` with `equip::equippable_in_slot`.
    fn equippable_in_slot(&self, stack: &ItemStack, slot: &str, kind: &str) -> bool;
    /// `IItemExtension.canEquip`: `Game::can_equip(&self, &EquipStack, &str, u32, &str, bool) -> bool`.
    fn can_equip(&self, stack: &ItemStack, slot: &str, entity: u32, kind: &str, data: bool)
    -> bool;
    /// `Level.gameEvent(EQUIP)` of a mob: `Game::mob_equip_event(&mut self, u32, [f64; 3], bool)`.
    fn mob_equip_event(&mut self, id: u32, at: [f64; 3], equip: bool);
    /// The numbers `Mob.compareArmor` and `compareWeapons` read for mob `index`: `Game::stack_facts(&self, &Mob, &ItemStack, Slot) -> Facts`.
    fn stack_facts(&self, index: usize, stack: &ItemStack, slot: Slot) -> Facts;
}

/// `Mob.aiStep`'s looting block, once per mob per tick.
pub fn tick_mob_looting(
    level: &mut impl LootingLevel,
    near: &mut ItemAreas,
    scan_buf: &mut Vec<usize>,
) {
    let griefing = level.mob_griefing();
    if level.parts().dropped.is_empty() || (!griefing && !level.grief_hooked()) {
        return;
    }
    let mut prefix_joins = Vec::new();
    let mut suffix_joins = Vec::new();
    for i in 0..level.parts().mobs.len() {
        let (id, reach, species, baby, passenger) = {
            let p = level.parts();
            let m = &p.mobs[i];
            if !m.can_pick_up_loot() || !m.alive() || m.removed || !p.ticked.contains(&m.core.id) {
                continue;
            }
            // `Mob.ITEM_PICKUP_REACH`.
            (
                m.core.id,
                m.bounds().inflate(Vec3::new(1.0, 0.0, 1.0)),
                m.species(),
                m.is_baby(),
                m.extra.passenger,
            )
        };
        if !level.entity_grief(id, griefing) {
            continue;
        }
        let mut scan = {
            let p = level.parts();
            near.scan_with(p.dropped, reach, std::mem::take(scan_buf))
        };
        if scan.is_empty() {
            *scan_buf = scan.into_buf();
            continue;
        }
        let mut j = 0;
        loop {
            let (stack, tags, row_join) = {
                let p = level.parts();
                j = scan.next_from(j, p.dropped.len(), p.dropped.stamp());
                let Some(e) = p.dropped.get(j) else {
                    break;
                };
                if e.pickup_delay > 0 || !reach.intersects(e.bounds()) {
                    j += 1;
                    continue;
                }
                let stack = e.stack.clone();
                let item = &stack.item;
                let tags = ItemTags {
                    spear: p.items.item_in_tag("minecraft:spears", item),
                    egg: p.items.item_in_tag("minecraft:eggs", item),
                    disliked_weapon: p
                        .items
                        .item_in_tag("minecraft:wither_skeleton_disliked_weapons", item),
                };
                (stack, tags, e.core.join)
            };
            if !equip::wants_to_pick_up(species, baby, passenger, &stack.item, tags) {
                j += 1;
                continue;
            }
            // `Mob.pickUpItem`: nothing leaves the ground what it cannot use.
            let Some((slot, taken)) = equip_decision(level, i, &stack) else {
                j += 1;
                continue;
            };
            record_surrounding_joins(
                level.parts().dropped,
                j,
                &mut prefix_joins,
                &mut suffix_joins,
            );
            apply_equip(level, i, &stack, slot, taken);
            // Any pickup or callback interval degrades the remainder to a live suffix walk.
            scan.degrade_to_live_walk();
            let Some(cur) = level.parts().dropped.locate(row_join) else {
                j = next_after_missing(level.parts().dropped, &prefix_joins, &suffix_joins);
                continue;
            };
            let (before, id) = {
                let p = level.parts();
                record_surrounding_joins(p.dropped, cur, &mut prefix_joins, &mut suffix_joins);
                (p.dropped[cur].clone(), p.mobs[i].core.id)
            };
            level.take(id, before.clone());
            level.on_item_pickup(i, &before);
            let Some(cur) = level.parts().dropped.locate(row_join) else {
                j = next_after_missing(level.parts().dropped, &prefix_joins, &suffix_joins);
                continue;
            };
            let empty = {
                let p = level.parts();
                let e = &mut p.dropped[cur];
                e.stack.count = e.stack.count.saturating_sub(taken);
                let empty = e.stack.count == 0;
                if empty {
                    record_surrounding_joins(p.dropped, cur, &mut prefix_joins, &mut suffix_joins);
                }
                empty
            };
            if empty {
                level.discard_item(cur);
                j = next_after_missing(level.parts().dropped, &prefix_joins, &suffix_joins);
            } else {
                j = cur + 1;
            }
        }
        *scan_buf = scan.into_buf();
    }
}

fn equip_decision(
    level: &mut impl LootingLevel,
    index: usize,
    stack: &ItemStack,
) -> Option<(Slot, u32)> {
    let worn = equip::equippable(level.parts().items, stack).map(|e| e.slot);
    let mut slot = equip::slot_for(worn)?;
    let (id, kind) = {
        let m = &level.parts().mobs[index];
        (m.core.id, m.kind.clone())
    };
    let data = level.equippable_in_slot(stack, slot.name(), &kind.id);
    if !level.can_equip(stack, slot.name(), id, &kind.id, data) {
        return None;
    }
    let mut replace = can_replace(level, index, stack, slot);
    // An armour piece that beats nothing worn falls back to an empty main hand.
    if slot.is_armor() && !replace {
        slot = Slot::MainHand;
        replace = level.parts().mobs[index].extra.main_hand_id().is_none();
    }
    if !replace {
        return None;
    }
    // `EquipmentSlot.limit`: an armour slot takes one item, a hand takes the whole stack.
    let taken = if slot.is_armor() {
        1
    } else {
        stack.count.max(1)
    };
    Some((slot, taken))
}

fn apply_equip(
    level: &mut impl LootingLevel,
    index: usize,
    stack: &ItemStack,
    slot: Slot,
    taken: u32,
) {
    let m = &mut level.parts().mobs[index];
    let old = finalize::item_stack(m, slot.index());
    let chance = stored_drop_chance(m, slot.index());
    // `DropChances.byEquipment` against the roll the equip makes.
    let drop_old = old.is_some() && (m.random.next_float() - 0.1).max(0.0) < chance;
    let mut equipped = stack.clone();
    equipped.count = taken;
    set_item_stack(m, slot.index(), equipped);
    // `setItemSlotAndDropWhenKilled`, then `persistenceRequired`.
    set_drop_chance(m, slot.index(), 2.0);
    m.persistent = true;
    let at = [m.core.position.x, m.core.position.y, m.core.position.z];
    let id = m.core.id;
    if drop_old && let Some(old) = old {
        level.spawn_item_own(old, at, 10);
    }
    level.mob_equip_event(id, at, true);
}

/// `Mob.equipItemIfPossible`: what `slot` would take of `stack`, and how
/// many items that takes. `None` when the mob has no use for it.
pub fn equip_item_if_possible(
    level: &mut impl LootingLevel,
    index: usize,
    stack: &ItemStack,
) -> Option<u32> {
    let (slot, taken) = equip_decision(level, index, stack)?;
    apply_equip(level, index, stack, slot, taken);
    Some(taken)
}

/// `Mob.canReplaceCurrentItem` for what mob `index` wears or holds in `slot`.
fn can_replace(level: &mut impl LootingLevel, index: usize, stack: &ItemStack, slot: Slot) -> bool {
    let (worn_stack, species) = {
        let m = &level.parts().mobs[index];
        let Some(worn_stack) = finalize::item_stack(m, slot.index()) else {
            return true;
        };
        (worn_stack, m.species())
    };
    let current = worn_stack.item.clone();
    // `Drowned.canReplaceCurrentItem` never parts with a nautilus shell.
    if species == Species::Drowned && &*current == "minecraft:nautilus_shell" {
        return false;
    }
    let new = level.stack_facts(index, stack, slot);
    let worn = level.stack_facts(index, &worn_stack, slot);
    let items = level.parts().items;
    let preferred = equip::preferred_weapon_tag(species).map(|tag| {
        (
            items.item_in_tag(tag, &stack.item),
            items.item_in_tag(tag, &current),
        )
    });
    equip::can_replace_current_item(&new, Some(&worn), slot, preferred)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mob_level::MobParts;
    use std::sync::Arc;
    use sunrise_core::nbt::Tag;
    use sunrise_items::{
        blocks::BlockFacts,
        items::{ItemStack, Items},
    };
    use sunrise_level::{fast_hash::FxHashSet, world::World};
    use sunrise_sim::{
        entities::ItemEntity,
        join_seq::JoinList,
        mobs::{Anim, Brain, Mob, MobType},
    };
    use sunrise_world::registry::BlockStateId;

    fn zombie_kind() -> Arc<MobType> {
        Arc::new(MobType {
            type_key: mod_api::__private::entity_types::ZOMBIE,
            id: "minecraft:zombie".into(),
            species: Species::Zombie,
            width: 0.6,
            height: 1.95,
            eye_height: 1.74,
            category: "monster".into(),
            max_health: 20.0,
            speed: 0.23,
            flying_speed: 0.02,
            attack_damage: 3.0,
            attack_knockback: 0.0,
            follow_range: 35.0,
            step_height: 0.6,
            armor: 2.0,
            armor_toughness: 0.0,
            knockback_resistance: 0.0,
            jump_strength: 0.42,
            attributes: Default::default(),
            item_stack_limits: Default::default(),
            attribute_bounds: Default::default(),
            gravity: 0.08,
            safe_fall_distance: 3.0,
            fall_damage_multiplier: 1.0,
            water_efficiency: 0.0,
            water_slowdown: 0.8,
            air_speed: 0.02,
            baby_scale: 0.5,
            head_rot_speed: 10.0,
            max_head_x_rot: 40.0,
            max_head_y_rot: 75.0,
            ambient_interval: 80,
            flags: Default::default(),
            brain: Brain::Passive,
            anim: Anim::Humanoid { zombie_arms: false },
            sounds: [""; 3],
            sound_overrides: Default::default(),
            food: Arc::default(),
            tempt: Arc::default(),
            passenger_attachments: Vec::new(),
        })
    }

    fn dropped_item(id: u32, stack: ItemStack, at: Vec3) -> ItemEntity {
        ItemEntity {
            size_answer: None,
            random: sunrise_core::random::LegacyRandom::new(0),
            attachment_lifetime: Default::default(),
            fall_distance: 0.0,
            rotation: [0.0, 0.0],
            core: sunrise_sim::entity_core::EntityCore::new(
                mod_api::__private::entity_types::ITEM,
                id,
                at,
                Vec3::ZERO,
            ),
            no_gravity: false,
            thrower: None,
            target: None,
            stack,
            health: 5,
            fire_ticks: 0,
            previous: at,
            ground: sunrise_world::ground_support::GroundState {
                on_ground: true,
                ..Default::default()
            },
            vertical_collision: false,
            age: 0,
            pickup_delay: 0,
            synced_fire: false,
            stack_revision: 0,
            lifespan: ItemEntity::LIFETIME,
            bob_offset: 0.0,
            ticks: 0,
            needs_sync: false,
            stuck: Vec3::ZERO,
            was_touching_water: false,
        }
    }

    fn helmet_stack() -> ItemStack {
        let mut stack = ItemStack::new("minecraft:iron_helmet", 1);
        stack.data_mut().set_other(
            "minecraft:equippable",
            Some(Tag::compound(vec![("slot", Tag::String("head".into()))])),
        );
        stack
    }

    fn chestplate_stack() -> ItemStack {
        let mut stack = ItemStack::new("minecraft:iron_chestplate", 1);
        stack.data_mut().set_other(
            "minecraft:equippable",
            Some(Tag::compound(vec![("slot", Tag::String("chest".into()))])),
        );
        stack
    }

    fn reorder_two_one_three(dropped: &mut JoinList<ItemEntity>) {
        let middle = dropped[1].core.join;
        let row = dropped.extract(middle).unwrap();
        dropped.put_back(0, row);
        assert!(dropped[0].core.join > dropped[1].core.join);
        assert!(dropped[1].core.join < dropped[2].core.join);
    }

    struct HookLevel {
        mobs: JoinList<Mob>,
        dropped: JoinList<ItemEntity>,
        ticked: FxHashSet<u32>,
        items: Items,
        facts: BlockFacts,
        world: World,
        move_id_on_equip: Option<(u32, Vec3)>,
        remove_id_on_equip: Option<u32>,
        remove_ids_on_discard: Vec<u32>,
        equip_fired: usize,
    }

    impl MobLevel for HookLevel {
        fn parts(&mut self) -> MobParts<'_> {
            MobParts {
                mobs: &mut self.mobs,
                dropped: &mut self.dropped,
                next_entity: 100,
                ticked: &self.ticked,
                items: &self.items,
                facts: &self.facts,
                world: &mut self.world,
                game_time: 0,
            }
        }
        fn mob_griefing(&self) -> bool {
            true
        }
        fn entity_grief(&self, _entity: u32, rule: bool) -> bool {
            rule
        }
        fn spawn_item_own(&mut self, _stack: ItemStack, _at: [f64; 3], _delay: i32) -> [f64; 3] {
            [0.0; 3]
        }
        fn just_spawned_item(&mut self) -> Option<&mut ItemEntity> {
            None
        }
        fn mob_uuid(&mut self, id: u32) -> [i32; 4] {
            [id as i32, 0, 0, 0]
        }
        fn play_sound(&mut self, _event: &str, _at: [f64; 3], _volume: f32, _pitch: f32) {}
        fn on_item_pickup(&mut self, _mob_index: usize, _item: &ItemEntity) {}
        fn take(&mut self, _collector: u32, _item: ItemEntity) {}
        fn discard_item(&mut self, index: usize) -> ItemEntity {
            let removed = self.dropped.remove(index);
            for rem_id in std::mem::take(&mut self.remove_ids_on_discard) {
                if let Some(pos) = self.dropped.iter().position(|e| e.core.id == rem_id) {
                    self.dropped.remove(pos);
                }
            }
            removed
        }
    }

    impl LootingLevel for HookLevel {
        fn grief_hooked(&self) -> bool {
            false
        }
        fn equippable_in_slot(&self, stack: &ItemStack, slot: &str, kind: &str) -> bool {
            equip::equippable_in_slot(&self.items, stack, slot, kind)
        }
        fn can_equip(
            &self,
            _stack: &ItemStack,
            _slot: &str,
            _entity: u32,
            _kind: &str,
            data: bool,
        ) -> bool {
            data
        }
        fn mob_equip_event(&mut self, _id: u32, _at: [f64; 3], equip: bool) {
            if !equip {
                return;
            }
            self.equip_fired += 1;
            if let Some(rem_id) = self.remove_id_on_equip.take()
                && let Some(pos) = self.dropped.iter().position(|e| e.core.id == rem_id)
            {
                self.dropped.remove(pos);
            }
            if let Some((move_id, to)) = self.move_id_on_equip.take()
                && let Some(pos) = self.dropped.iter().position(|e| e.core.id == move_id)
            {
                self.dropped[pos].core.position = to;
            }
        }
        fn stack_facts(&self, _index: usize, _stack: &ItemStack, _slot: Slot) -> Facts {
            Facts {
                armor: 0.0,
                armor_toughness: 0.0,
                attack_damage: 0.0,
                enchantments: 0,
                damage: 0,
                custom_name: false,
                prevents_armor_change: false,
            }
        }
    }

    fn make_level(
        dropped: Vec<ItemEntity>,
        move_id_on_equip: Option<(u32, Vec3)>,
        remove_id_on_equip: Option<u32>,
    ) -> HookLevel {
        let mut zombie = Mob::new(1, zombie_kind(), Vec3::new(4.0, 66.0, 4.0), 0.0);
        zombie.extra.pick_up_loot = true;
        let mut ticked = FxHashSet::default();
        ticked.insert(1);
        HookLevel {
            mobs: [zombie].into_iter().collect(),
            dropped: dropped.into_iter().collect(),
            ticked,
            items: Items::empty(),
            facts: BlockFacts {
                states: vec![],
                air: BlockStateId(0),
                woods: Default::default(),
                sign_texts: Default::default(),
            },
            world: World::new(BlockStateId(0), 0),
            move_id_on_equip,
            remove_id_on_equip,
            remove_ids_on_discard: Vec::new(),
            equip_fired: 0,
        }
    }

    #[test]
    fn equip_hook_moving_later_unindexed_drop_is_picked_in_same_pass() {
        let near_pos = Vec3::new(4.0, 66.0, 4.0);
        let far_pos = Vec3::new(80.5, 64.0, 80.5);
        let mut level = make_level(
            vec![
                dropped_item(10, helmet_stack(), near_pos),
                dropped_item(11, ItemStack::new("minecraft:stone", 1), far_pos),
                dropped_item(12, ItemStack::new("minecraft:iron_sword", 1), far_pos),
            ],
            Some((12, near_pos)),
            None,
        );
        let mut areas = ItemAreas::default();
        let mut scan_buf = Vec::new();
        tick_mob_looting(&mut level, &mut areas, &mut scan_buf);
        assert_eq!(level.equip_fired, 2);
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Head.index()).as_deref(),
            Some("minecraft:iron_helmet")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::MainHand.index()).as_deref(),
            Some("minecraft:iron_sword")
        );
        assert_eq!(level.dropped.len(), 1);
        assert_eq!(level.dropped[0].core.id, 11);
        assert!(scan_buf.capacity() > 0);
    }

    #[test]
    fn equip_hook_removing_earlier_row_revalidates_current_row_by_join_identity() {
        let near_pos = Vec3::new(4.0, 66.0, 4.0);
        let far_pos = Vec3::new(80.5, 64.0, 80.5);
        let mut level = make_level(
            vec![
                dropped_item(9, ItemStack::new("minecraft:dirt", 1), far_pos),
                dropped_item(10, helmet_stack(), near_pos),
                dropped_item(12, ItemStack::new("minecraft:iron_sword", 1), far_pos),
            ],
            Some((12, near_pos)),
            Some(9),
        );
        let mut areas = ItemAreas::default();
        let mut scan_buf = Vec::new();
        tick_mob_looting(&mut level, &mut areas, &mut scan_buf);
        assert_eq!(level.equip_fired, 2);
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Head.index()).as_deref(),
            Some("minecraft:iron_helmet")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::MainHand.index()).as_deref(),
            Some("minecraft:iron_sword")
        );
        assert!(level.dropped.is_empty());
    }

    #[test]
    fn reordered_join_list_discard_visits_and_picks_subsequent_rows() {
        let near_pos = Vec3::new(4.0, 66.0, 4.0);
        let mut level = make_level(
            vec![
                dropped_item(10, chestplate_stack(), near_pos),
                dropped_item(11, helmet_stack(), near_pos),
                dropped_item(12, ItemStack::new("minecraft:iron_sword", 1), near_pos),
            ],
            None,
            None,
        );
        reorder_two_one_three(&mut level.dropped);
        let mut areas = ItemAreas::default();
        let mut scan_buf = Vec::new();
        tick_mob_looting(&mut level, &mut areas, &mut scan_buf);
        assert_eq!(level.equip_fired, 3);
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Head.index()).as_deref(),
            Some("minecraft:iron_helmet")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Chest.index()).as_deref(),
            Some("minecraft:iron_chestplate")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::MainHand.index()).as_deref(),
            Some("minecraft:iron_sword")
        );
        assert!(level.dropped.is_empty());
    }

    #[test]
    fn reordered_join_list_callback_removed_row_still_visits_following_row() {
        let near_pos = Vec3::new(4.0, 66.0, 4.0);
        let mut level = make_level(
            vec![
                dropped_item(10, chestplate_stack(), near_pos),
                dropped_item(11, helmet_stack(), near_pos),
                dropped_item(12, ItemStack::new("minecraft:iron_sword", 1), near_pos),
            ],
            None,
            Some(11),
        );
        reorder_two_one_three(&mut level.dropped);
        let mut areas = ItemAreas::default();
        let mut scan_buf = Vec::new();
        tick_mob_looting(&mut level, &mut areas, &mut scan_buf);
        assert_eq!(level.equip_fired, 3);
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Head.index()).as_deref(),
            Some("minecraft:iron_helmet")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Chest.index()).as_deref(),
            Some("minecraft:iron_chestplate")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::MainHand.index()).as_deref(),
            Some("minecraft:iron_sword")
        );
        assert!(level.dropped.is_empty());

        let mut list: JoinList<ItemEntity> = [
            dropped_item(20, chestplate_stack(), near_pos),
            dropped_item(21, helmet_stack(), near_pos),
            dropped_item(22, ItemStack::new("minecraft:iron_sword", 1), near_pos),
        ]
        .into_iter()
        .collect();
        reorder_two_one_three(&mut list);
        let mut prefix = Vec::new();
        let mut suffix = Vec::new();
        record_surrounding_joins(&list, 1, &mut prefix, &mut suffix);
        list.remove(2);
        list.remove(1);
        assert_eq!(next_after_missing(&list, &prefix, &suffix), 1);
        list.push(dropped_item(
            23,
            ItemStack::new("minecraft:stick", 1),
            near_pos,
        ));
        assert_eq!(next_after_missing(&list, &prefix, &suffix), 1);
        list.remove(0);
        assert_eq!(next_after_missing(&list, &prefix, &suffix), 0);
    }

    #[test]
    fn reordered_join_list_discard_removing_both_neighbors_still_picks_fourth_row() {
        let near_pos = Vec3::new(4.0, 66.0, 4.0);
        let mut skipped = dropped_item(11, ItemStack::new("minecraft:dirt", 1), near_pos);
        skipped.pickup_delay = 10;
        let mut level = make_level(
            vec![
                dropped_item(10, helmet_stack(), near_pos),
                skipped,
                dropped_item(12, chestplate_stack(), near_pos),
                dropped_item(13, ItemStack::new("minecraft:iron_sword", 1), near_pos),
            ],
            None,
            None,
        );
        reorder_two_one_three(&mut level.dropped);
        assert!(level.dropped[2].core.join < level.dropped[3].core.join);
        assert_eq!(
            level.dropped.iter().map(|e| e.core.id).collect::<Vec<_>>(),
            vec![11, 10, 12, 13]
        );
        // Selecting join 1 (id 10) at slot 1 discards 10 while removing both neighbors 11 and 12.
        level.remove_ids_on_discard = vec![11, 12];
        let mut areas = ItemAreas::default();
        let mut scan_buf = Vec::new();
        tick_mob_looting(&mut level, &mut areas, &mut scan_buf);
        assert_eq!(level.equip_fired, 2);
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::Head.index()).as_deref(),
            Some("minecraft:iron_helmet")
        );
        assert_eq!(
            finalize::item(&level.mobs[0], Slot::MainHand.index()).as_deref(),
            Some("minecraft:iron_sword")
        );
        assert!(level.dropped.is_empty());
    }
}
