//! What villagers do with each other and with the player: gossip and
//! reputation, sharing food and wares, picking up dropped items, making
//! babies, calling iron golems and the prices they ask.
use crate::game::ServerGame;
use crate::game::server_side::lan_entities::candidate_entity_id;
use sunrise_core::{geometry::Vec3, position::BlockPos};
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    gossip::{self, GossipType},
    merchant::TradeFeedback,
    mobs::{Mob, Species, entity_sounds::full_id, spawning, villager, villager_brain},
};

/// Callbacks for finishing one villager pickup row and advancing the live scan cursor.
trait VillagerPickupStep {
    fn dropped(&self) -> &sunrise_sim::join_seq::JoinList<sunrise_sim::entities::ItemEntity>;
    fn dropped_mut(
        &mut self,
    ) -> &mut sunrise_sim::join_seq::JoinList<sunrise_sim::entities::ItemEntity>;
    fn announce_take(&mut self);
    fn remove_dropped_row(&mut self, index: usize);
}

struct LiveVillagerPickup<'a, 'b, 'c, 'd> {
    game: &'a mut ServerGame<'b>,
    lp: &'c mut crate::game::server_side::ServerTurn,
    before: &'d sunrise_sim::entities::ItemEntity,
    mob_id: u32,
    announce: bool,
}

impl VillagerPickupStep for LiveVillagerPickup<'_, '_, '_, '_> {
    fn dropped(&self) -> &sunrise_sim::join_seq::JoinList<sunrise_sim::entities::ItemEntity> {
        &self.lp.common.lv.entities.dropped
    }
    fn dropped_mut(
        &mut self,
    ) -> &mut sunrise_sim::join_seq::JoinList<sunrise_sim::entities::ItemEntity> {
        &mut self.lp.common.lv.entities.dropped
    }
    fn announce_take(&mut self) {
        if self.announce {
            self.game
                .server_mob_take_item(self.lp, self.before, self.mob_id);
        }
    }
    fn remove_dropped_row(&mut self, index: usize) {
        self.game.remove_dropped(self.lp, index);
    }
}

/// Complete one villager pickup row across take/removal callbacks and return the next live index.
fn finish_villager_pickup_row(
    step: &mut impl VillagerPickupStep,
    scan: &mut sunrise_gameplay_common::item_areas::ItemScan,
    j: usize,
    rest_count: Option<u32>,
    prefix_joins: &mut Vec<sunrise_sim::join_seq::JoinSeq>,
    suffix_joins: &mut Vec<sunrise_sim::join_seq::JoinSeq>,
) -> usize {
    let (before_stamp, row_join) = {
        let list = step.dropped();
        crate::mob_looting::record_surrounding_joins(list, j, prefix_joins, suffix_joins);
        (list.stamp(), list[j].core.join)
    };
    // Degrade to a live suffix walk across pickup/removal callbacks.
    scan.degrade_to_live_walk();
    step.announce_take();
    match rest_count {
        None => {
            let cur = {
                let list = step.dropped();
                list.locate(row_join).inspect(|&cur| {
                    crate::mob_looting::record_surrounding_joins(
                        list,
                        cur,
                        prefix_joins,
                        suffix_joins,
                    );
                })
            };
            if let Some(cur) = cur {
                step.remove_dropped_row(cur);
            }
            crate::mob_looting::next_after_missing(step.dropped(), prefix_joins, suffix_joins)
        }
        Some(rest_count) => {
            if step.dropped().stamp() == before_stamp {
                step.dropped_mut()[j].stack.count = rest_count;
                j + 1
            } else if let Some(cur) = step.dropped().locate(row_join) {
                step.dropped_mut()[cur].stack.count = rest_count;
                cur + 1
            } else {
                crate::mob_looting::next_after_missing(step.dropped(), prefix_joins, suffix_joins)
            }
        }
    }
}

pub(in crate::game::server_side) fn block_of(p: Vec3) -> [i32; 3] {
    [p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32]
}
impl villager_brain::TradingPlayers for crate::game::server_side::ServerAtRef<'_, '_> {
    fn trading_player(&self, villager: u32) -> Option<villager_brain::TradingPlayer> {
        if let Some(station) = &self.lp.common.pl.station
            && station
                .merchant
                .as_ref()
                .is_some_and(|merchant| merchant.mob == Some(villager))
        {
            return Some(villager_brain::TradingPlayer {
                uuid: self.g.common.level.player_uuid,
                hero: self.g.hero_amplifier(self.lp),
                paying: station.inputs.iter().any(Option::is_some),
            });
        }
        let host = self.g.server.lan.as_ref()?;
        let (conn, screen) = self.g.lan_trade_screen(self.lp, villager)?;
        let guest = host.hub.guest(conn)?;
        let read = self.g.command_guest_read(self.lp, conn)?;
        Some(villager_brain::TradingPlayer {
            uuid: Some(sunrise_sim::lan::playerdata::uuid_ints(guest.uuid)),
            hero: read.progress.effects.amplifier("hero_of_the_village"),
            paying: screen.slots[..2].iter().any(Option::is_some),
        })
    }
}

