//! Dropped items and experience orbs: their tick (`tick_items`, `tick_dropped_items`,
//! `tick_experience`), the stacks a destroyed container lets fall, and spawning and merging orbs.
use super::*;
use crate::game::server_side::lan_entities::advance_entity_id_counter;
use sunrise_gameplay_common::game::collision_source::Mover;
use sunrise_gameplay_common::game::creatures;
use sunrise_sim::{entities::ItemCells, join_seq::JoinList};

/// The lifted list's removal mask, pending departures and merge grid, indexed by its current
/// row order. `cells` is refilled lazily (reusing map and bucket capacities) only when a merge
/// pass actually queries it, so `give_items_back` compacts `items` before any callback runs
/// without rebuilding `ItemCells` per expiry.
#[derive(Default)]
pub(in crate::game::server_side) struct ItemPass {
    removed: Vec<bool>,
    pub(in crate::game::server_side) cells: ItemCells,
    cells_dirty: bool,
    any_removed: bool,
    pending_left: Vec<u32>,
}

/// Reusable scratch buffers for [`crate::game::ServerGame::tick_dropped_items`].
#[derive(Default)]
pub(in crate::game) struct ItemPassScratch {
    pub(in crate::game::server_side) pass: ItemPass,
    nearby: Vec<sunrise_core::geometry::Aabb>,
    bubble_tops: Vec<sunrise_core::position::BlockPos>,
    destroyed: Vec<(ItemStack, Vec3)>,
}

impl ItemPassScratch {
    /// Run `body` with cleared scratch taken from `owner`, always clearing and restoring it.
    fn run_guarded<Owner, R>(
        owner: &mut Owner,
        take_slot: fn(&mut Owner) -> &mut Self,
        body: impl FnOnce(&mut Owner, &mut Self) -> R,
    ) -> R {
        let mut scratch = std::mem::take(take_slot(owner));
        scratch.clear();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(owner, &mut scratch)));
        scratch.clear();
        *take_slot(owner) = scratch;
        match result {
            Ok(out) => out,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    fn reset(&mut self, item_count: usize) {
        self.pass.removed.clear();
        self.pass.removed.resize(item_count, false);
        self.pass.cells_dirty = true;
        self.pass.any_removed = false;
        self.pass.pending_left.clear();
        self.nearby.clear();
        self.bubble_tops.clear();
        self.destroyed.clear();
    }
    fn clear(&mut self) {
        self.pass.removed.clear();
        self.pass.cells_dirty = true;
        self.pass.any_removed = false;
        self.pass.pending_left.clear();
        self.nearby.clear();
        self.bubble_tops.clear();
        self.destroyed.clear();
    }
}

impl ItemPass {
    fn mark_removed(&mut self, index: usize, id: u32, at: Vec3, record_leave: bool) {
        if self.removed[index] {
            return;
        }
        self.removed[index] = true;
        self.any_removed = true;
        if !self.cells_dirty {
            self.cells.remove(index, at);
        }
        if record_leave {
            self.pending_left.push(id);
        }
    }
}

/// The items `give_items_back` takes again, where the item the loop was at now is (none once it
/// is gone), and the index the loop goes on from.
pub(in crate::game) struct GivenBack {
    pub(in crate::game) items: JoinList<ItemEntity>,
    pub(in crate::game) at: Option<usize>,
    pub(in crate::game) next: usize,
}

impl crate::game::ServerGame<'_> {
    pub fn tick_items(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let mut round = self.item_update_round(lp);
        self.tick_dropped_items(lp, &mut round);
        sunrise_threads::work::clear_work();
        self.drain_entity_inside(lp);
    }
    /// An item that joined during this tick's entity pass: it first ticks on
    /// the next one.
    pub fn joined_during_entity_pass(&self, id: u32) -> bool {
        id > self.server.ticked_entities_through || self.server.contact_drops.contains(&id)
    }
    pub fn tick_dropped_items(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        round: &mut native_ticks::TickRound,
    ) {
        ItemPassScratch::run_guarded(
            self,
            |game| &mut game.server.item_pass_scratch,
            |game, scratch| game.tick_dropped_items_with_scratch(lp, round, scratch),
        );
    }
    fn tick_dropped_items_with_scratch(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        round: &mut native_ticks::TickRound,
        scratch: &mut ItemPassScratch,
    ) {
        // Item update hooks can discard a drop before the pass starts.
        self.native_item_removals_flush(lp, |_| {});
        let mut items = lp.common.lv.entities.dropped.lift();
        // ServerLevel.tick: only entities in entity-ticking chunks tick.
        let ticking = self.entity_ticking_area(lp);
        scratch.reset(items.len());
        let ItemPassScratch {
            pass,
            nearby,
            bubble_tops,
            destroyed,
        } = scratch;
        // A LAN or server guest only shows the host's items.
        let merging = self.common.is_logical_server();
        // `Entity.checkBelowWorld`: below `Level.getMinY() - 64`.
        let void = f64::from(lp.common.lv.world.shape.min_y - 64);
        let mut obstacles =
            sunrise_sim::entities::ObstacleGrid::new(self.entity_collisions(lp, Mover::Passive));
        let mut moves = ahead::Moves::work_out(lp, self, &items, &obstacles, round, |item| {
            item.stack.count > 0
                && &*item.stack.item != "minecraft:air"
                && !self.joined_during_entity_pass(item.core.id)
                && ticking(
                    item.core.position.x.floor() as i32,
                    item.core.position.z.floor() as i32,
                )
        });
        let item_type = sunrise_threads::work::entity_id(native_ticks::ITEM);
        // When entity tick hooks are subscribed, each item hears its Pre right before its own
        // tick (followed by `on_entity_item_update`) and its Post right after it, with the list
        // given back for the call.
        let told = round.told_listening();
        let tell_pre = round.pre();
        let tell_post = round.post();
        let update_hook =
            merging && mod_api::__private::has_part_hook(mod_api::HookId::OnEntityItemUpdate);
        let leave_hook = merging && mod_api::__private::listened(mod_api::HookId::EntityLeaveLevel);
        let mut next = 0;
        'items: while next < items.len() {
            let mut i = next;
            next += 1;
            sunrise_threads::work::set_entity(item_type);
            if pass.removed[i] {
                continue;
            }
            // `addFreshEntity` during the entity pass: the item ticks from the
            // next tick on (`EntityTickList`).
            if merging && self.joined_during_entity_pass(items[i].core.id) {
                continue;
            }
            if !ticking(
                items[i].core.position.x.floor() as i32,
                items[i].core.position.z.floor() as i32,
            ) {
                continue;
            }
            if tell_pre
                || (told
                    && update_hook
                    && mod_api::__private::item_listens(
                        mod_api::HookId::OnEntityItemUpdate,
                        &items[i].stack.item,
                    ))
            {
                let (id, join) = (items[i].core.id, items[i].core.join);
                let given = self.give_items_back(lp, items, pass, i, round, |game, lp, round| {
                    if lp
                        .common
                        .lv
                        .entities
                        .dropped
                        .locate(join)
                        .is_some_and(|k| lp.common.lv.entities.dropped[k].core.id == id)
                        && (!tell_pre
                            || game.native_tick_pre_one(lp, round, id, native_ticks::ITEM))
                    {
                        if tell_pre {
                            game.native_item_removals_flush(lp, |_| {});
                        }
                        if update_hook
                            && let Some(k) = lp
                                .common
                                .lv
                                .entities
                                .dropped
                                .locate(join)
                                .filter(|&k| lp.common.lv.entities.dropped[k].core.id == id)
                        {
                            if game.item_update_halts(lp, k) {
                                round.halt(id);
                            }
                            if tell_post {
                                game.native_item_removals_flush(lp, |_| {});
                                if !lp
                                    .common
                                    .lv
                                    .entities
                                    .dropped
                                    .locate(join)
                                    .is_some_and(|k| lp.common.lv.entities.dropped[k].core.id == id)
                                {
                                    game.native_tick_post_one(lp, round, id, native_ticks::ITEM);
                                }
                            }
                        }
                    }
                });
                (items, next) = (given.items, given.next);
                let Some(at) = given.at else {
                    continue;
                };
                i = at;
            }
            if round.canceled(items[i].core.id) {
                continue;
            }
            let mut expiry_discarded = false;
            let mut env_destroyed = None;
            'tick: {
                if round.halted(items[i].core.id) {
                    break 'tick;
                }
                crate::game::record_turn!(
                    lp.common.lv.dim(),
                    items[i].core.id,
                    "minecraft:item",
                    None
                );
                // `ItemEntity.tick`: after `onEntityItemUpdate`, an empty stack discards itself.
                if items[i].stack.count == 0 || &*items[i].stack.item == "minecraft:air" {
                    let (id, at) = (items[i].core.id, items[i].core.position);
                    pass.mark_removed(i, id, at, merging && !lp.common.lv.persist.live.is_empty());
                    break 'tick;
                }
                self.tick_saved_invulnerable_time(lp, items[i].core.id);
                let (no_physics, alive, discarded, entered) = items
                    .with_one_and_rest(i, |item, before, after| {
                        let sources = |id| {
                            before
                                .iter()
                                .chain(after)
                                .zip(pass.removed[..i].iter().chain(&pass.removed[i + 1..]))
                                .find(|(p, removed)| p.core.id == id && !**removed && p.health > 0)
                                .map(|(p, _)| {
                                    (
                                        sunrise_gameplay_common::game::commands_common::Target::Item(
                                            id,
                                        ),
                                        p.core.position.components(),
                                    )
                                })
                        };
                        let revision = lp.common.lv.world.revision;
                        let mut at_turn = |item: &mut ItemEntity| {
                            // `getEntityCollisions(entity, bounds.expandTowards(movement))`: the boxes around
                            // where the item can reach this tick.
                            obstacles.near(ahead::reach(item), nearby);
                            // ItemEntity.tick's noPhysics (servers only): out of a block, a solid entity
                            // or the border, placed or closed on it, towards the closest open side (#1252).
                            let no_physics = merging
                                && item.inside_block(
                                    &lp.common.lv.world,
                                    self.common.collision,
                                    nearby,
                                    Some(lp.common.lv.border.geometry()),
                                );
                            // `moveTowardsClosestSpace` draws the speed from the item's own random.
                            let escape_speed =
                                no_physics.then(|| item.random.next_float() * 0.2 + 0.1);
                            let mut entered = Vec::new();
                            let (alive, discarded) = self.tick_item_with_block_contacts(lp,
                                item,
                                escape_speed,
                                nearby,
                                false,
                                Some(&sources),
                                &mut |splash| entered.push(splash),
                            );
                            (no_physics, alive, discarded, entered)
                        };
                        match moves.take(i, item, revision, &mut at_turn) {
                            Some(moved) => moved,
                            None => at_turn(item),
                        }
                    })
                    .expect("the item tick has a current row");
                let item = &mut items[i];
                // Entity.doWaterSplashEffect: the server plays the sound (broadcast
                // to clients). Its addParticle is empty.
                for splash in entered {
                    if let sunrise_sim::entities::ItemSplash::Sound { at, volume, pitch } = splash {
                        self.server_play_sound(
                            "minecraft:entity.generic.splash",
                            at,
                            volume,
                            pitch,
                        );
                    }
                }
                if discarded {
                    if merging
                        && item.health <= 0
                        && mod_api::__private::item_listens(
                            mod_api::HookId::ItemDestroyed,
                            &item.stack.item,
                        )
                    {
                        let damage_type = self
                            .server
                            .item_destroyed_damage
                            .take_if(|(destroyed_id, _)| *destroyed_id == item.core.id)
                            .map(|(_, ty)| ty)
                            .unwrap_or_else(|| "minecraft:generic".to_owned());
                        if !pass.cells_dirty {
                            pass.cells.moved(i, item.previous, item.core.position);
                        }
                        env_destroyed = Some((item.core.id, item.core.position, damage_type));
                    } else {
                        self.server
                            .item_destroyed_damage
                            .take_if(|(destroyed_id, _)| *destroyed_id == item.core.id);
                        let (id, at) = (item.core.id, item.previous);
                        pass.mark_removed(
                            i,
                            id,
                            at,
                            merging && !lp.common.lv.persist.live.is_empty(),
                        );
                    }
                    break 'tick;
                }
                if merging && !no_physics {
                    self.item_landing_event(
                        lp,
                        item.core.id,
                        item.previous,
                        item.core.position,
                        item.ground.on_ground,
                    );
                    self.entity_powder_snow_particles(
                        lp,
                        item.previous,
                        item.core.position,
                        item.bounds(),
                        item.core.velocity,
                        false,
                    );
                }
                if !pass.cells_dirty {
                    pass.cells.moved(i, item.previous, item.core.position);
                }
                // Entity.handleOnAboveBubbleColumn: the server sends the particles of
                // the surface of a bubble column the item is at the top of.
                if merging {
                    bubble_tops.extend(sunrise_sim::motion::bubble_column_surfaces(
                        &lp.common.lv.world,
                        self.common.pack.assets.registry,
                        self.common.res.facts(),
                        self.common.collision,
                        item.bounds(),
                    ));
                }
                // ItemEntity.tick: merge every 2 ticks while moving between
                // blocks, every 40 otherwise, before the lifetime check.
                let block = |v: Vec3| (v.x.floor(), v.y.floor(), v.z.floor());
                let rate = if block(item.previous) == block(item.core.position) {
                    40
                } else {
                    2
                };
                if merging
                    && (alive || item.age <= ItemEntity::LIFETIME && item.core.position.y >= void)
                    && item.ticks.is_multiple_of(rate)
                {
                    if pass.cells_dirty {
                        pass.cells.rebuild_live(&items, &pass.removed);
                        pass.cells_dirty = false;
                    }
                    let max_stack = |stack: &ItemStack| self.stack_max_size(stack).max(1);
                    let record_leave = merging && !lp.common.lv.persist.live.is_empty();
                    let (removed, cells, any_removed, pending_left) = (
                        &mut pass.removed,
                        &mut pass.cells,
                        &mut pass.any_removed,
                        &mut pass.pending_left,
                    );
                    // A merge may take this item or a neighbour out of the pass.
                    sunrise_sim::entities::merge_with_neighbours_recording(
                        &mut items,
                        removed,
                        cells,
                        i,
                        true,
                        &max_stack,
                        &mut |emptied_id| {
                            crate::game::record_departure!(
                                lp.common.lv.dim(),
                                emptied_id,
                                "minecraft:item",
                                Some("discarded")
                            );
                            *any_removed = true;
                            if record_leave {
                                pending_left.push(emptied_id);
                            }
                        },
                    );
                }
                let mut alive =
                    alive || (items[i].age < items[i].lifespan && items[i].core.position.y >= void);
                if merging
                    && !pass.removed[i]
                    && items[i].age >= items[i].lifespan
                    && items[i].core.position.y >= void
                {
                    // NeoForge `ItemEntity.tick` evaluates the left-hand `this.lifespan`
                    // before calling `EventHooks.onItemExpire(this)`.
                    let lifespan = items[i].lifespan;
                    let mut extra_life = 0;
                    if mod_api::__private::listened(mod_api::HookId::ItemExpire) {
                        let (id, join) = (items[i].core.id, items[i].core.join);
                        let given =
                            self.give_items_back(lp, items, pass, i, round, |game, lp, round| {
                                if let Some(epoch) = game.common.native_lifecycle.epoch()
                                    && lp.common.lv.entities.dropped.locate(join).is_some_and(|k| {
                                        lp.common.lv.entities.dropped[k].core.id == id
                                    })
                                {
                                    let item = mod_api::ItemEntityRef::new(
                                        mod_api::EntityRef::new(epoch, id),
                                    );
                                    game.native_item_expire(lp, item, &mut extra_life);
                                }
                                if tell_post {
                                    game.native_item_removals_flush(lp, |_| {});
                                    if !lp.common.lv.entities.dropped.locate(join).is_some_and(
                                        |k| lp.common.lv.entities.dropped[k].core.id == id,
                                    ) {
                                        game.native_tick_post_one(
                                            lp,
                                            round,
                                            id,
                                            native_ticks::ITEM,
                                        );
                                    }
                                }
                            });
                        (items, next) = (given.items, given.next);
                        let Some(at) = given.at else {
                            continue 'items;
                        };
                        i = at;
                    }
                    let item = &mut items[i];
                    // NeoForge `ItemEntity.tick`: Java int addition, then clamp to
                    // `0..=Short.MAX_VALUE - 1`, without rewinding `age`.
                    item.lifespan = lifespan
                        .wrapping_add(extra_life)
                        .clamp(0, ItemEntity::MAX_LIFESPAN);
                    alive = item.age < item.lifespan
                        && item.core.position.y >= void
                        && item.stack.count > 0;
                    expiry_discarded = !alive;
                }
                if !alive || pass.removed[i] {
                    let (id, at) = (items[i].core.id, items[i].core.position);
                    #[cfg(feature = "state-digest")]
                    if !pass.removed[i] {
                        crate::game::record_departure!(
                            lp.common.lv.dim(),
                            id,
                            "minecraft:item",
                            Some("discarded")
                        );
                    }
                    pass.mark_removed(i, id, at, merging && !lp.common.lv.persist.live.is_empty());
                    break 'tick;
                }
                let item = &mut items[i];
                let from = item.previous;
                let to = item.core.position;
                if round.sections() {
                    let live = self.entity_section_step_visible(
                        lp,
                        item.core.id,
                        [from.x, from.y, from.z],
                        [to.x, to.y, to.z],
                    );
                    if !live {
                        let id = item.core.id;
                        crate::game::record_departure!(
                            lp.common.lv.dim(),
                            id,
                            "minecraft:item",
                            Some("discarded")
                        );
                        pass.mark_removed(
                            i,
                            id,
                            to,
                            merging && !lp.common.lv.persist.live.is_empty(),
                        );
                        break 'tick;
                    }
                } else {
                    self.common.entity_section_entered(
                        item.core.id,
                        [from.x, from.y, from.z],
                        [to.x, to.y, to.z],
                    );
                }
            }
            if let Some((id, at, damage_type)) = env_destroyed {
                let mut drops = Vec::new();
                let given = self.give_items_back(lp, items, pass, i, round, |game, lp, round| {
                    drops = if let Some(k) =
                        native_ticks::place(&lp.common.lv.entities.dropped, i, |item| {
                            item.core.id == id
                        }) {
                        game.destroy_item_entity_drops(lp, k, &damage_type)
                    } else {
                        Vec::new()
                    };
                    if tell_post
                        && !lp
                            .common
                            .lv
                            .entities
                            .dropped
                            .iter()
                            .any(|item| item.core.id == id)
                    {
                        game.native_tick_post_one(lp, round, id, native_ticks::ITEM);
                    }
                });
                (items, next) = (given.items, given.next);
                for stack in drops {
                    destroyed.push((stack, at));
                }
                if let Some(at_idx) = given.at {
                    i = at_idx;
                    let (id, at) = (items[i].core.id, items[i].core.position);
                    pass.mark_removed(i, id, at, merging && !lp.common.lv.persist.live.is_empty());
                } else {
                    continue;
                }
            }
            // `Entity.discard` calls `ServerLevel.EntityCallbacks.onTrackingEnd` within
            // this turn. Restore surviving drops for the leave hook even without a Post.
            if tell_post
                || (expiry_discarded && leave_hook && !lp.common.lv.persist.live.is_empty())
            {
                let id = items[i].core.id;
                let given = self.give_items_back(lp, items, pass, i, round, |game, lp, round| {
                    if tell_post {
                        game.native_tick_post_one(lp, round, id, native_ticks::ITEM);
                    }
                });
                (items, next) = (given.items, given.next);
            }
        }
        for pos in bubble_tops.drain(..) {
            self.bubble_column_particles(lp, pos);
        }
        if pass.any_removed {
            let mut k = 0;
            items.retain(|_| {
                let keep = !pass.removed[k];
                k += 1;
                keep
            });
        }
        if !pass.pending_left.is_empty() {
            items = self.hand_back_dropped(lp, items, |game, lp| {
                for id in pass.pending_left.drain(..) {
                    game.native_entity_left(lp, id);
                }
                game.native_item_removals_flush(lp, |_| {});
            });
        }
        let Some(p) = lp.common.pl.player.as_ref() else {
            self.common.put_back_dropped(&mut lp.common, items);
            self.spawn_destroyed_contents_drain(lp, destroyed);
            return;
        };
        if p.health.dead_or_dying() || self.common.spectator(&lp.common) {
            self.common.put_back_dropped(&mut lp.common, items);
            self.spawn_destroyed_contents_drain(lp, destroyed);
            return;
        }
        let w = f64::from(p.dimensions.width) / 2.0;
        let (min, max) = (
            [
                p.position.x - w - 1.0,
                p.position.y - 0.5,
                p.position.z - w - 1.0,
            ],
            [
                p.position.x + w + 1.0,
                p.position.y + f64::from(p.dimensions.height) + 0.5,
                p.position.z + w + 1.0,
            ],
        );
        let feet = [p.position.x, p.position.y, p.position.z];
        let own = self.common.level.ensure_player_uuid();
        self.native_player_pickups(lp, &mut items, (min, max), feet, own);
        self.common.put_back_dropped(&mut lp.common, items);
        self.spawn_destroyed_contents_drain(lp, destroyed);
    }
    #[inline(always)]
    fn hand_back_dropped(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        items: JoinList<ItemEntity>,
        work: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn),
    ) -> JoinList<ItemEntity> {
        self.common.put_back_dropped(&mut lp.common, items);
        work(self, lp);
        lp.common.lv.entities.dropped.lift()
    }

    #[inline(always)]
    fn with_lifted_orbs<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        order: sunrise_sim::join_seq::RestoreOrder,
        work: impl FnOnce(
            &mut Self,
            &mut crate::game::server_side::ServerTurn,
            &mut JoinList<ExperienceOrb>,
        ) -> R,
    ) -> R {
        let mut orbs = lp.common.lv.entities.orbs.lift();
        let result = work(self, lp, &mut orbs);
        lp.common.lv.entities.orbs.restore(orbs, order);
        result
    }

    /// Gives the lifted items back to the level for a hook that reads them live (a named item's
    /// own Pre or Post, at item `i`), then takes them again. The items gone this pass so far
    /// leave the list first, so the hook sees the level as it stands. When none left, none
    /// joined during the pass and the hook wrote no item (the list's write stamp didn't move),
    /// the list comes back as it went and `pass.removed` stays as it is; otherwise it is reset
    /// and `pass.cells` marked dirty for the list taken back. The loop goes on right after
    /// item `i`, or, when it is gone, after where it stood in the list's join order.
    pub(in crate::game::server_side) fn give_items_back(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut items: JoinList<ItemEntity>,
        pass: &mut ItemPass,
        i: usize,
        round: &mut native_ticks::TickRound,
        call: impl FnOnce(
            &mut Self,
            &mut crate::game::server_side::ServerTurn,
            &mut native_ticks::TickRound,
        ),
    ) -> GivenBack {
        #[cfg(test)]
        GIVE_ITEMS_BACK_CALLS.set(GIVE_ITEMS_BACK_CALLS.get() + 1);
        let (id, join) = (items[i].core.id, items[i].core.join);
        let same_rows = lp.common.lv.entities.dropped.is_empty();
        let compacted = pass.any_removed;
        if compacted {
            let mut k = 0;
            items.retain(|_| {
                let keep = !pass.removed[k];
                k += 1;
                keep
            });
            pass.any_removed = false;
            pass.cells_dirty = true;
        }
        let mut left = std::mem::take(&mut pass.pending_left);
        self.common.put_back_dropped(&mut lp.common, items);
        let restored = lp.common.lv.entities.dropped.stamp();
        if !left.is_empty() {
            for &left_id in &left {
                self.native_entity_left(lp, left_id);
            }
            self.native_item_removals_flush(lp, |_| {});
            left.clear();
        }
        pass.pending_left = left;
        call(self, lp, round);
        self.native_item_removals_flush(lp, |_| {});
        let unchanged =
            same_rows && !compacted && lp.common.lv.entities.dropped.stamp() == restored;
        let items = lp.common.lv.entities.dropped.lift();
        if unchanged {
            return GivenBack {
                items,
                at: Some(i),
                next: i + 1,
            };
        }
        pass.removed.clear();
        pass.removed.resize(items.len(), false);
        pass.cells_dirty = true;
        let at = items.locate(join).filter(|&k| items[k].core.id == id);
        let next = match at {
            Some(at) => at + 1,
            None => items.partition_point(|item| item.core.join <= join),
        };
        GivenBack { items, at, next }
    }
    /// `ItemUtils.onContainerDestroyed`: spilled stacks use their own constructor
    /// motion (0.2 up and ±0.1 sideways), leaving the level random untouched.
    pub fn spawn_destroyed_contents(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut destroyed: Vec<(ItemStack, Vec3)>,
    ) {
        self.spawn_destroyed_contents_drain(lp, &mut destroyed);
    }
    fn spawn_destroyed_contents_drain(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        destroyed: &mut Vec<(ItemStack, Vec3)>,
    ) {
        for (stack, at) in destroyed.drain(..) {
            self.spawn_item_own(lp, stack, [at.x, at.y, at.z], 0);
        }
    }
    /// `ExperienceOrb.award`: orbs of the largest sizes; each draws the id
    /// `tryMergeToExisting` compares from the level random, then moves with
    /// its own random.
    pub fn spawn_orbs(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        value: u32,
    ) {
        self.spawn_orbs_toward(lp, at, [0.0; 3], value);
    }
    /// `ExperienceOrb.awardWithDirection`: `award` whose fresh orbs start
    /// `roughly` that way (`new ExperienceOrb(level, pos, roughly, value)`).
    pub(in crate::game::server_side) fn spawn_orbs_toward(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        roughly: [f64; 3],
        mut value: u32,
    ) {
        while value > 0 {
            let v = ExperienceOrb::split(value);
            value -= v;
            let merge_id = lp.common.lv.world.random.next_int_bound(40).unwrap_or(0);
            if !self.merge_new_orb(lp, at, v, merge_id) {
                self.add_orb_toward(lp, at, roughly, v);
            }
        }
    }
    /// `ExperienceOrb.tryMergeToExisting`: an orb of the same value within a
    /// 1 block box of `at`, whose id is a multiple of 40 from `merge_id`, takes
    /// the new one as one more in its count (and restarts its age); otherwise
    /// a fresh orb spawns.
    pub fn award_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        value: u32,
        merge_id: i32,
    ) {
        if !self.merge_new_orb(lp, at, value, merge_id) {
            self.add_orb(lp, at, value);
        }
    }
    /// `tryMergeToExisting`: true when an orb took the new one.
    pub(in crate::game::server_side) fn merge_new_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        value: u32,
        merge_id: i32,
    ) -> bool {
        let centre = Vec3::new(at[0], at[1], at[2]);
        let half = Vec3::new(0.5, 0.5, 0.5);
        let area = Aabb::new(centre.subtract(half), centre.add_vector(half));
        // A server's orbs are its own; a LAN or server guest only shows them.
        if self.common.is_logical_server() {
            for i in 0..lp.common.lv.entities.orbs.len() {
                let o = &lp.common.lv.entities.orbs[i];
                if !o.bounds().intersects(area) {
                    continue;
                }
                let vanilla = o.can_merge(merge_id as u32, value as i32);
                let (join, id, count, age) = (o.core.join, o.core.id, o.count, o.age);
                let orb_value = o.value;
                self.journal_orb_merge(lp, join, (orb_value, count, age));
                if !self.orb_merges(lp, id, orb_value, count, 0, value as i32, 1, vanilla) {
                    self.restore_orb(lp, join, orb_value, count, age);
                    continue;
                }
                let Some(i) = lp.common.lv.entities.orbs.locate(join) else {
                    continue;
                };
                let o = &mut lp.common.lv.entities.orbs[i];
                // A mod's write in the merge hook is the merged orb; else one more in its count.
                if (o.value, o.count) == (orb_value, count) {
                    if count >= sunrise_sim::orb_limits::MAX_COUNT {
                        continue;
                    }
                    o.count += 1;
                }
                o.age = 0;
                return true;
            }
        }
        false
    }
    /// Puts back what a merge hook may have written to the orb `join`: a refused merge
    /// leaves both orbs as they were.
    pub(in crate::game::server_side) fn restore_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        join: sunrise_sim::join_seq::JoinSeq,
        value: i32,
        count: u32,
        age: i32,
    ) {
        if let Some(i) = lp.common.lv.entities.orbs.locate(join) {
            let orb = &mut lp.common.lv.entities.orbs[i];
            (orb.value, orb.count, orb.age) = (value, count, age);
        }
    }
    /// Whether orb `into` takes orb `from` (0: a spawning orb of `from_value`),
    /// given vanilla's `canMerge` answer: the mods may flip it, then cancel the merge.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::game::server_side) fn orb_merges(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        into: u32,
        into_value: i32,
        into_count: u32,
        from: u32,
        from_value: i32,
        from_count: u32,
        vanilla: bool,
    ) -> bool {
        let dimension = lp.common.lv.dim().id();
        let mut can_merge = vanilla;
        self.native_experience_orb_can_merge(
            lp,
            dimension,
            into,
            from,
            into_value,
            from_value,
            &mut can_merge,
        );
        if !can_merge {
            return false;
        }
        let mut canceled = false;
        self.native_experience_orb_merge(
            lp,
            mod_api::__private::ExperienceOrbMergeCall {
                dimension,
                into,
                from,
                into_value,
                into_count,
                from_value,
                from_count,
                canceled: &mut canceled,
            },
        );
        !canceled
    }
    /// `ExperienceOrb.tick`'s scan before movement, once every twenty ticks.
    /// Hooks can change the resident list, so retain join identities, not indices.
    pub fn merge_orb(&mut self, lp: &mut crate::game::server_side::ServerTurn, i: usize) {
        if !lp.common.lv.entities.orbs[i].ticks.is_multiple_of(20) {
            return;
        }
        let into_join = lp.common.lv.entities.orbs[i].core.join;
        let area = lp.common.lv.entities.orbs[i]
            .bounds()
            .inflate(Vec3::new(0.5, 0.5, 0.5));
        let candidates: Vec<_> = lp
            .common
            .lv
            .entities
            .orbs
            .iter()
            .filter(|o| o.core.join != into_join && o.bounds().intersects(area))
            .map(|o| o.core.join)
            .collect();
        for from_join in candidates {
            let Some(i) = lp.common.lv.entities.orbs.locate(into_join) else {
                return;
            };
            let Some(j) = lp.common.lv.entities.orbs.locate(from_join) else {
                continue;
            };
            let (a, b) = (
                &lp.common.lv.entities.orbs[i],
                &lp.common.lv.entities.orbs[j],
            );
            let (into, into_value, into_count, into_age) = (a.core.id, a.value, a.count, a.age);
            let (from, from_value, from_count) = (b.core.id, b.value, b.count);
            let vanilla = b.can_merge(a.core.id, a.value);
            if !self.orb_merges(
                lp, into, into_value, into_count, from, from_value, from_count, vanilla,
            ) {
                self.restore_orb(lp, into_join, into_value, into_count, into_age);
                continue;
            }
            let Some(i) = lp.common.lv.entities.orbs.locate(into_join) else {
                return;
            };
            let written = (
                lp.common.lv.entities.orbs[i].value,
                lp.common.lv.entities.orbs[i].count,
            ) != (into_value, into_count);
            let fresh = lp.common.lv.entities.orbs.locate(from_join).filter(|&j| {
                let (a, b) = (
                    &lp.common.lv.entities.orbs[i],
                    &lp.common.lv.entities.orbs[j],
                );
                (b.value, b.count) == (from_value, from_count)
                    && b.bounds()
                        .intersects(a.bounds().inflate(Vec3::new(0.5, 0.5, 0.5)))
            });
            // A mod's write in the merge hook is the merged orb; else `into` adds the
            // source's count. A stale source, or a count past what a save holds, refuses
            // the merge and puts a written `into` back.
            let count = if written {
                Some(lp.common.lv.entities.orbs[i].count)
            } else {
                into_count
                    .checked_add(from_count)
                    .filter(|&c| c <= sunrise_sim::orb_limits::MAX_COUNT)
            };
            let (Some(j), Some(count)) = (fresh, count) else {
                self.restore_orb(lp, into_join, into_value, into_count, into_age);
                continue;
            };
            #[cfg(feature = "state-digest")]
            let orb_id = lp.common.lv.entities.orbs[j].core.id;
            let age = lp.common.lv.entities.orbs[j].age;
            lp.common.lv.entities.orbs[i].count = count;
            lp.common.lv.entities.orbs[i].age = lp.common.lv.entities.orbs[i].age.min(age);
            lp.common.lv.entities.orbs.remove(j);
            crate::game::record_departure!(
                lp.common.lv.dim(),
                orb_id,
                "minecraft:experience_orb",
                Some("discarded")
            );
        }
    }
    /// `Entity.unstuckIfPossible`, which `ExperienceOrb`'s constructor runs on an
    /// orb whose box is in a block: the free spot nearest its box's centre. An
    /// orb in open air keeps its position.
    pub(in crate::game::server_side) fn unstuck_orb(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        at: [f64; 3],
    ) -> [f64; 3] {
        let b = self.common.res.behaviours();
        let border = self.border_bounds(lp);
        ExperienceOrb::unstuck(Vec3::new(at[0], at[1], at[2]), &border, |p| {
            b.collision_shape(lp.common.lv.world.block(p.x, p.y, p.z))
                .map(|s| s.moved(Vec3::new(f64::from(p.x), f64::from(p.y), f64::from(p.z))))
        })
        .map_or(at, |p| [p.x, p.y, p.z])
    }
    /// `new ExperienceOrb(level, pos, Vec3.ZERO, value)`: yaw and motion from
    /// the orb's own random.
    pub fn add_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        value: u32,
    ) {
        self.add_orb_toward(lp, at, [0.0; 3], value);
    }
    /// `new ExperienceOrb(level, pos, roughly, value)`: a random motion that
    /// points against `roughly` is turned round, and the orb starts half its
    /// size (0.25) along `roughly`, unstuck if it collides there.
    pub(in crate::game::server_side) fn add_orb_toward(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        roughly: [f64; 3],
        value: u32,
    ) {
        let len_sqr = roughly.iter().map(|v| v * v).sum::<f64>();
        // Vec3.normalize: a vector shorter than 1e-5 has no direction.
        let len = len_sqr.sqrt();
        let unit = if len < 1.0e-5 {
            [0.0; 3]
        } else {
            roughly.map(|v| v / len)
        };
        let at = self.unstuck_orb(lp, [0, 1, 2].map(|a| at[a] + unit[a] * 0.25));
        let mut r = random_source::entity();
        let _yaw = r.next_float();
        let p = Vec3::new(at[0], at[1], at[2]);
        let mut velocity = Vec3::new(
            (r.next_double() * 0.2 - 0.1) * 2.0,
            r.next_double() * 0.2 * 2.0,
            (r.next_double() * 0.2 - 0.1) * 2.0,
        );
        let dot = roughly[0] * velocity.x + roughly[1] * velocity.y + roughly[2] * velocity.z;
        if len_sqr > 0.0 && dot < 0.0 {
            velocity = Vec3::new(-velocity.x, -velocity.y, -velocity.z);
        }
        advance_entity_id_counter(&mut self.server.next_entity);
        lp.common.lv.entities.orbs.push(ExperienceOrb {
            size_answer: None,
            attachment_lifetime: Default::default(),
            fall_distance: 0.0,
            rotation: [0.0, 0.0],
            core: sunrise_sim::entity_core::EntityCore::new(
                mod_api::__private::entity_types::EXPERIENCE_ORB,
                self.server.next_entity,
                p,
                velocity,
            ),
            no_gravity: false,
            previous: p,
            // `getExperienceValue` sizes: 1 to 2477.
            value: value as i32,
            age: 0,
            ground: Default::default(),
            count: 1,
            ticks: 0,
            health: 5,
            air: 300,
            following: None,
            fire_ticks: 0,
        });
        // ServerLevel.addFreshEntity.
        self.native_joins_flush(lp, false, 0);
    }
    /// The orbs' tick, but for the movement: that is `run_ordered_ticks`'s,
    /// in join order with the other kinds.
    pub fn tick_experience(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if lp.pl.xp_delay > 0 {
            lp.pl.xp_delay -= 1;
        }
        let spectator = self.common.spectator(&lp.common);
        let player = lp
            .common
            .pl
            .player
            .as_ref()
            .filter(|p| !p.health.dead_or_dying() && !spectator);
        // Player.aiStep: standing, the pickup area is the player's box
        // inflated by (1, 0.5, 1); riding, the union with the vehicle's box
        // inflated by (1, 0, 1).
        let bounds = player.map(|p| {
            let w = f64::from(p.dimensions.width) / 2.0;
            let own = Aabb::new(
                Vec3::new(p.position.x - w, p.position.y, p.position.z - w),
                Vec3::new(
                    p.position.x + w,
                    p.position.y + f64::from(p.dimensions.height),
                    p.position.z + w,
                ),
            );
            let area = match self.riding_box(lp) {
                Some(vehicle) => own.union_bounds(vehicle).inflate(Vec3::new(1.0, 0.0, 1.0)),
                None => own.inflate(Vec3::new(1.0, 0.5, 1.0)),
            };
            (
                [
                    area.min_position().x,
                    area.min_position().y,
                    area.min_position().z,
                ],
                [
                    area.max_position().x,
                    area.max_position().y,
                    area.max_position().z,
                ],
            )
        });
        // The batch is lifted while it is searched, as the pass's other kinds are; the orb is
        // taken from the restored list, where a `pickup_xp` listener reaches it.
        let touched = self.with_lifted_orbs(
            lp,
            sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst,
            |game, lp, orbs| {
                let _ = &game;
                #[cfg(any(test, feature = "test-support"))]
                crate::game::server_side::entity_server::taken_pass_tests::after_take(game, lp);
                // ExperienceOrb.playerTouch takes nothing while takeXpDelay runs, and sets it to 2 when
                // it takes one: at most one orb a tick.
                bounds
                    .filter(|_| lp.pl.xp_delay == 0)
                    .and_then(|(min, max)| {
                        orbs.iter()
                            .find(|o| {
                                o.core.position.x + 0.25 > min[0]
                                    && o.core.position.x - 0.25 < max[0]
                                    && o.core.position.y + 0.5 > min[1]
                                    && o.core.position.y < max[1]
                                    && o.core.position.z + 0.25 > min[2]
                                    && o.core.position.z - 0.25 < max[2]
                            })
                            .map(|o| o.core.join)
                    })
            },
        );
        if let Some(index) = touched.and_then(|join| lp.common.lv.entities.orbs.locate(join)) {
            self.host_take_orb(lp, index);
        }
    }

    /// `ExperienceOrb.playerTouch` for the host's own player, whose `takeXpDelay` is 0, and the
    /// resident orb at `index`: `pickup_xp` (NeoForge's `PlayerXpEvent.PickupXp`), then
    /// `takeXpDelay = 2`, the take animation and sound, Mending with the orb's signed value and
    /// the rest as points, then one off the orb's count, discarding it at 0. False when a mod
    /// vetoed the pickup or removed the orb.
    pub(in crate::game) fn host_take_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) -> bool {
        let join = lp.common.lv.entities.orbs[index].core.join;
        let orb_id = lp.common.lv.entities.orbs[index].core.id;
        // On a server only (the guests' pass asks the same), and only when a mod hears it.
        let server = self.common.is_logical_server()
            || self.server.serving.is_some()
            || self.common.options.dedicated.is_some();
        if server
            && mod_api::__private::listened(mod_api::HookId::PickupXp)
            && let Some(epoch) = self.common.native_lifecycle.epoch()
        {
            let orb = mod_api::ExperienceOrbRef::new(mod_api::EntityRef::new(epoch, orb_id));
            let mut canceled = false;
            let player = self.native_acting_id(lp);
            let dimension = lp.common.lv.dim().id();
            self.native_pickup_xp(lp, player, dimension, orb, &mut canceled);
            if canceled {
                return false;
            }
        }
        // A callback may have committed a discard: the row stays until removals flush.
        let live = |game: &Self, lp: &crate::game::server_side::ServerTurn| {
            !game.server.held_out.contains(&orb_id)
                && game.resident_source_target_visible(
                    lp,
                    lp.common.lv.dim().key(),
                    crate::game::commands::Target::Orb(orb_id),
                )
        };
        if !live(self, lp) {
            return false;
        }
        let Some(index) = lp.common.lv.entities.orbs.locate(join) else {
            return false;
        };
        lp.pl.xp_delay = 2;
        let o = lp.common.lv.entities.orbs[index].clone();
        // ClientPacketListener.handleTakeItemEntity: every orb taken sounds at the orb, whether
        // Mending took its points or not.
        let mut r = random_source::create();
        let pitch = (r.next_float() - r.next_float()) * 0.35 + 0.9;
        let at = [o.core.position.x, o.core.position.y, o.core.position.z];
        self.server_play_sound("minecraft:entity.experience_orb.pickup", at, 0.1, pitch);
        let value = o.value;
        // ExperienceOrb.playerTouch repairs with the signed value, whatever it is.
        let rest = self.mending(lp, value);
        if rest > 0 {
            self.give_experience_points(lp, rest);
        }
        if !live(self, lp) {
            return false;
        }
        // A merged orb gives its value once per count and goes at zero.
        if let Some(index) = lp.common.lv.entities.orbs.locate(join) {
            if lp.common.lv.entities.orbs[index].count <= 1 {
                self.remove_orb(lp, index);
            } else {
                lp.common.lv.entities.orbs[index].count -= 1;
            }
        }
        true
    }

    /// `ExperienceOrb.playerTouch` now, for the player in place (the host's own, or the guest
    /// whose turn it is) and the resident orb `id`: what the pass does for the orb it takes,
    /// whether or not the orb is in reach. False while `takeXpDelay` runs, for a player with no
    /// body here, and when a mod vetoes the pickup through `pickup_xp`.
    pub(in crate::game) fn native_touch_orb_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        let Some(index) = lp
            .common
            .lv
            .entities
            .orbs
            .iter()
            .position(|o| o.core.id == id)
        else {
            return false;
        };
        // In a guest's turn, `xp_delay` is the guest's own `takeXpDelay`.
        if lp.pl.xp_delay > 0 {
            return false;
        }
        if let Some(conn) = self.server.players.actor_conn() {
            let Some(host) = self.server.lan.as_ref() else {
                return false;
            };
            let records = crate::game::server_side::players::ServerPlayersRef::new(
                &self.server.players,
                &lp.common.pl,
                &lp.pl,
            );
            let Some(guest) = host.hub.guest_read(conn, &records) else {
                return false;
            };
            let (collector, position, uuid, name) = (
                guest.entity_id,
                guest.position(),
                guest.uuid,
                guest.name.clone(),
            );
            return self.guest_take_orb(lp, conn, collector, position, uuid, &name, index);
        }
        if lp.common.pl.player.is_none() {
            return false;
        }
        self.host_take_orb(lp, index)
    }

    /// `ServerLevel.addFreshEntity` of the item `id` that `push_item_entity`
    /// made, with the stack it holds now.
    /// Whether the item entity is in the level after its join: false when a join listener kept
    /// it out (or no such item entity was made).
    pub(in crate::game) fn join_item_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        position: [f64; 3],
    ) -> bool {
        self.announce_item_entity(lp, id, position, false)
    }

    pub(in crate::game) fn join_removal_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        position: [f64; 3],
    ) {
        self.announce_item_entity(lp, id, position, true);
    }

    pub(in crate::game) fn announce_item_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        position: [f64; 3],
        in_removal: bool,
    ) -> bool {
        let Some((item, count)) = lp
            .common
            .lv
            .entities
            .dropped
            .iter()
            .rev()
            .find(|d| d.core.id == id)
            .map(|d| (d.stack.item.clone(), d.stack.count as i32))
        else {
            return false;
        };
        if !mod_api::__private::mods().is_empty() {
            self.common.native_lifecycle.pending_item_spawns.push((
                id,
                item.to_string(),
                count,
                position,
            ));
            if in_removal {
                self.flush_removal_join(lp, id)
            } else {
                self.native_joins_flush(lp, false, id)
            }
        } else if self.native_joins_flush(lp, false, id) {
            self.native_item_spawn(lp, id, &item, count, position);
            true
        } else {
            false
        }
    }

    /// `Player.dropEquipment` for the player who died: unless keep_inventory
    /// is on, `destroyVanishingCursedItems`, then `Inventory.dropAll` from
    /// `at` (the eyes less 0.3): slots 0..36, armor feet to head (36..39),
    /// the off hand (40), each thrown in a random direction. The mods hear
    /// the drops (`native_living_drops`) before they join the level.
    pub fn drop_inventory(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
        dying: &creatures::DyingDrops<'_>,
    ) {
        let mut stacks: Vec<ItemStack> = Vec::new();
        if !self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::KEEP_INVENTORY)
        {
            stacks.extend(lp.common.pl.inventory.iter_mut().filter_map(Option::take));
            stacks.extend(lp.common.pl.armor.iter_mut().rev().filter_map(Option::take));
            stacks.extend(lp.common.pl.offhand.take());
            stacks.extend(lp.common.pl.equipment.take_all());
            stacks.retain(|s| s.enchantment_level("minecraft:vanishing_curse") == 0);
            self.apply_equipment(lp);
        }
        let stacks = stacks.into_iter().map(|stack| (stack, at, 0)).collect();
        let mut random = random_source::entity();
        self.drop_death_items(lp, dying, stacks, 40, |_game, lp| {
            Some(sunrise_sim::entities::drop_motion(
                &mut random,
                lp.common.pl.yaw,
                lp.common.pl.pitch,
                true,
            ))
        });
    }

    /// Item entity `i` leaves the level (`Entity.discard`); mods hear it.
    pub fn remove_dropped(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) -> ItemEntity {
        let e = lp.common.lv.entities.dropped.remove(i);
        crate::game::record_departure!(
            lp.common.lv.dim(),
            e.core.id,
            "minecraft:item",
            Some("discarded")
        );
        self.native_entity_left(lp, e.core.id);
        e
    }

    /// Experience orb `i` leaves the level (`Entity.discard`); mods hear it.
    pub(in crate::game) fn remove_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) -> ExperienceOrb {
        let o = lp.common.lv.entities.orbs.remove(i);
        crate::game::record_departure!(
            lp.common.lv.dim(),
            o.core.id,
            "minecraft:experience_orb",
            Some("discarded")
        );
        self.native_entity_left(lp, o.core.id);
        o
    }

    /// The item entity `spawn_item` just added, unless a native mod kept it
    /// out of the level (`native_entity_join_level`).
    pub(in crate::game) fn just_spawned_item<'a>(
        &mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
    ) -> Option<&'a mut ItemEntity> {
        let id = self.server.next_entity;
        lp.common
            .lv
            .entities
            .dropped
            .last_mut()
            .filter(|d| d.core.id == id)
    }

    /// `new ItemEntity(level, x, y, z, stack, dx, dy, dz)`.
    pub fn spawn_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        stack: ItemStack,
        position: [f64; 3],
        velocity: [f64; 3],
        pickup_delay: i32,
    ) {
        self.add_item_entity(lp, stack, position, Some(velocity), pickup_delay);
    }

    /// `new ItemEntity(level, x, y, z, stack)`: the item leaves with its own
    /// random's motion, which this returns.
    pub fn spawn_item_own(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        stack: ItemStack,
        position: [f64; 3],
        pickup_delay: i32,
    ) -> [f64; 3] {
        self.add_item_entity(lp, stack, position, None, pickup_delay)
    }

    /// The dispenser constructs default motion before replacing it with the throw.
    pub(in crate::game) fn spawn_item_thrown(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        stack: ItemStack,
        position: [f64; 3],
        velocity: [f64; 3],
    ) {
        let random = sunrise_gameplay_common::game::spill_common::prepare_item_random(None);
        self.add_item_entity_prepared(lp, stack, position, Some(velocity), 0, Some(random));
    }

    pub fn add_item_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        stack: ItemStack,
        position: [f64; 3],
        velocity: Option<[f64; 3]>,
        pickup_delay: i32,
    ) -> [f64; 3] {
        self.add_item_entity_prepared(lp, stack, position, velocity, pickup_delay, None)
    }

    /// Block.popResource
    pub(in crate::game) fn pop_resource(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: [i32; 3],
        stack: ItemStack,
    ) {
        let block_drops = self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::BLOCK_DROPS);
        if let Some(at) = sunrise_gameplay_common::game::spill_common::admitted_pop_position(
            &mut lp.common.lv.world.random,
            pos,
            block_drops,
        ) {
            self.spawn_item_own(lp, stack, at, 10);
        }
    }

    /// `Containers.dropItemStack`: a crafting remainder leaves from inside the
    /// block, split by the level random, and can be picked up at once. Unlike
    /// `Block.popResource` it has no `block_drops` test.
    pub(in crate::game::server_side) fn drop_item_stack_containers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: [i32; 3],
        stack: ItemStack,
    ) {
        let count = stack.count;
        let at = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
        for piece in sunrise_world::level::removal::drop_item_stack_at(
            &mut lp.common.lv.world.random,
            at,
            count,
        ) {
            self.spawn_item_thrown(
                lp,
                ItemStack {
                    count: piece.count,
                    ..stack.clone()
                },
                piece.pos,
                piece.motion,
            );
        }
    }

    /// `Block.popResourceFromFace`: the loot leaves the clicked face with the
    /// face's own motion instead of the item's random one.
    pub(in crate::game::server_side) fn pop_resource_from_face(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: [i32; 3],
        face: [i32; 3],
        stack: ItemStack,
    ) {
        let (p, v) = sunrise_gameplay_common::game::spill_common::pop_position_from_face(
            &mut lp.common.lv.world.random,
            pos,
            face,
        );
        // The private overload checks the gamerule after the offsets are drawn.
        if !self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::BLOCK_DROPS)
        {
            return;
        }
        self.spawn_item(lp, stack, p, v, 10);
    }

    /// Player.drop: thrown from the eyes along the view direction. True when
    /// the selected stack's `on_dropped_by_player` Part kept it in the slot
    /// (`ServerPlayer.drop(boolean)`, as NeoForge asks it).
    pub fn drop_held_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        all: bool,
    ) -> bool {
        if self.common.eye_position(&lp.common).is_none() {
            return false;
        }
        let spectator = self.common.spectator(&lp.common);
        if !spectator && self.native_dropped_by_player_event(lp, all) {
            return true;
        }
        let Some(thrown) = sunrise_items::items::take_held_drop(
            &mut lp.common.pl.inventory[lp.common.pl.selected],
            all,
            spectator,
        ) else {
            return false;
        };
        self.player_drop(lp, thrown);
        false
    }

    /// A guest's drop key. A drop the held item's Part refused sends the
    /// inventory back, undoing the removal the client predicted.
    pub fn guest_drop_held(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        gi: usize,
        conn: u32,
        all: bool,
    ) {
        let kept = self.as_player(lp, conn, |g, lp| g.drop_held_item(lp, all)) == Some(true);
        if let Some(host) = self.server.lan.as_mut() {
            let mut players = crate::game::server_side::players::ServerPlayers::new(
                &mut self.server.players,
                &mut lp.common.pl,
                &mut lp.pl,
            );
            if kept {
                host.hub.send_inventory(gi, &mut players);
            } else {
                let player = host.hub.guests[gi].player;
                let view = sunrise_sim::lan::PlayerRecords::view(&players, player)
                    .expect("a listed guest row has a reachable player record");
                host.hub.guests.update(gi, |g| g.told_selected(view));
            }
        }
    }

    /// `Player.createItemStackToDrop`: an item entity thrown from the eyes
    /// along the view direction. `thrown_from_hand` (`drop(stack, true)`, the
    /// drop key) names the player as the thrower; `drop(stack, false)`, for
    /// what no longer fits in the inventory, does not.
    pub fn throw_from_eyes(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        thrown: ItemStack,
        eye: [f64; 3],
        randomly: bool,
        thrown_from_hand: bool,
    ) -> Option<u32> {
        let v = self.player_drop_motion(lp, randomly);
        let at = [eye[0], eye[1] - f64::from(0.3f32), eye[2]];
        let uuid = thrown_from_hand.then(|| self.acting_player_uuid(lp));
        // Only `drop(.., false)` tosses ask `item_toss`: a death's scatter (`randomly`) does not.
        let id = if randomly {
            self.spawn_item(lp, thrown, at, v, 40);
            self.server.next_entity
        } else {
            self.toss_item(lp, thrown, at, v, uuid)?
        };
        let item = lp
            .common
            .lv
            .entities
            .dropped
            .iter_mut()
            .rev()
            .find(|d| d.core.id == id)?;
        item.thrower = uuid;
        Some(item.core.id)
    }

    /// `LivingEntity.createItemStackToDrop` draws the spread from the player's own random.
    pub(in crate::game) fn player_drop_motion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        randomly: bool,
    ) -> [f64; 3] {
        match lp.common.pl.player.as_mut() {
            Some(player) => sunrise_sim::entities::drop_motion(
                &mut player.random,
                lp.common.pl.yaw,
                lp.common.pl.pitch,
                randomly,
            ),
            None => sunrise_sim::entities::drop_motion(
                &mut random_source::entity(),
                lp.common.pl.yaw,
                lp.common.pl.pitch,
                randomly,
            ),
        }
    }

    /// `FurnaceResultSlot.checkTakeAchievements`: the player took from the output of the
    /// furnace at `pos`, which pops the experience of what it made at them
    /// (`awardUsedRecipesAndPopExperience`) and forgets it.
    #[must_use = "the used recipes are awarded to the extracting player"]
    pub(in crate::game::server_side) fn award_furnace_recipes(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: (i32, i32, i32),
        at: [f64; 3],
    ) -> Vec<String> {
        let (used, recipes) = match lp.common.lv.world.block_entities.get_mut(&pos) {
            Some(BlockEntity::Furnace(f)) => {
                let recipes_table = match self.server.world_tables.0.as_ref() {
                    Some(tables) => &tables.recipes,
                    None => self.common.res.recipes(),
                };
                let used = f.recipe_experience(recipes_table);
                let mut recipes: Vec<String> = f.recipes_used.keys().cloned().collect();
                recipes.sort();
                f.recipes_used.clear();
                (used, recipes)
            }
            _ => return Vec::new(),
        };
        for (count, experience) in used {
            let xp = sunrise_level::containers::create_experience(
                count,
                experience,
                &mut lp.common.lv.world.random,
            );
            self.spawn_orbs(lp, at, xp);
        }
        recipes
    }
}