impl ServerGame<'_> {
    pub(in crate::game::server_side) fn villager_index(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<usize> {
        lp.common
            .lv
            .entities
            .mobs
            .iter()
            .position(|m| m.core.id == id && m.species() == Species::Villager)
    }
    pub(in crate::game::server_side) fn item_max_stack(&self, item: &str) -> u32 {
        self.items().get(item).map_or(64, |i| i.max_stack)
    }
    /// `UseBonemeal.tick`'s `BoneMealItem.growCrop`: villager `id`'s first
    /// bone meal on `pos`, with level event 1505 and the next crop to work
    /// on when it grew.
    pub(in crate::game::server_side) fn villager_bonemeal(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        pos: BlockPos,
    ) {
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        let inventory = &villager::ext_mut(&mut lp.common.lv.entities.mobs[i]).inventory;
        let Some(slot) = inventory
            .iter()
            .position(|s| s.count > 0 && &*s.item == "minecraft:bone_meal")
        else {
            return;
        };
        let mut stack = inventory[slot].clone();
        let ask = self.bonemeal(lp, pos, false, &mut stack);
        let grown = ask.crop.unwrap_or_else(|| {
            self.with_level(lp, |b, level, ticks| {
                b.grow_crop(level, ticks, pos, ask.check)
            })
        });
        // A canceled `BonemealEvent` that succeeded uses none of the meal.
        if grown && ask.crop != Some(true) {
            stack.count = stack.count.saturating_sub(1);
        }
        // The event's host may have moved the villager in `mobs`.
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        let m = &mut lp.common.lv.entities.mobs[i];
        let inventory = &mut villager::ext_mut(m).inventory;
        if slot < inventory.len() {
            if stack.count == 0 {
                inventory.remove(slot);
            } else {
                inventory[slot] = stack;
            }
        }
        if grown {
            villager_brain::bonemeal_grown(m, self.level_data.game_time);
            lp.common
                .lv
                .level_events
                .push(sunrise_world::level::LevelEvent::LevelEvent {
                    id: 1505,
                    pos,
                    data: 15,
                    source: None,
                });
            let _ = self.server_process_level_events(lp);
        }
    }
    /// `WorkAtComposter.useWorkstation`: at a composter the farmer makes
    /// bread, then composts seeds.
    pub(in crate::game::server_side) fn villager_work_at_composter(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        pos: [i32; 3],
    ) {
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        if self.composter_level(lp, pos).is_none() {
            return;
        }
        self.villager_make_bread(lp, i);
        self.villager_compost_items(lp, i, pos);
    }
    /// `WorkAtComposter.makeBread`: up to three loaves from nine wheat while
    /// the villager holds at most 36 bread; what does not fit drops.
    pub(in crate::game::server_side) fn villager_make_bread(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) {
        let max_stack = self.item_max_stack("minecraft:bread");
        let e = villager::ext_mut(&mut lp.common.lv.entities.mobs[i]);
        if e.count_item("minecraft:bread") > 36 {
            return;
        }
        let loaves = (e.count_item("minecraft:wheat") / 3).min(3);
        if loaves == 0 {
            return;
        }
        e.remove_item("minecraft:wheat", loaves * 3);
        let left = e.add_item(ItemStack::new("minecraft:bread", loaves), max_stack);
        if let Some(rest) = left {
            // spawnAtLocation(level, stack, 0.5F)
            let p = lp.common.lv.entities.mobs[i].core.position;
            self.spawn_item(lp, rest, [p.x, p.y + 0.5, p.z], [0.0, 0.2, 0.0], 10);
        }
    }
    /// `BehaviorUtils.throwItem`: toss a stack from a villager's hand toward
    /// a point.
    pub(in crate::game::server_side) fn villager_throw(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        from: Vec3,
        eye: f64,
        to: Vec3,
        stack: ItemStack,
    ) {
        // The hand drop and the velocity are the float 0.3F, widened.
        let k = f64::from(0.3_f32);
        let at = [from.x, eye - k, from.z];
        let d = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z).normalize();
        self.spawn_item(lp, stack, at, [d.x * k, d.y * k, d.z * k], 10);
    }

    /// `TradeWithVillager.tick` for one pair: gossip (at most once in 1200
    /// ticks for both), then surplus food and wanted wares tossed over.
    pub(in crate::game::server_side) fn villager_meet(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        a: u32,
        b: u32,
    ) {
        let (Some(ia), Some(ib)) = (self.villager_index(lp, a), self.villager_index(lp, b)) else {
            return;
        };
        let now = self.level_data.game_time;
        let items = server_world_items!(self);
        let professions = self.stations().professions.clone();
        let meeting = villager::meet(
            &mut lp.common.lv.entities.mobs,
            ia,
            ib,
            now,
            items,
            &professions,
        );
        for stack in meeting.thrown {
            self.villager_throw(lp, meeting.from, meeting.eye, meeting.to, stack);
        }
        if meeting.gossiped {
            self.villager_golem_check(lp, a, 5);
        }
    }

    /// `Villager.spawnGolemIfNeeded`: when enough villagers nearby that
    /// slept recently and saw no golem agree, an iron golem appears.
    pub(in crate::game::server_side) fn villager_golem_check(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        needed: usize,
    ) {
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        let now = self.level_data.game_time;
        let Some(near) = villager::golem_summoners(&lp.common.lv.entities.mobs, i, now, needed)
        else {
            return;
        };
        if self.try_spawn_iron_golem(lp, block_of(lp.common.lv.entities.mobs[i].core.position)) {
            for j in near {
                villager_brain::golem_detected(&mut lp.common.lv.entities.mobs[j], now);
            }
        }
    }
    /// `SpawnUtil.trySpawnMob(IRON_GOLEM, ...)`: a golem near `start`, with
    /// the ambient sound `trySpawnMob` plays.
    pub(in crate::game::server_side) fn try_spawn_iron_golem(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        start: [i32; 3],
    ) -> bool {
        let Some(kind) = self
            .common
            .res
            .mob_types()
            .get("minecraft:iron_golem")
            .cloned()
        else {
            return false;
        };
        let id = candidate_entity_id(self.server.next_entity);
        let mut random = lp.common.lv.world.random.clone();
        let golem = villager::summon_golem(
            &crate::game::server_side::ServerAtRef {
                g: &*self,
                lp: &*lp,
            }
            .mob_world_base(&[]),
            start,
            &mut random,
            |random, at, yaw| {
                let mut m = Mob::new(id, kind.clone(), at, yaw);
                villager::finalize_summoned_golem(&mut m, random);
                m
            },
        );
        lp.common.lv.world.random = random;
        let Some(golem) = golem else {
            return false;
        };
        self.server.next_entity = id;
        let sound = golem.kind.sounds[0];
        if !sound.is_empty() {
            let at = golem.center();
            self.server_play_sound(&format!("minecraft:{sound}"), at, 1.0, 1.0);
        }
        lp.common.lv.entities.mobs.push(golem);
        self.admit_new_mobs(lp, lp.common.lv.entities.mobs.len() - 1);
        true
    }

    /// `VillagerMakeLove.tryToGiveBirth`: both eat, a free bed within 48
    /// blocks is taken for the child, who is a baby villager of one of
    /// three villager types.
    pub(in crate::game::server_side) fn villager_birth(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        parent: u32,
        partner: u32,
        child: Option<([i32; 3], Option<u8>)>,
    ) {
        let (Some(ia), Some(ib)) = (
            self.villager_index(lp, parent),
            self.villager_index(lp, partner),
        ) else {
            return;
        };
        villager::ext_mut(&mut lp.common.lv.entities.mobs[ib])
            .eat_and_digest(server_world_items!(self));
        let from = lp.common.lv.entities.mobs[ia].core.position;
        let Some((bed, variant)) = child else {
            // VillagerMakeLove: entity event 13 for the partner, then the parent.
            for i in [ib, ia] {
                let id = lp.common.lv.entities.mobs[i].core.id;
                self.mob_event_particles(lp, id, 13);
            }
            return;
        };
        let variant = variant.unwrap_or_else(|| {
            let facts = self.common.biome_facts(
                &lp.common,
                from.x.floor() as i32,
                from.y.floor() as i32,
                from.z.floor() as i32,
            );
            spawning::villager_type(&facts)
        });
        lp.common.lv.entities.mobs[ib].extra.age = 6000;
        let Some(id) = self.spawn_mob_raw(lp, "minecraft:villager", [from.x, from.y, from.z], true)
        else {
            // `VillagerMakeLove.tryToGiveBirth` releases the child's bed when
            // `breed` fails. Here POI tickets derive from resident villagers'
            // beds: selection has not claimed one, and a rejected join leaves
            // no child to own it. Keep both parents' already-set breeding ages.
            return;
        };
        if let Some(child) = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|m| m.core.id == id)
        {
            child.extra.variant = variant;
            child.extra.profession = Default::default();
            child.extra.age = -24000;
            child.extra.bed = Some(bed);
        }
        // VillagerMakeLove.giveBirth: entity event 12 for the child.
        self.mob_event_particles(lp, id, 12);
    }
    /// `Level.broadcastEntityEvent` of an event whose `handleEntityEvent`
    /// draws particles about the mob (villager 12, 13 and 14, taming 6 and 7,
    /// love 18): the guests get the byte, and this game draws it as its own
    /// client would.
    pub(in crate::game) fn mob_event_particles(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        event: i8,
    ) {
        let Some(m) = lp.common.lv.entities.mobs.iter().find(|m| m.core.id == id) else {
            return;
        };
        let at = [m.core.position.x, m.core.position.y, m.core.position.z];
        self.lan_entity_event(lp, id as i32, event, at);
    }

    /// `NearestItemSensor.doTick` for the villagers whose sensor is due: the
    /// nearest dropped item within 32 blocks that `Villager.wantsToPickUp`
    /// accepts and the villager sees, or none.
    pub(in crate::game::server_side) fn villager_item_sense(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if lp.common.lv.entities.dropped.is_empty() {
            for m in &mut lp.common.lv.entities.mobs {
                if m.species() == Species::Villager
                    && self.common.creatures.ticked.contains(&m.core.id)
                    && villager_brain::take_item_scan(m)
                {
                    villager_brain::set_wanted_item(m, None);
                }
            }
            return;
        }
        let picks_up = self
            .common
            .res
            .items()
            .item_tags
            .get("minecraft:villager_picks_up")
            .cloned();
        let mut due = Vec::new();
        for (i, m) in lp.common.lv.entities.mobs.iter_mut().enumerate() {
            if m.species() == Species::Villager
                && self.common.creatures.ticked.contains(&m.core.id)
                && villager_brain::take_item_scan(m)
            {
                due.push(i);
            }
        }
        if due.is_empty() {
            return;
        }
        let mut near = std::mem::take(&mut self.server.item_areas);
        let mut scan_buf = std::mem::take(&mut self.server.item_scan_buf);
        let use_index = near.is_valid_for(lp.common.lv.entities.dropped.stamp())
            || super::item_areas::ItemAreas::worthwhile(&lp.common.lv.entities.dropped, due.len());
        let mob_at = crate::game::server_side::ServerAtRef {
            g: &*self,
            lp: &*lp,
        };
        let w = mob_at.mob_world_base(&[]);
        let mut found = Vec::new();
        for i in due {
            let m = &lp.common.lv.entities.mobs[i];
            let area = m.bounds().inflate(Vec3::new(32.0, 16.0, 32.0));
            let professions = self.stations().professions.clone();
            let requested = villager::requested_items(m, &professions);
            let eye = Vec3::new(m.core.position.x, m.eye_y(), m.core.position.z);
            let mut best: Option<(f64, Vec3)> = None;
            let mut scan = use_index.then(|| {
                near.scan_with(
                    &lp.common.lv.entities.dropped,
                    area,
                    std::mem::take(&mut scan_buf),
                )
            });
            let mut j = 0;
            loop {
                if let Some(indexed) = &mut scan {
                    j = indexed.next_from(
                        j,
                        lp.common.lv.entities.dropped.len(),
                        lp.common.lv.entities.dropped.stamp(),
                    );
                }
                let Some(e) = lp.common.lv.entities.dropped.get(j) else {
                    break;
                };
                j += 1;
                let d = e.core.position.distance_squared(m.core.position);
                if best.is_some_and(|(b, _)| d >= b)
                    || !e.bounds().intersects(area)
                    || d >= 32.0 * 32.0
                {
                    continue;
                }
                let item = &e.stack.item;
                let wants = e
                    .stack
                    .villager_food(world_items!(self).get(item))
                    .is_some()
                    || picks_up.as_ref().is_some_and(|t| t.contains(&**item))
                    || requested.iter().any(|key| key == &**item);
                let fits =
                    villager::ext(m).is_none_or(|x| x.can_add(&e.stack, self.item_max_stack(item)));
                // ItemEntity's eye height is 0.2125.
                let at = Vec3::new(
                    e.core.position.x,
                    e.core.position.y + 0.2125,
                    e.core.position.z,
                );
                if wants && fits && w.line_of_sight(eye, at) {
                    best = Some((d, e.core.position));
                }
            }
            if let Some(indexed) = scan {
                scan_buf = indexed.into_buf();
            }
            found.push((i, best.map(|(_, p)| [p.x, p.y, p.z])));
        }
        drop(w);
        self.server.item_areas = near;
        self.server.item_scan_buf = scan_buf;
        for (i, at) in found {
            villager_brain::set_wanted_item(&mut lp.common.lv.entities.mobs[i], at);
        }
    }
    /// `Mob.aiStep` item pickup for villagers (`InventoryCarrier`): food,
    /// seeds and what their profession wants, from within a block.
    pub(in crate::game::server_side) fn villager_pickups(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let griefing = self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::MOB_GRIEFING);
        if lp.common.lv.entities.dropped.is_empty() || (!griefing && !self.grief_hooked()) {
            return;
        }
        let picks_up = self
            .common
            .res
            .items()
            .item_tags
            .get("minecraft:villager_picks_up")
            .cloned();
        let mut near_items = std::mem::take(&mut self.server.item_areas);
        let mut scan_buf = std::mem::take(&mut self.server.item_scan_buf);
        let mut prefix_joins = Vec::new();
        let mut suffix_joins = Vec::new();
        for i in 0..lp.common.lv.entities.mobs.len() {
            let m = &lp.common.lv.entities.mobs[i];
            if m.species() != Species::Villager
                || !m.alive()
                || !self.common.creatures.ticked.contains(&m.core.id)
                || !self.entity_grief(lp, m.core.id, griefing)
            {
                continue;
            }
            let (pos, half) = (m.core.position, f64::from(m.width()) / 2.0 + 1.0);
            let top = f64::from(m.height());
            let reach = sunrise_core::geometry::Aabb::new(
                Vec3::new(pos.x - half, pos.y - 0.25, pos.z - half),
                Vec3::new(pos.x + half, pos.y + top, pos.z + half),
            );
            let mut scan = near_items.scan_with(
                &lp.common.lv.entities.dropped,
                reach,
                std::mem::take(&mut scan_buf),
            );
            if scan.is_empty() {
                scan_buf = scan.into_buf();
                continue;
            }
            let professions = self.stations().professions.clone();
            let requested = villager::requested_items(m, &professions);
            let mut j = 0;
            loop {
                j = scan.next_from(
                    j,
                    lp.common.lv.entities.dropped.len(),
                    lp.common.lv.entities.dropped.stamp(),
                );
                let Some(e) = lp.common.lv.entities.dropped.get(j) else {
                    break;
                };
                let near = (e.core.position.x - pos.x).abs() <= half
                    && (e.core.position.z - pos.z).abs() <= half
                    && e.core.position.y >= pos.y - 0.25
                    && e.core.position.y <= pos.y + top;
                if !near || e.pickup_delay > 0 {
                    j += 1;
                    continue;
                }
                let item = e.stack.item.clone();
                let wants = e
                    .stack
                    .villager_food(world_items!(self).get(&item))
                    .is_some()
                    || picks_up.as_ref().is_some_and(|t| t.contains(&*item))
                    || requested.iter().any(|key| key == &*item);
                if !wants {
                    j += 1;
                    continue;
                }
                let max = self.item_max_stack(&item);
                let stack = lp.common.lv.entities.dropped[j].stack.clone();
                if !villager::ext_mut(&mut lp.common.lv.entities.mobs[i]).can_add(&stack, max) {
                    j += 1;
                    continue;
                }
                let before = lp.common.lv.entities.dropped[j].clone();
                let rest =
                    villager::ext_mut(&mut lp.common.lv.entities.mobs[i]).add_item(stack, max);
                let announce = rest.as_ref().is_none_or(|r| r.count < before.stack.count);
                let mob_id = lp.common.lv.entities.mobs[i].core.id;
                let rest_count = rest.map(|r| r.count);
                let mut step = LiveVillagerPickup {
                    game: self,
                    lp,
                    before: &before,
                    mob_id,
                    announce,
                };
                j = finish_villager_pickup_row(
                    &mut step,
                    &mut scan,
                    j,
                    rest_count,
                    &mut prefix_joins,
                    &mut suffix_joins,
                );
            }
            scan_buf = scan.into_buf();
        }
        self.server.item_areas = near_items;
        self.server.item_scan_buf = scan_buf;
    }

    /// The UUID of a player by connection (None for the host).
    pub fn player_uuid_of(
        &self,
        _lp: &crate::game::server_side::ServerTurn,
        who: Option<u32>,
    ) -> Option<[i32; 4]> {
        let uuid = match who {
            None => return self.common.level.player_uuid,
            // While that guest acts, its UUID is the actor's.
            Some(conn) if self.server.players.actor_conn() == Some(conn) => {
                self.server.players.actor_uuid()?
            }
            Some(conn) => self.server.lan.as_ref()?.hub.guest(conn)?.uuid,
        };
        Some(sunrise_sim::lan::playerdata::uuid_ints(uuid))
    }
    /// Complete this hit before another hit can publish its effects. In
    /// `LivingEntity.hurtServer`, reputation and anger precede the damage
    /// broadcast, then `playHurtSound` and `playSecondaryHurtSound`.
    pub(in crate::game::server_side) fn settle_villager_hurt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) {
        let Some(mob) = lp.common.lv.entities.mobs.get_mut(index) else {
            return;
        };
        let Some(ext) = mob.extra.villager.as_mut() else {
            return;
        };
        let (player, damage) = (
            ext.pending_hurt_player.take(),
            ext.pending_hurt_damage.take(),
        );
        let sounds = std::mem::take(&mut ext.pending_hurt_sounds);
        let (id, at) = (mob.core.id, mob.core.position.components());
        if let Some(player) = player {
            self.villager_prices_changed(
                lp,
                id,
                Some(player.uuid),
                TradeFeedback::AtHurt(player.trade_pitch),
            );
            if player.angry
                && let Some(host) = &self.server.lan
            {
                host.hub.entity_event(lp.lv.hub_level(), id as i32, 13);
            }
        }
        if let Some((source, cause)) = damage
            && let Some(host) = &self.server.lan
        {
            let direct = cause.filter(|_| super::combat::melee(source.kind));
            let kind = sunrise_gameplay_common::game::creatures::source_damage_type(source);
            let players = crate::game::server_side::players::ServerPlayersRef::new(
                &self.server.players,
                &lp.common.pl,
                &lp.pl,
            );
            host.hub.damage_event(
                lp.lv.hub_level(),
                id as i32,
                kind,
                cause,
                direct,
                at,
                &players,
            );
        }
        for villager::HurtSound(name, at, volume, pitch) in sounds.into_iter().flatten() {
            let name = full_id(name);
            self.play_immediate_level_sound(
                lp,
                super::level_sounds_common::LevelSound::new(&name, at, volume, pitch),
            );
        }
    }
    /// `Villager.tellWitnessesThatIWasMurdered`: the villagers that saw a
    /// player kill one remember it as a major wrong.
    /// `killer` is the guest connection that last hurt it (None: the host).
    pub fn villager_murdered(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        victim: &Mob,
        by_player: bool,
        killer: Option<u32>,
    ) {
        if victim.species() != Species::Villager || !by_player {
            return;
        }
        let Some(uuid) = self.player_uuid_of(lp, killer) else {
            return;
        };
        let snapshot: Vec<_> = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .map(|m| m.seen(None, self.items()))
            .collect();
        let witnesses = villager_brain::murder_witnesses(
            &mut victim.clone(),
            &crate::game::server_side::ServerAtRef {
                g: &*self,
                lp: &*lp,
            }
            .mob_world_base(&snapshot),
        );
        for id in witnesses {
            let Some(m) = lp
                .common
                .lv
                .entities
                .mobs
                .iter_mut()
                .find(|m| m.core.id == id)
            else {
                continue;
            };
            villager::ext_mut(m).gossips.add(
                uuid,
                GossipType::MajorNegative,
                gossip::REPUTATION_CHANGE_PER_EVENT,
            );
        }
    }
    /// Retain the accepted trade's actual player until the eligible mob AI
    /// phase, including across menu close. XP and rewards stay in the session.
    pub(in crate::game::server_side) fn villager_trade_pending(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        let Some(player) = self.player_uuid_of(lp, self.server.players.actor_conn()) else {
            return;
        };
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        villager::ext_mut(&mut lp.common.lv.entities.mobs[i]).last_traded_player = Some(player);
    }
    /// The TRADE reputation event from the player `uuid` (a guest's too).
    pub(in crate::game::server_side) fn villager_traded_by(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: [i32; 4],
    ) {
        let Some(i) = self.villager_index(lp, id) else {
            return;
        };
        villager::ext_mut(&mut lp.common.lv.entities.mobs[i])
            .gossips
            .add(
                uuid,
                GossipType::Trading,
                gossip::REPUTATION_CHANGE_PER_TRADE,
            );
        // Villager.customServerAiStep after a trade: entity event 14.
        self.mob_event_particles(lp, id, 14);
        // onReputationEventFrom refreshes the current trading player's prices.
        self.villager_prices_changed(lp, id, Some(uuid), TradeFeedback::Current);
    }
    /// `Villager.updateSpecialPrices` for the players trading with villager `id`
    /// (only the player `only`, when given).
    pub(in crate::game::server_side) fn villager_prices_changed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        only: Option<[i32; 4]>,
        feedback: TradeFeedback,
    ) {
        self.lan_merchant_reputation(lp, id, only, feedback);
    }
    /// `Villager.restock` / `shouldRestock` with a trading player, at the
    /// brain's work step: the live offers on the screen take the step, priced
    /// for the player as the work step saw them; `updateSellItem` then picks
    /// the result and the yes/no voice. Later edits are the last write.
    pub(in crate::game::server_side) fn villager_offers_open(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        restock: villager_brain::RestockNotice,
    ) {
        let villager_brain::RestockNotice {
            mob: id,
            step,
            reputation,
            hero,
            pitch,
        } = restock;
        let refresh = |menu: &mut sunrise_sim::menu::Menu, env: &sunrise_sim::menu::Env| {
            if let Some(session) = menu.merchant.as_mut() {
                step.apply(&mut session.offers);
                session.reputation = reputation;
                session.hero = hero;
                session.update_special_prices();
            }
            menu.merchant_update_with_feedback(env.items, TradeFeedback::AtWork(pitch));
        };
        if let Some(conn) = self.lan_trade_conn(lp, id) {
            self.lan_merchant_op(lp, conn, None, true, refresh);
        }
    }
    /// `Villager.getPlayerReputation` of the local player.
    pub(in crate::game::server_side) fn villager_reputation(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> i32 {
        let Some(uuid) = self.common.level.player_uuid else {
            return 0;
        };
        self.villager_reputation_of(lp, id, uuid)
    }
    /// `Villager.getPlayerReputation` of the player `uuid`.
    pub fn villager_reputation_of(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
        uuid: [i32; 4],
    ) -> i32 {
        self.villager_index(lp, id)
            .and_then(|i| villager::ext(&lp.common.lv.entities.mobs[i]))
            .map_or(0, |e| e.gossips.reputation(uuid))
    }
    /// The Hero of the Village amplifier of the player, if any.
    pub(in crate::game) fn hero_amplifier(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<i32> {
        lp.common.pl.potion_effects.amplifier("hero_of_the_village")
    }
    /// `AbstractBedBlock.kickVillagerOutOfBed`: the first sleeping villager
    /// whose box touches the bed's head block wakes up
    /// (`Villager.stopSleeping`). Whether one did.
    pub(in crate::game::server_side) fn kick_villager_out_of_bed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        head: [i32; 3],
    ) -> bool {
        let min = Vec3::new(f64::from(head[0]), f64::from(head[1]), f64::from(head[2]));
        let max = Vec3::new(min.x + 1.0, min.y + 1.0, min.z + 1.0);
        let Some(i) = lp.common.lv.entities.mobs.iter().position(|m| {
            m.species() == Species::Villager
                && villager::sleeping(m)
                && m.bounds().intersects_corners(min, max)
        }) else {
            return false;
        };
        let id = lp.common.lv.entities.mobs[i].core.id;
        self.wake_villager(lp, id);
        true
    }
    /// Ask after this mob's tick Pre; its living tick applies the answer.
    pub(in crate::game::server_side) fn sync_sleeping_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) {
        debug_assert!(self.is_logical_server(), "sync_sleeping_mob is server-only");
        if !self.common.is_logical_server()
            || !mod_api::__private::listened(mod_api::HookId::CanContinueSleeping)
        {
            return;
        }
        let m = &lp.common.lv.entities.mobs[index];
        if !m.alive() || m.removed {
            return;
        }
        let Some(pos) = villager::ext(m).and_then(|e| e.sleeping_pos) else {
            return;
        };
        let (id, kind) = (m.core.id, m.kind.id.clone());
        let uuid = sunrise_sim::lan::playerdata::ints_uuid(self.uuid_for(lp, id));
        let bed = lp.common.lv.world.block(pos[0], pos[1], pos[2]);
        let bed_exists = self.common.res.facts().get(bed).name.ends_with("_bed");
        let problem = self.sleep_problem(lp, bed_exists, false);
        let mut may_continue = None;
        self.native_can_continue_sleeping(lp, uuid, "", &kind, pos, problem, &mut may_continue);
        villager::ext_mut(&mut lp.common.lv.entities.mobs[index]).may_continue_sleeping =
            Some(may_continue.unwrap_or(problem.is_none()));
    }
    /// `LivingEntity.stopSleeping` for the villager `id`, outside its own
    /// tick: it stands up and its bed is no longer occupied.
    pub(in crate::game::server_side) fn wake_villager(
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
        let join = lp.common.lv.entities.mobs[i].core.join;
        if let Some(bed) = villager::sleeping_pos(&lp.common.lv.entities.mobs[i]) {
            self.set_bed_occupied(lp, bed, false);
        }
        let Some(i) = self
            .common
            .mob_index
            .find(&lp.common.lv.entities.mobs, id)
            .filter(|&i| {
                lp.common.lv.entities.mobs[i].core.join == join
                    && !lp.common.lv.entities.mobs[i].removed
            })
        else {
            return;
        };
        let old = lp.common.lv.entities.mobs[i].core.position;
        let level = sunrise_sim::stand_up::StandUpLevel {
            world: &lp.common.lv.world,
            registry: self.common.pack.assets.registry,
            facts: self.common.res.facts(),
            collision: self.common.collision,
            block_tags: &server_world_items!(self).block_tags,
            border: Some(lp.common.lv.border.geometry()),
        };
        let woke = villager::wake(
            &mut lp.common.lv.entities.mobs[i],
            self.level_data.game_time,
            Some(&level),
            None,
        );
        if woke.is_some() {
            let new = lp.common.lv.entities.mobs[i].core.position;
            self.entity_section_moved(lp, id, Some([old.x, old.y, old.z]), [new.x, new.y, new.z]);
        }
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;
use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

#[cfg(test)]
pub(in crate::game) mod entity_event_particle_tests {
    /// The raid sweat (42) and the dolphin's treasure hearts (38) are in the
    /// table that now decides which entity events draw particles.
    #[test]
    fn the_table_draws_the_raid_sweat_and_the_dolphin_event() {
        let kind = |entity, event| {
            sunrise_level::particle_options::entity_event_burst(entity, event).map(|(k, _)| k)
        };
        assert_eq!(kind("villager", 42), Some("splash"));
        assert_eq!(kind("dolphin", 38), Some("happy_villager"));
        assert_eq!(kind("villager", 2), None);
    }

    #[test]
    fn villager_pickup_continuation_preserves_live_order_on_reordered_join_list() {
        use super::{VillagerPickupStep, finish_villager_pickup_row};
        use sunrise_core::geometry::{Aabb, Vec3};
        use sunrise_gameplay_common::item_areas::ItemAreas;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::{entities::ItemEntity, join_seq::JoinList};

        fn dropped_item(id: u32, count: u32, at: Vec3) -> ItemEntity {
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
                stack: ItemStack::new("minecraft:bread", count),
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

        fn make_reordered(at: Vec3) -> JoinList<ItemEntity> {
            let mut list: JoinList<ItemEntity> = [
                dropped_item(10, 4, at),
                dropped_item(11, 4, at),
                dropped_item(12, 4, at),
            ]
            .into_iter()
            .collect();
            let mid = list[1].core.join;
            let row = list.extract(mid).unwrap();
            list.put_back(0, row);
            assert!(list[0].core.join > list[1].core.join);
            assert!(list[1].core.join < list[2].core.join);
            list
        }

        struct TestStep {
            dropped: JoinList<ItemEntity>,
            remove_on_take: Option<u32>,
            remove_ids_on_discard: Vec<u32>,
        }

        impl VillagerPickupStep for TestStep {
            fn dropped(&self) -> &JoinList<ItemEntity> {
                &self.dropped
            }
            fn dropped_mut(&mut self) -> &mut JoinList<ItemEntity> {
                &mut self.dropped
            }
            fn announce_take(&mut self) {
                if let Some(id) = self.remove_on_take.take()
                    && let Some(pos) = self.dropped.iter().position(|e| e.core.id == id)
                {
                    self.dropped.remove(pos);
                }
            }
            fn remove_dropped_row(&mut self, index: usize) {
                self.dropped.remove(index);
                for id in std::mem::take(&mut self.remove_ids_on_discard) {
                    if let Some(pos) = self.dropped.iter().position(|e| e.core.id == id) {
                        self.dropped.remove(pos);
                    }
                }
            }
        }

        let pos = Vec3::new(4.0, 66.0, 4.0);
        let reach = Aabb::new(Vec3::new(2.7, 65.75, 2.7), Vec3::new(5.3, 67.95, 5.3));
        let mut prefix_joins = Vec::new();
        let mut suffix_joins = Vec::new();

        // Full pickups across a reordered `[2, 1, 3]` list visit every row in live order.
        let mut step = TestStep {
            dropped: make_reordered(pos),
            remove_on_take: None,
            remove_ids_on_discard: Vec::new(),
        };
        let mut areas = ItemAreas::default();
        let mut scan = areas.scan_with(&step.dropped, reach, Vec::new());
        let mut visited = Vec::new();
        let mut j = 0;
        loop {
            j = scan.next_from(j, step.dropped.len(), step.dropped.stamp());
            let Some(row) = step.dropped.get(j) else {
                break;
            };
            visited.push(row.core.id);
            j = finish_villager_pickup_row(
                &mut step,
                &mut scan,
                j,
                None,
                &mut prefix_joins,
                &mut suffix_joins,
            );
        }
        assert_eq!(visited, vec![11, 10, 12]);
        assert!(step.dropped.is_empty());

        // Callback removing the selected head row (`2`) still continues to row `1` at index 0.
        let mut step = TestStep {
            dropped: make_reordered(pos),
            remove_on_take: Some(11),
            remove_ids_on_discard: Vec::new(),
        };
        let mut scan = areas.scan_with(&step.dropped, reach, Vec::new());
        let next = finish_villager_pickup_row(
            &mut step,
            &mut scan,
            0,
            Some(1),
            &mut prefix_joins,
            &mut suffix_joins,
        );
        assert_eq!(next, 0);
        assert_eq!(step.dropped[next].core.id, 10);

        // Partial pickup with unchanged stamp updates in place and advances to `j + 1`.
        let next = finish_villager_pickup_row(
            &mut step,
            &mut scan,
            0,
            Some(2),
            &mut prefix_joins,
            &mut suffix_joins,
        );
        assert_eq!(next, 1);
        assert_eq!(step.dropped[0].stack.count, 2);
        assert_eq!(step.dropped[next].core.id, 12);

        // Partial pickup when callback removes an earlier row locates `row_join` and updates it.
        step.remove_on_take = Some(10);
        let next = finish_villager_pickup_row(
            &mut step,
            &mut scan,
            1,
            Some(3),
            &mut prefix_joins,
            &mut suffix_joins,
        );
        assert_eq!(next, 1);
        assert_eq!(step.dropped.len(), 1);
        assert_eq!(step.dropped[0].core.id, 12);
        assert_eq!(step.dropped[0].stack.count, 3);

        // Reordered `[2, 1, 3, 4]`: discarding slot 1 while removing both neighbors 2 and 3 visits 4 at slot 0.
        let mut list: JoinList<ItemEntity> = [
            dropped_item(10, 4, pos),
            dropped_item(11, 4, pos),
            dropped_item(12, 4, pos),
            dropped_item(13, 4, pos),
        ]
        .into_iter()
        .collect();
        let mid = list[1].core.join;
        let row = list.extract(mid).unwrap();
        list.put_back(0, row);
        assert!(list[0].core.join > list[1].core.join);
        assert!(list[1].core.join < list[2].core.join);
        assert!(list[2].core.join < list[3].core.join);
        assert_eq!(
            list.iter().map(|e| e.core.id).collect::<Vec<_>>(),
            vec![11, 10, 12, 13]
        );
        let mut step = TestStep {
            dropped: list,
            remove_on_take: None,
            remove_ids_on_discard: vec![11, 12],
        };
        let mut scan = areas.scan_with(&step.dropped, reach, Vec::new());
        let mut visited = Vec::new();
        let mut j = 1;
        loop {
            j = scan.next_from(j, step.dropped.len(), step.dropped.stamp());
            let Some(row) = step.dropped.get(j) else {
                break;
            };
            visited.push(row.core.id);
            j = finish_villager_pickup_row(
                &mut step,
                &mut scan,
                j,
                None,
                &mut prefix_joins,
                &mut suffix_joins,
            );
        }
        assert_eq!(visited, vec![10, 13]);
        assert!(step.dropped.is_empty());
    }
}