use sunrise_gameplay_common::game::collision_source::CollisionSourceGameExt1 as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt1 as _;

use sunrise_gameplay_common::game::entity_common::EntityCommonGameExt1 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::native_ticks::NativeTicksGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

#[cfg(test)]
thread_local! {
    static GIVE_ITEMS_BACK_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_pass_scratch_clears_state_while_retaining_capacities() {
        struct ScratchOwner {
            scratch: ItemPassScratch,
        }
        let assert_clean_with_caps =
            |scratch: &ItemPassScratch, caps: (usize, usize, usize, usize, usize)| {
                assert!(scratch.pass.removed.is_empty());
                assert!(scratch.pass.cells_dirty);
                assert!(!scratch.pass.any_removed);
                assert!(scratch.pass.pending_left.is_empty());
                assert!(scratch.nearby.is_empty());
                assert!(scratch.bubble_tops.is_empty());
                assert!(scratch.destroyed.is_empty());
                assert_eq!(
                    (
                        scratch.pass.removed.capacity(),
                        scratch.pass.pending_left.capacity(),
                        scratch.nearby.capacity(),
                        scratch.bubble_tops.capacity(),
                        scratch.destroyed.capacity(),
                    ),
                    caps
                );
            };
        let dirty = |scratch: &mut ItemPassScratch| {
            scratch.reset(16);
            scratch.pass.any_removed = true;
            scratch.pass.cells_dirty = false;
            scratch.pass.pending_left.extend([1, 2, 3, 4]);
            scratch.nearby.push(sunrise_core::geometry::Aabb::new(
                Vec3::ZERO,
                Vec3::new(1.0, 1.0, 1.0),
            ));
            scratch
                .bubble_tops
                .push(sunrise_core::position::BlockPos::new(0, 64, 0));
            scratch
                .destroyed
                .push((ItemStack::new("minecraft:stone", 1), Vec3::ZERO));
        };

        let mut owner = ScratchOwner {
            scratch: ItemPassScratch::default(),
        };
        // Normal return through the production unwind wrapper warms capacities and clears state.
        let caps = ItemPassScratch::run_guarded(
            &mut owner,
            |o| &mut o.scratch,
            |_o, scratch| {
                dirty(scratch);
                (
                    scratch.pass.removed.capacity(),
                    scratch.pass.pending_left.capacity(),
                    scratch.nearby.capacity(),
                    scratch.bubble_tops.capacity(),
                    scratch.destroyed.capacity(),
                )
            },
        );
        assert!(caps.0 > 0 && caps.1 > 0 && caps.2 > 0 && caps.3 > 0 && caps.4 > 0);
        assert_clean_with_caps(&owner.scratch, caps);

        // Early return on an empty dropped list preserves capacities and leaves scratch clean.
        let early = ItemPassScratch::run_guarded(
            &mut owner,
            |o| &mut o.scratch,
            |_o, scratch| {
                scratch.reset(0);
                if scratch.pass.removed.is_empty() {
                    return 0usize;
                }
                scratch.pass.removed.len()
            },
        );
        assert_eq!(early, 0);
        assert_clean_with_caps(&owner.scratch, caps);

        // Panic/unwind clears dirty state, restores scratch to owner, and resumes the panic.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ItemPassScratch::run_guarded(
                &mut owner,
                |o| &mut o.scratch,
                |_o, scratch| {
                    dirty(scratch);
                    panic!("intentional item pass unwind");
                },
            );
        }));
        assert!(unwound.is_err());
        assert_clean_with_caps(&owner.scratch, caps);

        // Steady-state post-unwind reuse allocates nothing under the live allocator.
        let stack = ItemStack::new("minecraft:stone", 1);
        let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
            ItemPassScratch::run_guarded(
                &mut owner,
                |o| &mut o.scratch,
                |_o, scratch| {
                    scratch.reset(16);
                    scratch.pass.any_removed = true;
                    scratch.pass.cells_dirty = false;
                    scratch.pass.pending_left.extend([1, 2, 3, 4]);
                    scratch.nearby.push(sunrise_core::geometry::Aabb::new(
                        Vec3::ZERO,
                        Vec3::new(1.0, 1.0, 1.0),
                    ));
                    scratch
                        .bubble_tops
                        .push(sunrise_core::position::BlockPos::new(0, 64, 0));
                    scratch.destroyed.push((stack, Vec3::ZERO));
                },
            );
        });
        assert_eq!(allocs, 0);
        assert_clean_with_caps(&owner.scratch, caps);
    }

    #[test]
    #[ignore = "daily"]
    fn item_update_hook_skips_pre_give_items_back_for_unhooked_items() {
        use crate::game::native_entity_refs::tests::{
            fixture_root, prepare_entity_ticking_neighborhood, run_fresh_cases, with_game_at,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        };

        if run_fresh_cases(
            "game::server_side::item_entities::tests::item_update_hook_skips_pre_give_items_back_for_unhooked_items",
            "SUNRISE_ITEM_UPDATE_HOT_PATH_CHILD",
            &["all"],
        ) {
            return;
        }

        const CUSTOM_ITEM: &str = "example:orb";

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Phase {
            Pre,
            Update,
            Post,
        }

        type EventLog = Arc<Mutex<Vec<(Phase, String, u32)>>>;

        fn read_item_id(host: &mut dyn mod_api::ServerHost, entity_id: u32) -> String {
            let entity = host.entity(entity_id).expect("resident dropped item");
            let item = host.item_entity(entity).expect("dropped item handle");
            let key = item
                .with_stack(host, |stack| stack.item())
                .expect("dropped item stack");
            mod_api::__private::item_key_id(key)
                .expect("resolved item key")
                .to_owned()
        }

        struct CustomItemUpdate {
            calls: Arc<AtomicUsize>,
            record_log: Arc<AtomicBool>,
            log: EventLog,
        }
        #[mod_api::sunrise_part]
        impl mod_api::ItemPart for CustomItemUpdate {
            fn on_entity_item_update(
                &self,
                event: &mut mod_api::OnEntityItemUpdateEvent<'_>,
            ) -> mod_api::Flow {
                self.calls.fetch_add(1, Ordering::Relaxed);
                if self.record_log.load(Ordering::Relaxed) {
                    let (entity_id, item_id) = event
                        .subject
                        .with_view(|view| {
                            let entity_id = view.entity().id();
                            let key = view
                                .with_stack(|stack| stack.item())
                                .expect("dropped item stack");
                            let item_id = mod_api::__private::item_key_id(key)
                                .expect("resolved item key")
                                .to_owned();
                            (entity_id, item_id)
                        })
                        .expect("live resident item entity");
                    self.log
                        .lock()
                        .unwrap()
                        .push((Phase::Update, item_id, entity_id));
                }
                mod_api::Flow::Continue
            }
        }

        struct PostOnlyMod(Arc<AtomicUsize>);
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for PostOnlyMod {
            fn items(&self, _: &mod_api::RegistrationContext, event: &mut mod_api::ItemsEvent<'_>) {
                event
                    .register(mod_api::Item::new(CUSTOM_ITEM, "minecraft:emerald"))
                    .unwrap();
            }
            fn entity_tick_post(
                &self,
                _: mod_api::HostSide<'_>,
                _: &mut mod_api::EntityTickPostEvent<'_>,
            ) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        struct PostAndUpdateMod {
            post: Arc<AtomicUsize>,
            update: Arc<AtomicUsize>,
            record_log: Arc<AtomicBool>,
            log: EventLog,
        }
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for PostAndUpdateMod {
            fn items(&self, _: &mod_api::RegistrationContext, event: &mut mod_api::ItemsEvent<'_>) {
                event
                    .register(mod_api::Item::new(CUSTOM_ITEM, "minecraft:emerald"))
                    .unwrap();
            }
            fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
                let orb = r.item_key(CUSTOM_ITEM);
                r.item_part(
                    orb,
                    CustomItemUpdate {
                        calls: self.update.clone(),
                        record_log: self.record_log.clone(),
                        log: self.log.clone(),
                    },
                );
            }
            fn entity_tick_post(
                &self,
                side: mod_api::HostSide<'_>,
                event: &mut mod_api::EntityTickPostEvent<'_>,
            ) {
                self.post.fetch_add(1, Ordering::Relaxed);
                if self.record_log.load(Ordering::Relaxed)
                    && let mod_api::HostSide::Server(host) = side
                {
                    let item_id = read_item_id(host, event.entity);
                    self.log
                        .lock()
                        .unwrap()
                        .push((Phase::Post, item_id, event.entity));
                }
            }
        }

        struct PrePostAndUpdateMod {
            pre: Arc<AtomicUsize>,
            post: Arc<AtomicUsize>,
            update: Arc<AtomicUsize>,
            replace_target: Arc<AtomicU32>,
            record_log: Arc<AtomicBool>,
            log: EventLog,
        }
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for PrePostAndUpdateMod {
            fn items(&self, _: &mod_api::RegistrationContext, event: &mut mod_api::ItemsEvent<'_>) {
                event
                    .register(mod_api::Item::new(CUSTOM_ITEM, "minecraft:emerald"))
                    .unwrap();
            }
            fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
                let orb = r.item_key(CUSTOM_ITEM);
                r.item_part(
                    orb,
                    CustomItemUpdate {
                        calls: self.update.clone(),
                        record_log: self.record_log.clone(),
                        log: self.log.clone(),
                    },
                );
            }
            fn entity_tick_pre(
                &self,
                side: mod_api::HostSide<'_>,
                event: &mut mod_api::EntityTickPreEvent<'_>,
            ) -> mod_api::Flow {
                self.pre.fetch_add(1, Ordering::Relaxed);
                if let mod_api::HostSide::Server(host) = side {
                    if self.record_log.load(Ordering::Relaxed) {
                        let item_id = read_item_id(host, event.entity);
                        self.log
                            .lock()
                            .unwrap()
                            .push((Phase::Pre, item_id, event.entity));
                    }
                    if event.entity == self.replace_target.load(Ordering::Relaxed) {
                        let entity = host.entity(event.entity).expect("resident dropped item");
                        let item = host.item_entity(entity).expect("dropped item handle");
                        let orb_key = mod_api::__private::item_key(CUSTOM_ITEM)
                            .expect("resolved custom item key");
                        assert_eq!(
                            item.set_stack(host, Some(mod_api::ItemStack::of(orb_key))),
                            Ok(true)
                        );
                    }
                }
                mod_api::Flow::Continue
            }
            fn entity_tick_post(
                &self,
                side: mod_api::HostSide<'_>,
                event: &mut mod_api::EntityTickPostEvent<'_>,
            ) {
                self.post.fetch_add(1, Ordering::Relaxed);
                if self.record_log.load(Ordering::Relaxed)
                    && let mod_api::HostSide::Server(host) = side
                {
                    let item_id = read_item_id(host, event.entity);
                    self.log
                        .lock()
                        .unwrap()
                        .push((Phase::Post, item_id, event.entity));
                }
            }
        }

        let seed_floor_and_items = |game: &mut crate::game::ServerGame<'_>,
                                    lp: &mut crate::game::server_side::ServerTurn,
                                    stones: usize,
                                    with_custom: bool|
         -> Vec<(String, u32)> {
            let stone = game
                .common
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            for x in 0..16 {
                for z in 0..16 {
                    lp.common.lv.world.set(x, 63, z, stone).unwrap();
                }
            }
            lp.common.lv.entities.dropped.clear();
            let mut spawned = Vec::with_capacity(stones + usize::from(with_custom));
            let split = stones / 2;
            for n in 0..stones {
                if with_custom && n == split {
                    game.spawn_item(
                        lp,
                        ItemStack::new(CUSTOM_ITEM, 1),
                        [14.5, 64.0, 14.5],
                        [0.0; 3],
                        20,
                    );
                    let id = lp.common.lv.entities.dropped.last().unwrap().core.id;
                    spawned.push((CUSTOM_ITEM.to_owned(), id));
                }
                let x = f64::from((n % 4) as i32 * 3) + 1.5;
                let z = f64::from((n / 4) as i32 * 3) + 1.5;
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:stone", 1),
                    [x, 64.0, z],
                    [0.0; 3],
                    20,
                );
                let id = lp.common.lv.entities.dropped.last().unwrap().core.id;
                spawned.push(("minecraft:stone".to_owned(), id));
            }
            game.server.ticked_entities_through = game.server.next_entity;
            spawned
        };

        let with_custom_resident_game =
            |prepared: &std::path::Path, test: &mut dyn FnMut(&mut crate::game::ServerGame<'_>)| {
                with_game_at(prepared.to_path_buf(), |game| {
                    game.with_turn(|game, lp| {
                        prepare_entity_ticking_neighborhood(
                            game,
                            lp,
                            sunrise_core::position::ChunkPos::new(0, 0),
                        );
                    });
                    test(game);
                });
            };

        // Baseline: Post-only mod on stones-only and mixed custom-item scenes.
        let post_only_calls = Arc::new(AtomicUsize::new(0));
        let post_only_mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "example",
            Box::new(PostOnlyMod(post_only_calls.clone())),
        )]
        .into();
        let (content, baseline_stones, baseline_mixed) =
            mod_platform::testing::with_mods(post_only_mods.clone(), || {
                sunrise_gameplay_common::game::api_values::install_parts(&post_only_mods).unwrap();
                let content = sunrise_gameplay_common::game::mods::content_root(
                    &fixture_root(),
                    &Default::default(),
                )
                .unwrap();
                let mut stones = (0, 0);
                let mut mixed = (0, 0);
                with_custom_resident_game(content.prepared(), &mut |game| {
                    game.with_turn(|game, lp| {
                        assert!(game.res.items().items.contains_key(CUSTOM_ITEM));
                        seed_floor_and_items(game, lp, 16, false);
                        game.tick_items(lp);
                        game.tick_items(lp);
                        post_only_calls.store(0, Ordering::Relaxed);
                        GIVE_ITEMS_BACK_CALLS.set(0);
                        let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
                            game.tick_items(lp);
                        });
                        assert_eq!(post_only_calls.load(Ordering::Relaxed), 16);
                        stones = (GIVE_ITEMS_BACK_CALLS.get(), allocs);

                        seed_floor_and_items(game, lp, 16, true);
                        game.tick_items(lp);
                        game.tick_items(lp);
                        post_only_calls.store(0, Ordering::Relaxed);
                        GIVE_ITEMS_BACK_CALLS.set(0);
                        let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
                            game.tick_items(lp);
                        });
                        assert_eq!(post_only_calls.load(Ordering::Relaxed), 17);
                        mixed = (GIVE_ITEMS_BACK_CALLS.get(), allocs);
                    });
                });
                (content, stones, mixed)
            });
        assert_eq!(baseline_stones.0, 16);
        assert_eq!(baseline_mixed.0, 17);

        // Post + OnEntityItemUpdate for example:orb: vanilla drops skip Pre hand-back with ordered callbacks and steady-state alloc parity.
        let post_calls = Arc::new(AtomicUsize::new(0));
        let update_calls = Arc::new(AtomicUsize::new(0));
        let record_log = Arc::new(AtomicBool::new(false));
        let event_log: EventLog = Arc::new(Mutex::new(Vec::new()));
        let hooked_mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "example",
            Box::new(PostAndUpdateMod {
                post: post_calls.clone(),
                update: update_calls.clone(),
                record_log: record_log.clone(),
                log: event_log.clone(),
            }),
        )]
        .into();
        mod_platform::testing::with_mods(hooked_mods.clone(), || {
            sunrise_gameplay_common::game::api_values::install_parts(&hooked_mods).unwrap();
            with_custom_resident_game(content.prepared(), &mut |game| {
                game.with_turn(|game, lp| {
                    record_log.store(false, Ordering::Relaxed);
                    seed_floor_and_items(game, lp, 16, false);
                    game.tick_items(lp);
                    game.tick_items(lp);
                    post_calls.store(0, Ordering::Relaxed);
                    update_calls.store(0, Ordering::Relaxed);
                    GIVE_ITEMS_BACK_CALLS.set(0);
                    let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
                        game.tick_items(lp);
                    });
                    assert_eq!(update_calls.load(Ordering::Relaxed), 0);
                    assert_eq!(post_calls.load(Ordering::Relaxed), 16);
                    assert_eq!(GIVE_ITEMS_BACK_CALLS.get(), baseline_stones.0);
                    assert!(
                        allocs <= baseline_stones.1,
                        "expected no extra allocations on skipped vanilla items: {allocs} > {}",
                        baseline_stones.1
                    );

                    // Mixed fixture: only example:orb receives Update in exact subject order while stones skip update hand-back.
                    let spawned = seed_floor_and_items(game, lp, 16, true);
                    game.tick_items(lp);
                    event_log.lock().unwrap().clear();
                    record_log.store(true, Ordering::Relaxed);
                    post_calls.store(0, Ordering::Relaxed);
                    update_calls.store(0, Ordering::Relaxed);
                    GIVE_ITEMS_BACK_CALLS.set(0);
                    game.tick_items(lp);
                    let mut expected_mixed = Vec::with_capacity(18);
                    for (item_id, entity_id) in &spawned {
                        if item_id == CUSTOM_ITEM {
                            expected_mixed.push((Phase::Update, item_id.clone(), *entity_id));
                        }
                        expected_mixed.push((Phase::Post, item_id.clone(), *entity_id));
                    }
                    assert_eq!(*event_log.lock().unwrap(), expected_mixed);
                    assert_eq!(update_calls.load(Ordering::Relaxed), 1);
                    assert_eq!(post_calls.load(Ordering::Relaxed), 17);
                    assert_eq!(GIVE_ITEMS_BACK_CALLS.get(), 18);

                    // Mixed-scene steady-state hand-back and allocation check without callback logging noise.
                    record_log.store(false, Ordering::Relaxed);
                    game.tick_items(lp);
                    post_calls.store(0, Ordering::Relaxed);
                    update_calls.store(0, Ordering::Relaxed);
                    GIVE_ITEMS_BACK_CALLS.set(0);
                    let ((), mixed_allocs) = sunrise_threads::allocation_count::measure(|| {
                        game.tick_items(lp);
                    });
                    assert_eq!(update_calls.load(Ordering::Relaxed), 1);
                    assert_eq!(post_calls.load(Ordering::Relaxed), 17);
                    assert_eq!(GIVE_ITEMS_BACK_CALLS.get(), 18);
                    assert!(
                        mixed_allocs <= baseline_mixed.1,
                        "expected no extra steady-state allocations in mixed scene: {mixed_allocs} > {}",
                        baseline_mixed.1
                    );
                });
            });
        });

        // Pre callback replacing a vanilla stone stack with example:orb still triggers OnEntityItemUpdate for that drop.
        let pre_calls = Arc::new(AtomicUsize::new(0));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let update_calls = Arc::new(AtomicUsize::new(0));
        let replace_target = Arc::new(AtomicU32::new(0));
        let record_log = Arc::new(AtomicBool::new(false));
        let event_log: EventLog = Arc::new(Mutex::new(Vec::new()));
        let pre_mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "example",
            Box::new(PrePostAndUpdateMod {
                pre: pre_calls.clone(),
                post: post_calls.clone(),
                update: update_calls.clone(),
                replace_target: replace_target.clone(),
                record_log: record_log.clone(),
                log: event_log.clone(),
            }),
        )]
        .into();
        mod_platform::testing::with_mods(pre_mods.clone(), || {
            sunrise_gameplay_common::game::api_values::install_parts(&pre_mods).unwrap();
            with_custom_resident_game(content.prepared(), &mut |game| {
                game.with_turn(|game, lp| {
                    let spawned = seed_floor_and_items(game, lp, 2, true);
                    let stone_before = spawned[0].1;
                    let custom_orb = spawned[1].1;
                    let stone_replaced = spawned[2].1;
                    assert_eq!(spawned[0].0, "minecraft:stone");
                    assert_eq!(spawned[1].0, CUSTOM_ITEM);
                    assert_eq!(spawned[2].0, "minecraft:stone");

                    record_log.store(false, Ordering::Relaxed);
                    replace_target.store(0, Ordering::Relaxed);
                    game.tick_items(lp);

                    event_log.lock().unwrap().clear();
                    replace_target.store(stone_replaced, Ordering::Relaxed);
                    record_log.store(true, Ordering::Relaxed);
                    pre_calls.store(0, Ordering::Relaxed);
                    post_calls.store(0, Ordering::Relaxed);
                    update_calls.store(0, Ordering::Relaxed);
                    GIVE_ITEMS_BACK_CALLS.set(0);
                    game.tick_items(lp);

                    let expected_pre = vec![
                        (Phase::Pre, "minecraft:stone".to_owned(), stone_before),
                        (Phase::Post, "minecraft:stone".to_owned(), stone_before),
                        (Phase::Pre, CUSTOM_ITEM.to_owned(), custom_orb),
                        (Phase::Update, CUSTOM_ITEM.to_owned(), custom_orb),
                        (Phase::Post, CUSTOM_ITEM.to_owned(), custom_orb),
                        (Phase::Pre, "minecraft:stone".to_owned(), stone_replaced),
                        (Phase::Update, CUSTOM_ITEM.to_owned(), stone_replaced),
                        (Phase::Post, CUSTOM_ITEM.to_owned(), stone_replaced),
                    ];
                    assert_eq!(*event_log.lock().unwrap(), expected_pre);
                    assert_eq!(pre_calls.load(Ordering::Relaxed), 3);
                    assert_eq!(update_calls.load(Ordering::Relaxed), 2);
                    assert_eq!(post_calls.load(Ordering::Relaxed), 3);
                    assert_eq!(GIVE_ITEMS_BACK_CALLS.get(), 6);
                    assert_eq!(
                        &*lp.common
                            .lv
                            .entities
                            .dropped
                            .iter()
                            .find(|d| d.core.id == stone_replaced)
                            .unwrap()
                            .stack
                            .item,
                        CUSTOM_ITEM
                    );
                });
            });
        });
    }
}
