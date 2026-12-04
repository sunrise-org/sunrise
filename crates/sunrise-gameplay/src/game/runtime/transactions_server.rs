//! Server-side transaction close: nested merge, commit in place, physical restore, and journal handlers.
use super::{BlockEntity, lan_menu_data::MountClickWindow};
use crate::game::server_side::levels::{LevelGone, LevelId, PhysicalLevel, Switch};
use crate::game::server_side::players::{PlayerRecord, ServerPlayers, turn_view};
use mod_api::TransactionLifecycle;
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, atomic::Ordering};
use sunrise_core::fast_hash::{FxBuild, FxHashMap};
use sunrise_core::position::BlockPos;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_gameplay_common::game::transactions::{
    After, AfterAt, BlockReplay, BlockStep, ClosingPhase, DeferredEffect, Frame, JournaledPlayer,
    Kept, KeptAttachments, KeptBlock, KeptClick, KeptEnergy, KeptEquipment, KeptMenus,
    KeptMobEffects, KeptMobHealth, KeptPlayer, KeptPlayerHealth, KeptSlot, LevelJournal, LevelKey,
    MenuDataJournal, PlayerBodyKey, PlayerStorageHome, Pos, QuickMoveNotice, RemovedRow,
    StorageSettlement, Tagged, entities, entities::TellState,
};
use sunrise_items::items::ItemStack;
use sunrise_level::{
    block_entities::BlockEntityIdentity, chunk::ConnectionCell, fast_hash::FxHashSet, world::World,
};
use sunrise_mod_runtime::attachments::Holder;
use sunrise_sim::{
    join_seq::{JoinSeq, Joined as _},
    lan::{PlayerPartsRef, PlayerRecords as _},
    mobs::Mob,
};
use sunrise_world::registry::BlockStateId;

/// What a transaction keeps of a player's items.
fn kept_player(view: PlayerPartsRef<'_>) -> KeptPlayer {
    KeptPlayer {
        inventory: view.items.inventory.to_vec(),
        armor: view.items.armor.clone(),
        offhand: view.items.offhand.clone(),
        equipment: view.items.equipment.clone(),
        carried: view.items.carried.clone(),
    }
}

/// Takes the commits it pushed, and any a listener's left, off the stack when it ends, however it ends.
struct Telling<'a, 'g> {
    game: &'a mut crate::game::ServerGame<'g>,
    from: usize,
}

impl Drop for Telling<'_, '_> {
    fn drop(&mut self) {
        self.game.transactions.committing.truncate(self.from);
    }
}

/// One level's share of a root commit: what finalizing settled and what publication has already done.
struct LevelRun {
    key: LevelKey,
    blocks: indexmap::IndexMap<Pos, KeptBlock, FxBuild>,
    now: FxHashMap<Pos, BlockStateId>,
    absent: FxHashSet<Pos>,
    detached: FxHashMap<Pos, RemovedRow>,
    clean_groups: Vec<(Pos, ConnectionCell)>,
    cells: HashSet<Pos>,
    told: HashSet<Result<Pos, Pos>>,
    told_silent: FxHashSet<Pos>,
    told_holders: FxHashSet<(BlockEntityIdentity, bool)>,
    biome_columns: HashSet<(i32, i32)>,
}

impl LevelRun {
    fn new(key: LevelKey) -> Self {
        Self {
            key,
            blocks: Default::default(),
            now: Default::default(),
            absent: Default::default(),
            detached: Default::default(),
            clean_groups: Vec::new(),
            cells: HashSet::new(),
            told: HashSet::new(),
            told_silent: FxHashSet::default(),
            told_holders: FxHashSet::default(),
            biome_columns: HashSet::new(),
        }
    }
}

/// What an abort restores of one body, by its id in its level.
#[derive(Default)]
struct BodyRows {
    equipment: Option<KeptEquipment>,
    effects: Option<KeptMobEffects>,
    modifiers: Vec<sunrise_sim::mobs::finalize::EffectModifierUndo>,
    changes: Option<sunrise_sim::living_attributes::ModifierChanges>,
    slots: Option<sunrise_gameplay_common::game::transactions::KeptEntitySlots>,
    length: Option<usize>,
    health: Option<KeptMobHealth>,
}

/// What restoring one level's storage left for the steps after it.
struct Restored {
    key: LevelKey,
    reshaped: Vec<Pos>,
    gone: Vec<u32>,
    arrivals: HashSet<u32>,
    slot_resets: Vec<u32>,
}

fn has_body(level: &sunrise_gameplay_common::game::CommonLevel, id: u32) -> bool {
    let entities = &level.entities;
    entities.mobs.iter().any(|m| m.core.id == id)
        || entities.armor_stands.iter().any(|a| a.core.id == id)
        || entities.carts.iter().any(|c| c.core.id == id)
        || entities.boats.iter().any(|b| b.core.id == id)
}

fn apply_body_rows(
    level: &mut sunrise_gameplay_common::game::CommonLevel,
    died: &mut FxHashSet<u32>,
    catalog: &Arc<sunrise_world::attributes::entity::Catalog>,
    id: u32,
    rows: BodyRows,
) {
    if let Some(kept) = rows.equipment {
        match kept {
            KeptEquipment::Mob { slots, gear } => {
                if let Some(mob) =
                    (level.entities.mobs.iter_mut()).find(|m| m.core.id == id && !m.removed)
                {
                    mob.extra.equipment = *slots;
                    mob.extra.gear = gear;
                }
            }
            KeptEquipment::Stand(slots) => {
                if let Some(stand) =
                    (level.entities.armor_stands.iter_mut()).find(|a| a.core.id == id)
                {
                    stand.equipment = *slots;
                }
            }
        }
    }
    if let Some(kept) = rows.effects
        && let Some(mob) = level.entities.mobs.iter_mut().find(|m| m.core.id == id)
    {
        mob.extra.effects = kept.active;
        mob.extra.effect_chains = kept.chains;
        mob.extra.ambient_effects = kept.ambient;
        mob.extra.hidden_effects = kept.hidden;
        mob.effects_dirty = kept.dirty;
    }
    for undo in rows.modifiers {
        if let Some(mob) = level.entities.mobs.iter_mut().find(|m| m.core.id == id) {
            undo.restore(mob);
        }
    }
    if let Some(changes) = rows.changes
        && let Some(mob) = (level.entities.mobs.iter_mut()).find(|m| m.core.id == id && !m.removed)
    {
        super::living_attributes::undo_mob_modifiers(catalog, mob, changes);
    }
    if let Some(kept) = rows.slots {
        crate::game::entity_server::raw_entity_slots_mut(level, id, |slots, loot| {
            for (slot, kept) in slots.iter_mut().zip(kept.slots) {
                *slot = kept;
            }
            *loot = kept.loot;
        });
    }
    if let Some(len) = rows.length
        && let Some(mob) = level.entities.mobs.iter_mut().find(|m| m.core.id == id)
    {
        mob.extra.items.truncate(len);
    }
    if let Some(kept) = rows.health
        && let Some(mob) = level.entities.mobs.iter_mut().find(|m| m.core.id == id)
    {
        mob.health = kept.health;
        mob.absorption = kept.absorption;
        mob.needs_sync = kept.needs_sync;
        mob.death_time = kept.death_time;
        mob.death_canceled = kept.death_canceled;
        if kept.processed {
            died.insert(id);
        } else {
            died.remove(&id);
        }
    }
}

fn restore_energy_only(world: &mut World, entries: &mut FxHashMap<Pos, KeptEnergy>) {
    if entries.is_empty() {
        return;
    }
    let key = crate::game::server_side::machines::native_energy::energy_nbt_key();
    for (pos, kept) in entries.drain() {
        if world.block_entities.generation(&pos) != kept.generation {
            continue;
        }
        if let Some(BlockEntity::Mod(m)) = world.block_entities.get_mut(&pos) {
            match kept.energy {
                Some(tag) => {
                    if let Some(slot) = m.nbt.get_mut(key) {
                        *slot = tag;
                    } else {
                        m.nbt.insert(key.clone(), tag);
                    }
                }
                None => {
                    m.nbt.remove(key);
                }
            }
        }
    }
}

fn reinstate(world: &mut World, pos: Pos, row: BlockEntity, generation: u64) {
    let entities = &mut world.block_entities;
    entities.remove(&pos);
    entities.insert(pos, row);
    entities.restore_generation(pos, generation);
    entities.reattach_retired(pos, generation);
}

impl crate::game::ServerGame<'_> {
    /// Abort any storage transactions left open above `depth`.
    pub fn abort_abandoned_transactions(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        depth: usize,
    ) {
        while self.common.transactions.len() > depth {
            let _ = self.close_storage_transaction(lp, false);
        }
    }

    /// Runs `f` with the level `key` names in place, or not at all when that storage lifetime is gone or closed.
    pub(in crate::game) fn in_level_key<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: LevelKey,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        if self.server.levels.0.level_instance(&lp.common.lv, key.dim) != Some(key.instance) {
            return None;
        }
        if lp.common.lv.instance_id() == key.instance {
            return Some(f(self, lp));
        }
        let id = LevelId::loaded(lp, self, key.dim)?;
        match self.in_level(lp, id, f) {
            Switch::Here(value) | Switch::Back(value) => Some(value),
            Switch::Gone(LevelGone { value, .. }) => Some(value),
            Switch::NotEntered(_) => None,
        }
    }

    /// `in_level_key`, except that `f` runs in the caller's level when `key` cannot be entered.
    pub(in crate::game) fn in_level_or_here<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: LevelKey,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> R {
        let mut f = Some(f);
        let ran = self.in_level_key(lp, key, |game, lp| (f.take().expect("runs once"))(game, lp));
        match ran {
            Some(value) => value,
            None => (f.take().expect("a level not entered ran nothing"))(self, lp),
        }
    }

    /// Closes the innermost transaction: commit merges outward or settles at the root, abort restores every storage.
    pub(in crate::game) fn server_tx_close_storage_transaction(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        commit: bool,
    ) -> Option<StorageSettlement> {
        let mut frame = self.common.transactions.frames.pop()?;
        let refused = commit
            && frame.packets.is_some()
            && sunrise_sim::lan::conn::transaction_packets::Scope::refused();
        let commit = commit && !refused;
        let owned = frame.owned_scratch.take().and_then(|id| {
            frame.scratch_kept.remove(&id);
            self.common.transactions.scratch.remove(&id)
        });
        self.common
            .transactions
            .attachment_query_scopes
            .leave(frame.parent_attachment_query_scope);
        let closing = if self.common.transactions.is_empty() {
            TransactionLifecycle::RootClosing
        } else {
            TransactionLifecycle::Closing
        };
        let outer = self.common.transactions.closing.replace(closing);
        let guard = ClosingPhase::new(self, outer);
        #[cfg(any(test, feature = "test-support"))]
        guard
            .game
            .trace_storage_attempt(if commit { "commit" } else { "abort" }.into());
        guard.game.close_frame(lp, frame, commit);
        if commit && guard.game.common.transactions.is_empty() {
            fn coordinator<'a>(
                at: &'a mut crate::game::server_side::ServerAt<'_, '_>,
            ) -> &'a mut mod_api::__private::SnapshotJournalCoordinator {
                &mut at.g.common.transactions.snapshot_journals
            }
            mod_api::__private::drain_root_commits(
                &mut crate::game::server_side::ServerAt {
                    g: &mut *guard.game,
                    lp: &mut *lp,
                },
                coordinator,
            );
        }
        Some(if commit {
            StorageSettlement::Committed(owned)
        } else if refused {
            StorageSettlement::Refused
        } else {
            StorageSettlement::Aborted
        })
    }

    /// What closing `frame` does, with the closing phase already set and the frame off the stack.
    fn close_frame(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut frame: Box<Frame>,
        commit: bool,
    ) {
        if let Some(scope) = frame.packets.take()
            && commit
            && let Some(packets) = scope.finish()
        {
            frame.captured_packets.push(packets);
        }
        let root = self.common.transactions.is_empty();
        if frame.is_lightweight() {
            if commit {
                self.common
                    .transactions
                    .close_retained_originals(frame.frame, true);
                if let Some(outer) = self.common.transactions.last_mut() {
                    outer.levels.merge_child(&mut frame.levels);
                    outer.armed_caches.append(&mut frame.armed_caches);
                } else {
                    for journal in frame.levels.iter_mut() {
                        let key = journal.key;
                        if let Some(PhysicalLevel { level, .. }) =
                            self.server.levels.0.physical_level(lp, key)
                        {
                            for (pos, _) in journal.energy_only.drain() {
                                level.world.modified.insert((pos.0 >> 4, pos.2 >> 4));
                            }
                        }
                    }
                    let keys: Vec<LevelKey> = frame.levels.iter().map(|j| j.key).collect();
                    self.retire_levels(lp, &keys);
                }
                frame.armed_caches.clear();
                self.common.transactions.recycle_frame(frame);
                return;
            }
            if JoinSeq::upcoming() == frame.lifetimes_mark
                && self.common.potions.thrown.len() == frame.potions_mark
            {
                self.common
                    .transactions
                    .close_retained_originals(frame.frame, false);
                for journal in frame.levels.iter_mut() {
                    let key = journal.key;
                    if let Some(PhysicalLevel { level, .. }) =
                        self.server.levels.0.physical_level(lp, key)
                    {
                        restore_energy_only(&mut level.world, &mut journal.energy_only);
                    }
                }
                self.expire_armed_caches(&mut frame.armed_caches);
                if root {
                    let keys: Vec<LevelKey> = frame.levels.iter().map(|j| j.key).collect();
                    self.retire_levels(lp, &keys);
                }
                frame.levels.recycle_all();
                self.common.transactions.recycle_frame(frame);
                return;
            }
        }
        let mut frame = frame;
        self.common
            .transactions
            .close_retained_originals(frame.frame, commit);
        let mut merchant_corrections = std::mem::take(&mut frame.trades.refused_clicks);
        if !commit {
            merchant_corrections.append(&mut frame.trades.correct_on_abort);
        }
        let mount_replies = std::mem::take(&mut frame.mount_replies);
        let departed = std::mem::take(&mut frame.departed);
        let snapshot_journals = std::mem::take(&mut frame.snapshot_journals);
        let snapshot_panic = match (commit, root) {
            (true, false) => {
                self.merge_into_outer(*frame);
                if let Some(outer) = self.common.transactions.last_mut() {
                    outer.snapshot_journals.merge_child(snapshot_journals);
                }
                None
            }
            (true, true) => {
                self.server_root_commit(lp, frame);
                self.common
                    .transactions
                    .snapshot_journals
                    .enqueue_root_commit(snapshot_journals);
                None
            }
            (false, _) => self.server_roll_back(lp, frame, root, snapshot_journals),
        };
        self.common.close_departures(departed);
        if let Some(outer) = self.common.transactions.last_mut() {
            outer.trades.refused_clicks.extend(merchant_corrections);
        } else {
            for (conn, window) in merchant_corrections {
                self.resend_merchant_take(lp, conn, window);
            }
        }
        self.settle_mount_replies(lp, mount_replies);
        mod_api::__private::resume_settlement_panic(snapshot_panic);
    }

    /// A nested commit: every first image of the child stays older than the parent's later ones, so the parent keeps its own.
    fn merge_into_outer(&mut self, mut child: Frame) {
        let transactions = &mut self.common.transactions;
        let Some(outer) = transactions.frames.last_mut() else {
            return;
        };
        outer.levels.merge_child(&mut child.levels);
        for (id, kept) in child.scratch_kept {
            if transactions.scratch.contains_key(&id) {
                outer.scratch_kept.entry(id).or_insert(kept);
            }
        }
        outer.actions.merge(child.actions);
        outer.trades.merge(child.trades);
        if outer.rand_sequences.is_none() {
            outer.rand_sequences = child.rand_sequences;
        }
        for (owner, kept) in child.players {
            outer.players.entry(owner).or_insert(kept);
        }
        for (body, kept) in child.player_health {
            outer.player_health.entry(body).or_insert(kept);
        }
        for (body, kept) in child.player_attachments {
            outer.player_attachments.entry(body).or_insert(kept);
        }
        if outer.board.is_none() {
            outer.board = child.board;
        }
        for (key, kept) in child.stations {
            outer.stations.entry(key).or_insert(kept);
        }
        for (owner, kept) in child.ender_items {
            outer.ender_items.entry(owner).or_insert(kept);
        }
        for (owner, kept) in child.player_extra {
            outer.player_extra.entry(owner).or_insert(kept);
        }
        for (owner, kept) in child.player_books {
            outer.player_books.entry(owner).or_insert(kept);
        }
        for (conn, kept) in child.menus {
            outer.menus.entry(conn).or_insert(kept);
        }
        for (generation, kept) in child.menu_clicks {
            outer.menu_clicks.entry(generation).or_insert(kept);
        }
        for (window, kept) in child.mount_drags {
            outer.mount_drags.entry(window).or_insert(kept);
        }
        for (generation, kept) in child.native_menu_slots {
            outer.native_menu_slots.entry(generation).or_insert(kept);
        }
        outer.menu_data.extend(child.menu_data);
        outer.captured_packets.extend(child.captured_packets);
        for (id, kept) in child.travelled {
            outer.travelled.entry(id).or_insert(kept);
        }
        for (id, arrived) in child.travelled_ids {
            outer.travelled_ids.entry(id).or_insert(arrived);
        }
        for (id, slot) in child.in_flight {
            outer.in_flight.entry(id).or_insert(slot);
        }
        outer.save_gate = outer.save_gate.take().or(child.save_gate);
        outer.new_maps.append(&mut child.new_maps);
        outer.after.append(&mut child.after);
        outer.armed_caches.append(&mut child.armed_caches);
    }

    /// Capability caches armed inside an aborted frame must not answer from its tentative state again.
    fn expire_armed_caches(&mut self, armed: &mut Vec<Arc<std::sync::atomic::AtomicBool>>) {
        for flag in armed.drain(..) {
            flag.store(false, Ordering::Release);
        }
        let transactions = &mut self.common.transactions;
        transactions.abort_epoch = transactions.abort_epoch.wrapping_add(1);
    }

    /// Publishes the retired attachment maps of each level nothing references any more, held ones included.
    fn retire_levels(&mut self, lp: &mut crate::game::server_side::ServerTurn, keys: &[LevelKey]) {
        let installed = LevelKey::of(&lp.common.lv);
        let held = self.common.transactions.held.clone();
        let all = keys.iter().copied().chain(held);
        for key in all.chain(std::iter::once(installed)) {
            self.retire_level(lp, key);
        }
    }

    fn retire_level(&mut self, lp: &mut crate::game::server_side::ServerTurn, key: LevelKey) {
        let transactions = &mut self.common.transactions;
        if transactions.committing_in(key).is_some()
            || transactions
                .open_frames()
                .any(|frame| frame.levels.get(key).is_some())
        {
            return;
        }
        transactions.release_hold(key);
        if let Some(PhysicalLevel { level, .. }) = self.server.levels.0.physical_level(lp, key) {
            level.world.block_entities.publish_retirement();
        }
    }

    /// An unseeded pot loot table may draw from either the level or a named stream.
    pub(in crate::game) fn journal_block_loot_random(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        self.journal_level_random(lp);
        if let Some(frame) = self.common.transactions.last_mut() {
            frame
                .rand_sequences
                .get_or_insert_with(|| self.server.rand_sequences.clone());
        }
    }

    /// Keeps the block entity at `pos` as it is, with its attachments and a hopper's cooldown, if a transaction is open.
    pub(in crate::game) fn server_tx_journal_block_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: Pos,
    ) {
        self.common.transactions.writes = self.common.transactions.writes.wrapping_add(1);
        let key = LevelKey::of(&lp.common.lv);
        let Some(journal) = self.common.transactions.level_mut(key) else {
            return;
        };
        journal
            .block_entities
            .entry(pos)
            .or_insert_with(|| Kept::capture(&lp.common.lv.world, &lp.lv.hoppers, pos));
    }

    /// Keeps `holder`'s attachment map as it is, if a transaction is open and hasn't yet.
    pub(in crate::game) fn journal_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        holder: Holder,
    ) {
        let level = LevelKey::of(&lp.common.lv);
        if let Some(frame) = self.common.transactions.last_mut() {
            frame
                .save_gate
                .get_or_insert_with(sunrise_sim::join_seq::visibility::PassLease::enter);
        }
        let chunk = match holder {
            Holder::BlockEntity([x, _, z]) => Some((x >> 4, z >> 4)),
            Holder::Chunk(chunk) => Some((chunk[0], chunk[1])),
            _ => None,
        };
        if let Some(chunk) = chunk
            && let Some(journal) = self.common.transactions.level_mut(level)
        {
            let modified = &lp.common.lv.world.modified;
            journal
                .chunk_marks
                .entry(chunk)
                .or_insert_with(|| modified.mark(chunk));
        }
        if let Holder::BlockEntity([x, y, z]) = holder {
            return self.journal_block_entity(lp, (x, y, z));
        }
        let body = match holder {
            Holder::Player(uuid) => {
                let Some(body) = self.attachment_player_body(lp, uuid) else {
                    return;
                };
                Some(body)
            }
            _ => None,
        };
        let Some(frame) = self.common.transactions.last() else {
            return;
        };
        let kept = match body {
            Some(body) => frame.player_attachments.contains_key(&body),
            None => frame
                .levels
                .get(level)
                .is_some_and(|journal| journal.attachments.contains_key(&holder)),
        };
        if kept {
            return;
        }
        let entity_bound = if let Holder::Entity(id) = holder {
            std::num::NonZeroU32::new(id).and_then(|id| {
                match self
                    .with_resident_slot(lp, &lp.common.lv.dim().key(), id, |slot| slot.is_bound())
                {
                    super::entity_residency::SlotAccess::Done(bound) => Some(bound),
                    _ => None,
                }
            })
        } else {
            None
        };
        let Ok(kept) = self
            .attachment_slot(lp, holder, mod_api::AttachmentAccess::Existing)
            .map(|map| KeptAttachments {
                contents: map.clone(),
                indexed: entity_bound.unwrap_or_else(|| map.has_index_binding()),
            })
        else {
            return;
        };
        let Some(frame) = self.common.transactions.last_mut() else {
            return;
        };
        match body {
            Some(body) => {
                frame.player_attachments.insert(body, kept);
            }
            None => {
                frame.levels.entry(level).attachments.insert(holder, kept);
            }
        }
    }

    /// Keeps the inventory of `uuid`, whose state is acting in `Game` now, on its first write in the open frame.
    pub(in crate::game) fn server_tx_journal_player(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        uuid: u128,
    ) {
        let Some(frame) = self.common.transactions.player_write() else {
            return;
        };
        let owner = self
            .server
            .players
            .actor_conn()
            .map_or(JournaledPlayer::Local(uuid), JournaledPlayer::Guest);
        frame.keep_player(
            owner,
            &lp.pl.ender_items,
            lp.pl.data.persistent.as_ref(),
            || kept_player(turn_view(&lp.common.pl, &lp.pl)),
        );
    }

    /// The same journal for a player resolved to their own parked record at `index`.
    pub(in crate::game::server_side) fn journal_parked_player(&mut self, index: usize) {
        let Some(frame) = self.common.transactions.player_write() else {
            return;
        };
        let guest = &self.server.lan.as_ref().expect("resolved guest").hub.guests[index];
        let record = self
            .server
            .players
            .get(guest.player)
            .expect("a parked guest's record is at rest");
        let view = record.view();
        frame.keep_player(
            JournaledPlayer::Guest(guest.conn),
            view.ender,
            record.server.data.persistent.as_ref(),
            || kept_player(view),
        );
    }

    /// The same journal for the guest at `index` wherever its record is: the turn's boxes while it acts.
    pub(in crate::game) fn journal_guest_record(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) {
        let guest = &self.server.lan.as_ref().expect("resolved guest").hub.guests[index];
        let (conn, uuid) = (guest.conn, guest.uuid);
        if self.server.players.actor_conn() == Some(conn) {
            self.server_tx_journal_player(lp, uuid);
        } else {
            self.journal_parked_player(index);
        }
    }

    /// The record `player_storage_home` named `index` for: a guest's own, or the console's under a guest's turn.
    fn stored_record(&mut self, owner: JournaledPlayer, index: usize) -> &mut PlayerRecord {
        match owner {
            JournaledPlayer::Local(_) => self
                .server
                .players
                .console_mut()
                .expect("the console's record waits under a guest's turn"),
            JournaledPlayer::Guest(_) => {
                let key =
                    self.server.lan.as_ref().expect("resolved guest").hub.guests[index].player;
                self.server
                    .players
                    .get_mut(key)
                    .expect("a parked guest's record is at rest")
            }
        }
    }

    /// Where `owner`'s book and extra are held while a guest acts: the local player's sit in the turn's data (T1).
    fn stored_data<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        owner: JournaledPlayer,
        index: usize,
    ) -> &'a mut sunrise_sim::lan::PlayerData {
        match owner {
            JournaledPlayer::Local(_) => &mut lp.pl.data,
            JournaledPlayer::Guest(_) => &mut self.stored_record(owner, index).server.data,
        }
    }

    /// Save the guest's inventory and current cursor wherever their turn lent them.
    pub(in crate::game::server_side) fn journal_guest_inventory(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
    ) {
        let owner = JournaledPlayer::Guest(conn);
        if self
            .common
            .transactions
            .last()
            .is_none_or(|frame| frame.players.contains_key(&owner))
        {
            return;
        }
        let Some(home) = self.player_storage_home(owner) else {
            return;
        };
        let kept = match home {
            PlayerStorageHome::Game => kept_player(turn_view(&lp.common.pl, &lp.pl)),
            PlayerStorageHome::Guest(index) => kept_player(self.stored_record(owner, index).view()),
        };
        self.common
            .transactions
            .player_write()
            .expect("open transaction")
            .players
            .insert(owner, kept);
    }

    /// Follow the actual storage, even when public handles cannot resolve the player.
    pub(in crate::game) fn player_storage_home(
        &self,
        owner: JournaledPlayer,
    ) -> Option<PlayerStorageHome> {
        let holder = match owner {
            JournaledPlayer::Local(uuid) => {
                let local = self
                    .common
                    .level
                    .player_uuid
                    .map(sunrise_sim::lan::playerdata::ints_uuid);
                if local != Some(uuid) {
                    return None;
                }
                self.server.players.actor_conn()
            }
            JournaledPlayer::Guest(conn) => {
                (self.server.players.actor_conn() != Some(conn)).then_some(conn)
            }
        };
        match holder {
            Some(conn) => self.guest_index(conn).map(PlayerStorageHome::Guest),
            None => Some(PlayerStorageHome::Game),
        }
    }

    /// Keeps the saved player extra NBT of `uuid`, whose state is acting in `Game` now, on its first write.
    pub(in crate::game::server_side) fn journal_player_extra(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        uuid: u128,
    ) {
        let Some(frame) = self.common.transactions.player_write() else {
            return;
        };
        let owner = self
            .server
            .players
            .actor_conn()
            .map_or(JournaledPlayer::Local(uuid), JournaledPlayer::Guest);
        frame
            .player_extra
            .entry(owner)
            .or_insert_with(|| lp.pl.data.persistent.clone());
    }

    /// The same journal for a player resolved to their own parked record at `index`.
    pub(in crate::game::server_side) fn journal_parked_player_extra(&mut self, index: usize) {
        let Some(frame) = self.common.transactions.player_write() else {
            return;
        };
        let guest = &self.server.lan.as_ref().expect("resolved guest").hub.guests[index];
        let record = self
            .server
            .players
            .get(guest.player)
            .expect("a parked guest's record is at rest");
        frame
            .player_extra
            .entry(JournaledPlayer::Guest(guest.conn))
            .or_insert_with(|| record.server.data.persistent.clone());
    }

    pub(in crate::game) fn journal_player_book(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: mod_api::PlayerRef,
        book: &mod_api::RecipeBookTypeKey,
    ) -> bool {
        let Some(frame) = self.common.transactions.player_write() else {
            return false;
        };
        let owner = self.server.players.actor_conn().map_or(
            JournaledPlayer::Local(player.uuid()),
            JournaledPlayer::Guest,
        );
        frame
            .player_books
            .entry((owner, book.clone()))
            .or_insert_with(|| (player, lp.pl.data.recipe_book.custom.stored(book.as_str())));
        true
    }

    /// Called with the target player's body swapped in, before set_health changes it.
    pub(in crate::game) fn journal_player_health(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let body = self.acting_player_body(lp);
        let Some(frame) = self.common.transactions.last_mut() else {
            return;
        };
        let Some(player) = lp.common.pl.player.as_ref() else {
            return;
        };
        let std::collections::hash_map::Entry::Vacant(entry) = frame.player_health.entry(body)
        else {
            return;
        };
        let death = lp.pl.death;
        let guest = self.server.players.actor_conn().and_then(|conn| {
            self.server.lan.as_ref()?.hub.guest(conn)?;
            Some((conn, death.death_canceled, death.death_time))
        });
        entry.insert(KeptPlayerHealth {
            data: player.health.data.clone(),
            events_len: player.events.len(),
            dead: player.health.dead,
            guest,
        });
    }

    pub(in crate::game) fn journal_mob_health(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        let key = LevelKey::of(&lp.common.lv);
        let Some(journal) = self.common.transactions.level_mut(key) else {
            return;
        };
        if let Some(mob) =
            (lp.common.lv.entities.mobs.iter()).find(|m| m.core.id == id && !m.removed)
        {
            journal.mob_health.entry(id).or_insert(
                sunrise_gameplay_common::game::transactions::KeptMobHealth {
                    health: mob.health,
                    absorption: mob.absorption,
                    needs_sync: mob.needs_sync,
                    death_time: mob.death_time,
                    death_canceled: mob.death_canceled,
                    processed: self.server.died.contains(&id),
                },
            );
        }
    }

    /// Writes one mob effect, or any active effect when `effect` is `None`, keeping the effect lists first.
    pub(in crate::game::server_side) fn mutate_mob_effects<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        effect: Option<&'static str>,
        mutate: impl FnOnce(&mut Mob) -> R,
    ) -> Option<R> {
        let key = LevelKey::of(&lp.common.lv);
        self.journal_mob_health(lp, id);
        let mob = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|mob| mob.core.id == id && !mob.removed)?;
        let invalidation = if !self.common.transactions.is_empty() {
            self.common.transactions.writes = self.common.transactions.writes.wrapping_add(1);
            let journal = self
                .common
                .transactions
                .level_mut(key)
                .expect("open transaction");
            journal
                .mob_effects
                .entry(id)
                .or_insert_with(|| KeptMobEffects {
                    active: mob.extra.effects.clone(),
                    chains: mob.extra.effect_chains.clone(),
                    ambient: mob.extra.ambient_effects.clone(),
                    hidden: mob.extra.hidden_effects.clone(),
                    dirty: mob.effects_dirty,
                });
            let modifiers = match effect {
                Some(effect) => mob.effect_modifier_undo(std::iter::once(effect)),
                None => mob.effect_modifier_undo(mob.extra.effects.iter().map(|effect| effect.id)),
            };
            if let Some(modifiers) = modifiers {
                journal.effect_modifiers.push((id, modifiers));
                super::living_attributes::modifier_invalidation_undo(
                    self.common.motion.attributes(),
                    mob,
                )
            } else {
                None
            }
        } else {
            None
        };
        let result = mutate(mob);
        if let Some(changes) = invalidation
            && mob.extra.live.is_invalidated()
        {
            self.common
                .transactions
                .journal_modifier_changes(key, id, changes);
        }
        Some(result)
    }

    /// A listed guest's record: the turn's boxes while it acts, its slot otherwise.
    pub(in crate::game) fn guest_record<'a>(
        &'a self,
        lp: &'a crate::game::server_side::ServerTurn,
        key: sunrise_sim::lan::PlayerKey,
    ) -> PlayerPartsRef<'a> {
        if self.server.players.actor() == Some(key) {
            return turn_view(&lp.common.pl, &lp.pl);
        }
        self.server
            .players
            .view(key)
            .expect("a listed guest has a record outside its turn")
    }

    /// Keeps `player`'s menu storage as it is if a transaction is open and hasn't yet.
    pub(in crate::game) fn server_tx_journal_menus(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: mod_api::PlayerRef,
    ) {
        self.common.transactions.player_writes =
            self.common.transactions.player_writes.wrapping_add(1);
        self.common.transactions.writes = self.common.transactions.writes.wrapping_add(1);
        let Some(frame) = self.common.transactions.last() else {
            return;
        };
        let Some(g) = self.native_menu_player(lp, player) else {
            return;
        };
        let conn = g.conn;
        let Some(key) = self
            .server
            .lan
            .as_ref()
            .and_then(|host| crate::game::server_side::players::Players::key_of(host, conn))
        else {
            return;
        };
        let record = self.guest_record(lp, key);
        let grid = (!frame.menus.contains_key(&conn)).then(|| KeptMenus {
            craft_grid: record.craft2.clone(),
        });
        let native = (g
            .menu
            .as_ref()
            .is_some_and(|menu| menu.slots == sunrise_sim::lan::menu::Slots::Native)
            && !frame.native_menu_slots.contains_key(&g.menu_generation))
        .then(|| (g.menu_generation, g.native_menu.clone()));
        if grid.is_none() && native.is_none() {
            return;
        }
        let owner = JournaledPlayer::Guest(conn);
        let ender = (!frame.ender_items.contains_key(&owner)).then(|| record.ender.to_vec());
        if let Some(frame) = self.common.transactions.last_mut() {
            if let Some(grid) = grid {
                frame.menus.insert(conn, grid);
            }
            if let Some((generation, slots)) = native {
                frame.native_menu_slots.insert(generation, slots);
            }
            if let Some(ender) = ender {
                frame.ender_items.insert(owner, ender);
            }
        }
    }

    pub(in crate::game) fn journal_menu_click(&mut self, conn: u32) {
        let Some(frame) = self.common.transactions.last_mut() else {
            return;
        };
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let Some(guest) = host.hub.guest(conn) else {
            return;
        };
        let Some(menu) = guest.menu.as_ref() else {
            return;
        };
        frame
            .menu_clicks
            .entry(guest.menu_generation)
            .or_insert_with(|| {
                let owner = host.menus.get(&conn);
                KeptClick {
                    conn,
                    drag: menu.drag.clone(),
                    craft: menu.craft.clone(),
                    slot_changed_seen: menu.slot_changed_seen.clone(),
                    owned: owner.and_then(|owner| owner.owned_menu.clone()),
                    machine: owner.and_then(|owner| owner.crafting.machine.as_ref().cloned()),
                    places: owner.and_then(|owner| owner.slot_places.clone()),
                }
            });
    }

    /// On both commit and abort, defer a window's reply if any storage remains tentative.
    pub(in crate::game) fn settle_mount_replies(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        replies: impl IntoIterator<Item = MountClickWindow>,
    ) {
        if let Some(frame) = self.common.transactions.last_mut() {
            frame.mount_replies.extend(replies);
        } else {
            for window in replies {
                self.send_settled_mount_reply(lp, window);
            }
        }
    }

    /// Release accepted writes after source settlement, in their original levels and only to the same storage rows.
    pub(in crate::game::server_side) fn publish_quick_move_notices(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        notices: Vec<QuickMoveNotice>,
    ) {
        for QuickMoveNotice { dim, holder } in notices {
            if let Switch::NotEntered(Some(e)) =
                self.in_dim_opening(lp, dim, |g, lp| g.publish_holder_changed(lp, holder, false))
            {
                log::error!("could not open {}: {e}", dim.id());
            }
        }
    }

    pub(in crate::game) fn publish_holder_changed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        holder: BlockEntityIdentity,
        silent: bool,
    ) {
        let [x, y, z] = holder.position;
        let pos = (x, y, z);
        if lp.common.lv.world.block_entities.identity(pos) == Some(holder) {
            if silent {
                self.container_changed_without_hook(lp, pos);
            } else {
                self.container_changed(lp, pos);
            }
        }
    }

    pub(in crate::game) fn server_tx_container_change_effect(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        pos: Pos,
        holder: Option<BlockEntityIdentity>,
    ) -> After {
        let silent = !self.server.contents_changing.is_empty()
            && self.native_level_here(lp).is_some_and(|level| {
                self.contents_notice_active(level, BlockPos::new(pos.0, pos.1, pos.2))
            });
        let holder = holder.or_else(|| {
            let dispenser = &*self
                .common
                .res
                .facts()
                .get(lp.common.lv.world.block(pos.0, pos.1, pos.2))
                .name
                == "minecraft:dispenser";
            if dispenser || (!silent && self.common.transactions.quick_move_notices.is_some()) {
                lp.common.lv.world.block_entities.identity(pos)
            } else {
                None
            }
        });
        if let Some(holder) = holder {
            After::ChangedHolder { holder, silent }
        } else if silent {
            After::ChangedWithoutHook(pos)
        } else {
            After::Changed(pos)
        }
    }

    pub(in crate::game) fn commit_menu_data(&mut self, journal: MenuDataJournal) {
        let Some(host) = &mut self.server.lan else {
            return;
        };
        for ((conn, generation, index), value) in journal {
            host.hub.update_guest(conn, |guest| {
                if guest.menu_generation == generation {
                    guest.set_menu_data(index, value);
                }
            });
        }
    }

    /// What the mod block entity at `pos` held before a committed transaction that kept `block_entities` and `slots`.
    pub(in crate::game) fn committed_block_items_before(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        block_entities: &indexmap::IndexMap<Pos, Kept, FxBuild>,
        slots: &FxHashMap<(Pos, usize), KeptSlot>,
        pos: Pos,
    ) -> Option<Vec<Option<ItemStack>>> {
        #[cfg(any(test, feature = "test-support"))]
        super::slot_changes::probe::snapshot();
        if let Some(kept) = block_entities.get(&pos) {
            return match kept.entity.as_ref() {
                Some(BlockEntity::Mod(entity)) => Some(entity.items.clone()),
                _ => None,
            };
        }
        let Some(BlockEntity::Mod(entity)) = lp.common.lv.world.block_entities.get(&pos) else {
            return None;
        };
        let mut before = entity.items.clone();
        let mut patched = false;
        for (&(slot_pos, slot), kept) in slots {
            if slot_pos == pos {
                if before.len() <= slot {
                    before.resize(slot + 1, None);
                }
                before[slot] = kept.stack.clone();
                patched = true;
            }
        }
        patched.then_some(before)
    }

    /// The root commit: storage is final already, so it settles metadata in every level, then publishes in order.
    fn server_root_commit(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut frame: Box<Frame>,
    ) {
        let mut journals: Vec<Box<LevelJournal>> = frame.levels.drain().collect();
        let base = self.common.transactions.committing.len();
        let mut mine = Vec::new();
        for journal in &mut journals {
            if journal.lifetimes.is_empty_for_commit() {
                continue;
            }
            let lifetimes = std::mem::take(&mut journal.lifetimes);
            let removed: Vec<u32> = (lifetimes.removals.iter())
                .map(|removal| match removal {
                    entities::Removal::Mob { id, .. } => *id,
                    entities::Removal::Other(entity) | entities::Removal::Kill(entity) => {
                        entity.id()
                    }
                })
                .collect();
            let steps = entities::Step::of(lifetimes.announcements, lifetimes.removals);
            if let Some(commit) = self.common.transactions.committing_in(journal.key) {
                commit.removed.extend(removed);
                commit.queue.extend(steps);
                continue;
            }
            mine.push(self.common.transactions.committing.len());
            self.common
                .transactions
                .committing
                .push(entities::Committing {
                    level: journal.key,
                    state: TellState::Pending,
                    removed,
                    queue: steps,
                    removing: None,
                });
        }
        let telling = Telling {
            game: self,
            from: base,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            telling
                .game
                .commit_phases(lp, &mut frame, &mut journals, &mine)
        }));
        if let Err(payload) = outcome {
            telling.game.settle_unwound_commit(lp, &journals, &mine);
            drop(telling);
            resume_unwind(payload);
        }
    }

    fn commit_phases(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        frame: &mut Frame,
        journals: &mut [Box<LevelJournal>],
        mine: &[usize],
    ) {
        for tagged in &frame.after {
            if let After::MenuOpen(conn, identity, _) = &tagged.after {
                self.reserve_menu_publication(*conn, *identity);
            }
        }
        let mut runs: Vec<LevelRun> = Vec::with_capacity(journals.len());
        for journal in journals.iter_mut() {
            runs.push(self.finalize_level(lp, journal));
        }
        self.finalize_bulk_edits(lp, &mut frame.after);
        for (id, data) in std::mem::take(&mut frame.new_maps) {
            self.publish_map(id, data);
        }
        for packets in std::mem::take(&mut frame.captured_packets) {
            packets.publish();
        }
        self.commit_menu_data(std::mem::take(&mut frame.menu_data));

        let mut menu_lifecycle = Vec::new();
        let mut pending = Vec::new();
        let mut at = AfterAt::Global;
        for Tagged { at: next, after } in std::mem::take(&mut frame.after) {
            if next != at && !pending.is_empty() {
                let run = std::mem::take(&mut pending);
                self.run_notifications(lp, &mut runs, at, run, &mut menu_lifecycle);
            }
            at = next;
            pending.push(after);
        }
        if !pending.is_empty() {
            self.run_notifications(lp, &mut runs, at, pending, &mut menu_lifecycle);
        }

        for run in &mut runs {
            let key = run.key;
            if let Some(PhysicalLevel { level, .. }) = self.server.levels.0.physical_level(lp, key)
            {
                for (pos @ (x, y, z), was) in std::mem::take(&mut run.clean_groups) {
                    if level.world.connection_cell(x, y, z) == was
                        && let Some(log) = level.world.connection_group_log.as_mut()
                    {
                        log.remove(&pos);
                    }
                }
            }
        }
        for ((owner, book), (player, before)) in std::mem::take(&mut frame.player_books) {
            self.server_tx_run_after(lp, After::RecipeBookSettings(owner, player, book, before));
        }
        for (conn, kept) in &frame.menus {
            let mut guests = self
                .server
                .lan
                .iter()
                .flat_map(|host| host.hub.guests.iter());
            let changed = guests.any(|g| {
                g.placed
                    && g.conn == *conn
                    && self.guest_record(lp, g.player).craft2 != &kept.craft_grid
            });
            if changed {
                self.guest_craft_result(lp, *conn);
            }
        }
        if mod_api::__private::has_part_hook(mod_api::HookId::MenuSlotChanged) {
            let owned = std::mem::take(&mut frame.native_menu_slots);
            let mut owned_generations: Vec<_> = owned.into_iter().collect();
            owned_generations.sort_by_key(|(generation, _)| *generation);
            for (generation, before) in owned_generations {
                self.notify_owned_menu_slot_changed(lp, generation, &before);
            }
            let mut viewed: Vec<(usize, Pos)> = Vec::new();
            if let Some(host) = self.server.lan.as_ref() {
                for (index, journal) in journals.iter().enumerate() {
                    let dim = journal.key.dim.id();
                    let touched = journal.block_entities.keys().copied();
                    for pos in touched.chain(journal.slots.keys().map(|&(pos, _)| pos)) {
                        if super::slot_changes::block_menu_viewed(
                            &host.hub.guests,
                            |g| g.placed_in(dim),
                            pos,
                        ) && !viewed.contains(&(index, pos))
                        {
                            viewed.push((index, pos));
                        }
                    }
                }
            }
            viewed.sort_unstable();
            for (index, pos) in viewed {
                let journal = &journals[index];
                let (kept, slots) = (&journal.block_entities, &journal.slots);
                let notified = self.in_level_key(lp, journal.key, |game, lp| {
                    game.notify_block_menu_slot_changed(lp, pos, |game, lp| {
                        game.committed_block_items_before(lp, kept, slots, pos)
                    })
                });
                if notified.is_none() {
                    log::error!("Sunrise: a level left before its menu notice");
                }
            }
        }
        for journal in journals.iter() {
            if journal.block_entities.is_empty() {
                continue;
            }
            let kept = &journal.block_entities;
            let _ = self.in_level_key(lp, journal.key, |game, lp| {
                for (pos, kept) in kept {
                    let record = |entity: Option<&BlockEntity>| match entity {
                        Some(BlockEntity::Jukebox(j)) => j.record().cloned(),
                        _ => None,
                    };
                    let was = record(kept.entity.as_ref());
                    let now = record(lp.common.lv.world.block_entities.get(pos));
                    if was == now {
                        continue;
                    }
                    let pos = [pos.0, pos.1, pos.2];
                    if was.is_some() {
                        game.jukebox_stopped(lp, pos);
                    }
                    if now.is_some() {
                        game.jukebox_inserted(lp, pos);
                    }
                }
            });
        }
        for after in menu_lifecycle {
            self.server_tx_run_after(lp, after);
        }

        for &index in mine {
            let Some(commit) = self.common.transactions.committing.get_mut(index) else {
                break;
            };
            let key = commit.level;
            commit.state = TellState::Telling;
            if self
                .in_level_key(lp, key, |game, lp| game.tell_commit(lp, index))
                .is_none()
            {
                log::error!("Sunrise: a level left before its joins and leaves were told");
            }
            self.common.transactions.committing[index].state = TellState::Sealed;
            self.retire_level(lp, key);
        }
        let keys: Vec<LevelKey> = journals.iter().map(|journal| journal.key).collect();
        self.retire_levels(lp, &keys);
    }

    /// Settles one level's storage bookkeeping with no callback, and decides each cell's final row.
    fn finalize_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        journal: &mut LevelJournal,
    ) -> LevelRun {
        let key = journal.key;
        let mut run = LevelRun::new(key);
        run.blocks = std::mem::take(&mut journal.blocks);
        let watched = self.common.level_data.sculk_watched.clone();
        let b = self.common.res.behaviours();
        let facts = self.common.res.facts();
        let is_hopper = |state| &*facts.get(state).name == "minecraft:hopper";
        let Some(PhysicalLevel { level, server }) = self.server.levels.0.physical_level(lp, key)
        else {
            log::error!("Sunrise: a level left a transaction before it committed");
            return run;
        };
        let world = &mut level.world;
        for (pos, _) in journal.energy_only.drain() {
            world.modified.insert((pos.0 >> 4, pos.2 >> 4));
        }
        for chunk in journal.save_chunks.drain(..) {
            world.modified.insert(chunk);
        }
        for (pos, was) in journal.connection_groups.drain() {
            if world
                .connection_group_log
                .as_ref()
                .is_some_and(|log| !log.contains(&pos))
            {
                run.clean_groups.push((pos, was));
            }
        }
        for (&pos, kept) in &run.blocks {
            let now = world.block(pos.0, pos.1, pos.2);
            run.now.insert(pos, now);
            world.modified.insert((pos.0 >> 4, pos.2 >> 4));
            // A hopper's cooldown is the hopper's: a replacement that is no hopper does not inherit it.
            if is_hopper(kept.state) && !is_hopper(now) {
                server.hoppers.remove(&pos);
            }
            let removed = journal.removed_block_entities.remove(&pos);
            let journaled_removal = removed.is_some();
            let removed = removed.flatten();
            let Some(replay) = kept.replay else {
                continue;
            };
            let was = replay.state;
            if world.block_entities.get(&pos).is_none()
                && journaled_removal
                && journal.no_creation.contains(&pos)
            {
                run.absent.insert(pos);
            }
            let same = b.block(now) == b.block(was);
            let keeps = b.keeps_block_entity(was, now);
            if same || (replay.replay_removal && keeps) {
                if let Some(RemovedRow {
                    row, generation, ..
                }) = removed
                {
                    reinstate(world, pos, *row, generation);
                }
            } else if replay.replay_removal
                && let Some(removed) = removed
            {
                run.detached.insert(pos, removed);
            }
            if now != was {
                world.record_stored_write(pos, was, now, false, &watched);
            }
        }
        for at in journal.light_pending.drain(..) {
            if let Some(&i) = world.light_checks.get(&at)
                && world.light_edits.get(i).is_some_and(|edit| edit.0 == at)
            {
                continue;
            }
            let index = world.light_edits.len();
            world.light_checks.insert(at, index);
            let state = world.block(at.0, at.1, at.2).0;
            world.light_edits.push((at, state, state));
        }
        run
    }

    /// Records each bulk edit's storage bookkeeping now, so a callback that unwinds cannot skip it; what it leaves queued is only its notices.
    fn finalize_bulk_edits(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        after: &mut [Tagged],
    ) {
        for tagged in after {
            let (AfterAt::Level(key), After::BulkBlocks(publication, tracked, ..)) =
                (tagged.at, &mut tagged.after)
            else {
                continue;
            };
            let Some(PhysicalLevel { level, .. }) = self.server.levels.0.physical_level(lp, key)
            else {
                log::error!("Sunrise: a level left a transaction before its bulk edit committed");
                continue;
            };
            crate::game::server_side::block_edits::record_bulk_edit(
                &mut level.world,
                &self.common.level_data,
                std::mem::take(publication),
                std::mem::take(tracked),
            );
        }
    }

    fn run_notifications(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        runs: &mut [LevelRun],
        at: AfterAt,
        afters: Vec<After>,
        menu_lifecycle: &mut Vec<After>,
    ) {
        match at {
            AfterAt::Global => {
                for after in afters {
                    match after {
                        After::MenuOpen(..) => menu_lifecycle.push(after),
                        After::MenuClick(ref reply) if reply.closes_menu() => {
                            menu_lifecycle.push(after);
                        }
                        after => self.server_tx_run_after(lp, after),
                    }
                }
            }
            AfterAt::Level(key) => {
                let Some(run) = runs.iter_mut().find(|run| run.key == key) else {
                    log::error!("Sunrise: an effect named a level its transaction never kept");
                    return;
                };
                let ran = self.in_level_key(lp, key, |game, lp| {
                    for after in afters {
                        game.notify_in_level(lp, run, after);
                    }
                });
                if ran.is_none() {
                    log::error!("Sunrise: a level left before its queued effects ran");
                }
            }
        }
    }

    /// Publishes one entry in its level, coalesced per cell as ordinary writes always were.
    fn notify_in_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        run: &mut LevelRun,
        after: After,
    ) {
        match after {
            After::Changed(pos) if !run.told.insert(Ok(pos)) => {}
            After::ChangedWithoutHook(pos) if !run.told_silent.insert(pos) => {}
            After::ChangedHolder { holder, silent }
                if !run.told_holders.insert((holder, silent)) => {}
            After::Biome(column) if !run.biome_columns.insert(column) => {}
            After::ConnectionCell(pos, _) => self.publish_cell_once(lp, run, pos),
            After::Block(step) => self.publish_block_step(lp, run, step),
            After::BulkBlocks(_, _, removed, steps) => {
                for (pos, step) in steps {
                    if step.clear_connection_group {
                        self.publish_cell_once(lp, run, pos);
                    }
                }
                self.publish_bulk_edit(lp, removed);
            }
            after => self.server_tx_run_after(lp, after),
        }
    }

    /// The publish half of a connection cell edit: its remesh and sync entry, once per cell.
    fn publish_cell_once(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        run: &mut LevelRun,
        pos: Pos,
    ) {
        if !run.cells.insert(pos) {
            return;
        }
        let world = &mut lp.common.lv.world;
        if !world.is_loaded_at(pos.0, pos.1, pos.2) {
            return;
        }
        let min_y = world.bottom_y();
        let sections = (world.top_y() - min_y) >> 4;
        world.mark_remesh_at(pos.0, pos.1, pos.2, min_y, sections, false);
        if let Some(log) = world.connection_group_log.as_mut() {
            log.insert(pos);
        }
    }

    /// The post-state half of `Level.setBlock` for one cell storage already holds in its final state.
    fn publish_block_step(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        run: &mut LevelRun,
        step: BlockStep,
    ) {
        let pos = step.pos;
        if !run.told.insert(Err(pos)) {
            if step.replay.clear_connection_group {
                self.publish_cell_once(lp, run, pos);
            }
            return;
        }
        let Some(BlockReplay {
            state: was,
            flags,
            level_host,
            clear_connection_group,
            ..
        }) = run.blocks.get(&pos).and_then(|kept| kept.replay)
        else {
            return;
        };
        let Some(&now) = run.now.get(&pos) else {
            return;
        };
        let detached = run.detached.remove(&pos);
        let absent = run.absent.contains(&pos);
        if clear_connection_group {
            self.publish_cell_once(lp, run, pos);
        }
        if now == was && detached.is_none() {
            return;
        }
        let at = BlockPos::new(pos.0, pos.1, pos.2);
        let removal_runs =
            flags & sunrise_world::level::flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS == 0;
        let mut removal_updates = None;
        if let Some(mut removed) = detached
            && removal_runs
        {
            self.ensure_stateful_entity_table(lp);
            let (updates, spawns, orbs) = self.with_level_access(lp, false, |_, level, _| {
                let spawn_start = level.spill.spawns.len();
                let orb_start = level.spill.orbs.len();
                let pre = level.pre_remove_detached(at, was, true, &mut removed);
                let updates = level.finish_remove_detached(at, was, pre, removed);
                let spawns = level.spill.spawns.split_off(spawn_start);
                let orbs = level.spill.orbs.split_off(orb_start);
                (updates, spawns, orbs)
            });
            removal_updates = Some(updates);
            self.publish_removal_spawns(lp, spawns, orbs);
        }
        self.with_level(lp, |b, level, ticks| {
            let changed = b.publish_committed_block(
                level,
                ticks,
                at,
                was,
                now,
                flags,
                removal_updates.unwrap_or(0),
                |level, at, state| {
                    if !absent {
                        level.ensure_block_entity(at, state);
                    }
                },
            );
            if level_host && changed && !absent && level.world.block_entities.get(&pos).is_none() {
                level.finish_native_block([pos.0, pos.1, pos.2], was, now, true);
            }
        });
        let _ = self.server_process_level_events(lp);
    }

    /// A panic in the notifications leaves storage committed: finish the removals and retirement the tell still owed.
    fn settle_unwound_commit(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        journals: &[Box<LevelJournal>],
        mine: &[usize],
    ) {
        let mut owed: Vec<(usize, LevelKey, Vec<entities::Removal>, Vec<u32>)> = Vec::new();
        for &index in mine {
            let Some(commit) = self.common.transactions.committing.get_mut(index) else {
                continue;
            };
            if commit.state == TellState::Sealed {
                continue;
            }
            let mut removals = Vec::new();
            for step in &mut commit.queue {
                if let entities::Step::Remove(held) = step {
                    removals.append(held);
                }
            }
            commit.state = TellState::Sealed;
            owed.push((index, commit.level, removals, commit.removed.clone()));
        }
        for (index, key, removals, removed) in owed {
            let resolved = self.in_level_key(lp, key, |game, lp| {
                let filing =
                    catch_unwind(AssertUnwindSafe(|| game.file_unwound_joins(lp, &removed)));
                if filing.is_err() {
                    log::error!("Sunrise: joins could not be filed after a commit unwound");
                }
                let named = removals.iter().filter_map(|removal| match *removal {
                    entities::Removal::Mob { .. } => None,
                    entities::Removal::Other(entity) | entities::Removal::Kill(entity) => {
                        Some(entity)
                    }
                });
                let mut targets = Vec::<Target>::new();
                for entity in named {
                    // As delivery does, so a removal the commit still owed reads as present while it resolves.
                    let outer = game.set_removing(index, Some(entity.id()));
                    targets.extend(game.native_entity_target(lp, entity));
                    game.set_removing(index, outer);
                }
                targets
            });
            if resolved.is_none() {
                log::error!("Sunrise: a level left before its unwound commit settled");
            }
            if (removals.iter()).any(|removal| matches!(removal, entities::Removal::Kill(_))) {
                log::error!("Sunrise: a kill was settled as a removal while a commit unwound");
            }
            let mobs = removals.iter().filter_map(|removal| match removal {
                entities::Removal::Mob { id, .. } => Some(Target::Mob(*id)),
                _ => None,
            });
            let targets = mobs.chain(resolved.into_iter().flatten());
            let mut gone = Vec::new();
            if let Some(PhysicalLevel { level, .. }) = self.server.levels.0.physical_level(lp, key)
            {
                for target in targets {
                    match target {
                        Target::Mob(id) => {
                            level.entities.mobs.retain(|m| m.core.id != id);
                            super::persist::forget_entity_in_level(level, id);
                            gone.push(id);
                        }
                        Target::Player | Target::Guest(_) | Target::DragonPart(_) => {}
                        target if level.persist.removals.contains(&target) => {}
                        target => level.persist.removals.push(target),
                    }
                }
            }
            for id in gone {
                self.forget_entity_globals(id);
            }
        }
        log::error!("Sunrise: a transaction commit unwound; hooks it still owed were dropped");
        let keys: Vec<LevelKey> = journals.iter().map(|journal| journal.key).collect();
        self.retire_levels(lp, &keys);
    }

    /// The abort: every level's storage goes back through its own owner, with no callback, then the shapes are told.
    fn server_roll_back(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut frame: Box<Frame>,
        root: bool,
        snapshot_journals: mod_api::__private::SnapshotJournalFrame,
    ) -> Option<Box<dyn std::any::Any + Send>> {
        self.common.roll_back_in_flight(&mut frame);
        self.common
            .scratch_roll_back(std::mem::take(&mut frame.scratch_kept));
        frame.after.clear();
        let mut journals: Vec<Box<LevelJournal>> = frame.levels.drain().collect();
        let mark = frame.lifetimes_mark;
        let mut carried = Vec::new();
        let mut restored = Vec::with_capacity(journals.len());
        for journal in &mut journals {
            restored.push(self.restore_level(
                lp,
                journal,
                mark,
                &frame.travelled_ids,
                &mut carried,
            ));
        }
        self.common.potions.thrown.truncate(frame.potions_mark);
        let mut gone: Vec<u32> = restored
            .iter()
            .flat_map(|r| r.gone.iter().copied())
            .collect();
        if JoinSeq::latest() >= mark {
            let arrivals: HashSet<u32> = restored
                .iter()
                .flat_map(|r| r.arrivals.iter().copied())
                .collect();
            if let Some(id) = (lp.common.pl.hook.as_ref())
                .filter(|hook| hook.join_seq() >= mark && !arrivals.contains(&hook.id()))
                .map(|hook| hook.id())
            {
                lp.common.pl.hook.discard();
                super::persist::forget_entity_in_level(&mut lp.common.lv, id);
                gone.push(id);
            }
        }
        (self.common.native_lifecycle.pending_item_spawns).retain(|spawn| !gone.contains(&spawn.0));
        for &id in gone.iter().filter(|&&id| id != 0) {
            self.forget_entity_globals(id);
        }
        let catalog = self.common.motion.attributes().clone();
        for (target, id, rows) in carried {
            if let Some(PhysicalLevel { level, .. }) =
                self.server.levels.0.physical_level(lp, target)
            {
                apply_body_rows(level, &mut self.server.died, &catalog, id, rows);
            }
        }
        for (journal, out) in journals.iter_mut().zip(&mut restored) {
            self.restore_level_attachments(lp, journal, out);
        }
        self.restore_global(lp, &mut frame);
        self.common
            .restore_travelled(std::mem::take(&mut frame.travelled));
        let snapshot_panic = snapshot_journals.abort();
        self.expire_armed_caches(&mut frame.armed_caches);
        let shapes = catch_unwind(AssertUnwindSafe(|| {
            for out in &restored {
                if out.reshaped.is_empty() {
                    continue;
                }
                let reshaped = out.reshaped.clone();
                let told = self.in_level_key(lp, out.key, |game, lp| {
                    for pos in reshaped {
                        let at = BlockPos::new(pos.0, pos.1, pos.2);
                        let state = lp.common.lv.world.block(pos.0, pos.1, pos.2);
                        game.with_level(lp, |b, level, ticks| {
                            let block = b.block(state);
                            b.update_neighbors_at(level, ticks, at, block);
                        });
                    }
                });
                if told.is_none() {
                    log::error!("Sunrise: a level left before its restored shapes were told");
                }
            }
        }));
        if root {
            let keys: Vec<LevelKey> = restored.iter().map(|out| out.key).collect();
            self.retire_levels(lp, &keys);
        } else if let Some(outer) = self.common.transactions.last_mut() {
            for out in restored {
                outer
                    .levels
                    .entry(out.key)
                    .lifetimes
                    .keep_arrivals(out.arrivals);
            }
        }
        match shapes {
            Ok(()) => snapshot_panic,
            Err(payload) => Some(payload),
        }
    }

    /// Puts one level's storage back through its owner: no callback, no level switch, no journal.
    fn restore_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        journal: &mut LevelJournal,
        mark: JoinSeq,
        travelled_ids: &HashMap<u32, (LevelKey, u32)>,
        carried: &mut Vec<(LevelKey, u32, BodyRows)>,
    ) -> Restored {
        let key = journal.key;
        let mut out = Restored {
            key,
            reshaped: Vec::new(),
            gone: Vec::new(),
            arrivals: HashSet::new(),
            slot_resets: Vec::new(),
        };
        let catalog = self.common.motion.attributes().clone();
        let Some(PhysicalLevel { level, server, .. }) =
            self.server.levels.0.physical_level(lp, key)
        else {
            debug_assert!(false, "a transaction kept a level that no longer resolves");
            log::error!(
                "Sunrise: a level left a transaction before it aborted; its writes are lost"
            );
            return out;
        };
        for ((x, y, z), tag) in journal.saved_pots.drain() {
            sunrise_gameplay_common::game::spill_common::set_saved_entity(
                &mut level.world,
                [x, y, z],
                tag,
            );
        }
        fn shapes(entity: &BlockEntity) -> Option<&sunrise_level::containers::PublishedShapes> {
            match entity {
                BlockEntity::Mod(entity) => entity.shapes(),
                _ => None,
            }
        }
        for (pos, kept) in journal.block_entities.drain(..) {
            let world = &mut level.world;
            let current = world.block_entities.generation(&pos);
            let replaced = current != kept.generation;
            if replaced && current.is_some() {
                world.block_entities.remove(&pos);
            }
            if let (Some(BlockEntity::Mod(entity)), Some(fields)) =
                (&kept.entity, kept.client_update_fields)
            {
                entity.set_client_update_fields(fields);
            }
            match (kept.entity, world.block_entities.get_mut(&pos)) {
                (Some(entity), Some(now)) => {
                    if shapes(now) != shapes(&entity) {
                        out.reshaped.push(pos);
                    }
                    *now = entity;
                    world
                        .block_entities
                        .restore_generation(pos, kept.generation.unwrap());
                }
                (Some(entity), None)
                    if replaced || journal.removed_block_entities.contains_key(&pos) =>
                {
                    if matches!(&entity, BlockEntity::Mod(entity) if entity.shapes().is_some()) {
                        out.reshaped.push(pos);
                    }
                    let entities = &mut world.block_entities;
                    let generation = kept.generation.unwrap();
                    if entities.get(&pos).is_none() {
                        entities.insert(pos, entity);
                        entities.restore_generation(pos, generation);
                        entities.reattach_retired(pos, generation);
                    }
                }
                (None, None) if replaced && let Some(taken) = kept.taken => {
                    let entities = &mut world.block_entities;
                    entities.restore_taken_lease(pos, taken);
                    entities.reattach_retired(pos, kept.generation.unwrap());
                }
                _ => {}
            }
            world
                .block_entities
                .put_back_attachments(pos, kept.generation, kept.attachments);
            match kept.name {
                Some(name) => world.block_names.insert(pos, name),
                None => world.block_names.remove(&pos),
            };
            let chunk = (pos.0 >> 4, pos.2 >> 4);
            let chunk_mark = world.modified.mark(chunk);
            world.set_block_entity_extras(pos, kept.extras);
            world.modified.restore(chunk, chunk_mark);
            if let Some(observer) = world.block_entities.identity(pos)
                && Some(observer.generation) == kept.generation
            {
                world
                    .block_entities
                    .contents_watches
                    .restore(observer, kept.contents_watches);
            }
            match kept.hopper {
                Some(hopper) => server.hoppers.insert(pos, hopper),
                None => server.hoppers.remove(&pos),
            };
        }
        restore_energy_only(&mut level.world, &mut journal.energy_only);
        for ((pos, slot), kept) in journal.slots.drain() {
            if level.world.block_entities.generation(&pos) != kept.generation {
                continue;
            }
            if let Some(target) = level
                .world
                .block_entities
                .get_mut(&pos)
                .and_then(|entity| entity.slots_mut().get_mut(slot))
            {
                *target = kept.stack;
                #[cfg(any(test, feature = "test-support"))]
                if let Some(trace) = &self.common.transactions.trace {
                    trace
                        .lock()
                        .unwrap()
                        .push(format!("restore:{},{},{}:{slot}", pos.0, pos.1, pos.2));
                }
            }
        }
        for ((qx, qy, qz), biome) in journal.biomes.drain() {
            let bottom_quart = level.world.bottom_y() >> 2;
            if let Some(chunk) = level.world.chunks.get_mut(&(qx >> 2, qz >> 2)) {
                std::sync::Arc::make_mut(chunk).set_biome_cell(
                    qx & 3,
                    qy - bottom_quart,
                    qz & 3,
                    biome,
                );
            }
        }
        for (pos, block) in journal.blocks.drain(..) {
            level.world.set_stored(pos.0, pos.1, pos.2, block.state);
        }
        for ((x, y, z), cell) in journal.connection_groups.drain() {
            level.world.set_connection_cell_stored(x, y, z, cell);
        }
        if let Some(random) = journal.random.take() {
            *level.world.random = random;
        }
        for (chunk, randoms) in journal.composter_randoms.drain() {
            level
                .composter_randoms
                .entry(chunk)
                .or_default()
                .extend(randoms);
        }
        for (id, was) in journal.lifetimes.mob_removed.drain() {
            for mob in level.entities.mobs.iter_mut().filter(|m| m.core.id == id) {
                mob.removed = was;
            }
        }
        out.arrivals = std::mem::take(&mut journal.lifetimes.arrivals);
        if JoinSeq::latest() >= mark {
            out.gone = crate::game::entity_server::discard_joined_since_physical(
                level,
                server,
                mark,
                &out.arrivals,
            );
        }
        for kept in journal.lifetimes.anon.drain(..) {
            level.persist.put_back_anon(kept);
        }
        let mut rows: FxHashMap<u32, BodyRows> = FxHashMap::default();
        for (id, kept) in journal.equipment.drain() {
            rows.entry(id).or_default().equipment = Some(kept);
        }
        for (id, kept) in journal.mob_effects.drain() {
            rows.entry(id).or_default().effects = Some(kept);
        }
        for (id, undo) in journal.effect_modifiers.drain(..).rev() {
            rows.entry(id).or_default().modifiers.push(undo);
        }
        for (id, changes) in journal.modifier_changes.drain() {
            rows.entry(id).or_default().changes = Some(changes);
        }
        for (id, kept) in journal.entities.drain() {
            rows.entry(id).or_default().slots = Some(kept);
        }
        for (id, len) in journal.mob_lengths.drain() {
            rows.entry(id).or_default().length = Some(len);
        }
        for (id, kept) in journal.mob_health.drain() {
            rows.entry(id).or_default().health = Some(kept);
        }
        for (id, body) in rows {
            if !has_body(level, id)
                && let Some(&(target, arrived)) = travelled_ids.get(&id)
            {
                carried.push((target, arrived, body));
            } else {
                apply_body_rows(level, &mut self.server.died, &catalog, id, body);
            }
        }
        for (join, kept) in journal.item_entities.drain() {
            if let Some(index) = level.entities.dropped.locate(join) {
                kept.restore(&mut level.entities.dropped[index]);
            }
        }
        let general = &mut level.entities.general.rows;
        for (join, kept) in journal.general_entities.drain() {
            if let Some(index) = general.locate(join) {
                let row = &mut general[index];
                if let Some(velocity) = kept.velocity {
                    row.core.velocity = velocity;
                }
                if let Some(rotation) = kept.rotation {
                    row.rotation = rotation;
                }
                if let Some(fall_distance) = kept.fall_distance {
                    row.fall_distance = fall_distance;
                }
            }
        }
        for (join, kept) in journal.orbs.drain() {
            if let Some(i) = level.entities.orbs.locate(join) {
                let orb = &mut level.entities.orbs[i];
                (orb.value, orb.count, orb.age) = kept;
            }
        }
        out
    }

    /// Level-held attachment maps and chunk marks, put back after the entities that left forgot theirs.
    fn restore_level_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        journal: &mut LevelJournal,
        out: &mut Restored,
    ) {
        let key = journal.key;
        let Some(PhysicalLevel { level, .. }) = self.server.levels.0.physical_level(lp, key) else {
            return;
        };
        for (holder, kept) in journal.attachments.drain() {
            match holder {
                Holder::Entity(id) => {
                    if let Some(map) = self.common.entity_attachments.get_mut(&id) {
                        map.replace_contents(kept.contents);
                        if !kept.indexed {
                            map.unbind_index();
                            out.slot_resets.push(id);
                        }
                    }
                }
                holder => {
                    if let Ok(map) =
                        super::mod_api_host::world_attachments(&mut level.world, holder)
                    {
                        map.replace_contents(kept.contents);
                        if !kept.indexed {
                            map.unbind_index();
                        }
                    }
                }
            }
        }
        for (chunk, mark) in journal.chunk_marks.drain() {
            level.world.modified.restore(chunk, mark);
        }
        for id in std::mem::take(&mut out.slot_resets) {
            if let Some(id) = std::num::NonZeroU32::new(id) {
                self.with_resident_slot(lp, &key.dim.key(), id, |slot| {
                    *slot = Default::default();
                });
            }
        }
    }

    /// What an abort restores outside any level: players, menus, scoreboard, streams and the scripted journals.
    fn restore_global(&mut self, lp: &mut crate::game::server_side::ServerTurn, frame: &mut Frame) {
        for (window, drag) in std::mem::take(&mut frame.mount_drags) {
            self.restore_mount_drag(window, drag);
        }
        let mut native_menu_slots = std::mem::take(&mut frame.native_menu_slots);
        if let Some(host) = self.server.lan.as_mut() {
            for ((conn, owner), kept) in std::mem::take(&mut frame.stations) {
                if let Some(menus) = host.menus.get_mut(&conn)
                    && menus.station.id() == owner
                    && menus
                        .station
                        .as_ref()
                        .is_some_and(|s| s.window == kept.window)
                {
                    menus.station.restore(Some(kept));
                }
            }
            for (generation, kept) in std::mem::take(&mut frame.menu_clicks) {
                if let Some(i) = host.hub.guests.connection_index(kept.conn)
                    && host.hub.guests[i].menu_generation == generation
                    && host.hub.guests[i].menu.is_some()
                {
                    host.hub.guests.update(i, |g| {
                        let menu = g.menu.as_mut().unwrap();
                        menu.drag = kept.drag;
                        menu.craft = kept.craft;
                        menu.slot_changed_seen = kept.slot_changed_seen;
                    });
                    let owner = host.menus.entry(kept.conn).or_default();
                    owner.owned_menu = kept.owned;
                    owner.crafting.machine.restore(kept.machine);
                    owner.slot_places = kept.places;
                }
            }
            use sunrise_sim::lan::menu::NativeMenuEvent;
            if !native_menu_slots.is_empty() {
                for event in &mut host.hub.native_menu_events {
                    if let NativeMenuEvent::Closed {
                        generation,
                        owned_slots,
                        ..
                    } = event
                        && !owned_slots.is_empty()
                        && let Some(before) = native_menu_slots.remove(generation)
                    {
                        *owned_slots = before;
                    }
                }
            }
            let menus = &frame.menus;
            let mut grids = Vec::new();
            host.hub.guests.update_all(|g| {
                if let Some(kept) = menus.get(&g.conn).filter(|_| g.placed) {
                    grids.push((g.player, kept.craft_grid.clone()));
                }
                if g.placed
                    && g.menu.is_some()
                    && let Some(before) = native_menu_slots.remove(&g.menu_generation)
                {
                    g.native_menu = before;
                }
            });
            let mut players =
                ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl);
            for (key, grid) in grids {
                *players
                    .parts(key)
                    .expect("a placed guest has a record")
                    .craft2 = grid;
            }
        }
        for (body, kept) in std::mem::take(&mut frame.player_attachments) {
            self.restore_player_attachments(lp, body, kept);
        }
        for (body, kept) in std::mem::take(&mut frame.player_health) {
            let target = if self.acting_player_body(lp) == body {
                Some(sunrise_gameplay_common::game::commands_common::Target::Player)
            } else if let PlayerBodyKey::Guest(conn) = body {
                Some(sunrise_gameplay_common::game::commands_common::Target::Guest(conn))
            } else {
                None
            };
            if let Some(target) = target {
                self.for_player(lp, target, |g, lp| {
                    if let Some(player) = lp.common.pl.player.as_mut() {
                        player.health.data = kept.data;
                        player.events.truncate(kept.events_len);
                        player.health.dead = kept.dead;
                    }
                    if let Some((conn, canceled, time)) = kept.guest
                        && g.server.players.actor_conn() == Some(conn)
                        && g.server
                            .lan
                            .as_ref()
                            .is_some_and(|host| host.hub.guests.connection_index(conn).is_some())
                    {
                        lp.pl.death.death_canceled = canceled;
                        lp.pl.death.death_time = time;
                    }
                });
            }
        }
        crate::game::server_side::decision_engine_server::rollback_in(
            std::mem::take(&mut frame.actions),
            self,
        );
        crate::game::server_side::lan_trade_decisions_server::rollback_trade_journal(
            lp,
            std::mem::take(&mut frame.trades),
            self,
        );
        if let Some(saved) = frame.board.take() {
            self.common.score.board.restore(saved);
            self.sync_score_registries();
        }
        for (owner, kept) in std::mem::take(&mut frame.ender_items) {
            match self.player_storage_home(owner) {
                Some(PlayerStorageHome::Game) => lp.pl.ender_items = kept,
                Some(PlayerStorageHome::Guest(index)) => {
                    self.stored_record(owner, index).server.ender_items = kept;
                }
                None => {}
            }
        }
        for (owner, kept) in std::mem::take(&mut frame.player_extra) {
            match self.player_storage_home(owner) {
                Some(PlayerStorageHome::Game) => lp.pl.data.persistent = kept,
                Some(PlayerStorageHome::Guest(index)) => {
                    self.stored_data(lp, owner, index).persistent = kept;
                }
                None => {}
            }
        }
        for ((owner, book), (_, kept)) in std::mem::take(&mut frame.player_books) {
            let key = book.as_str().to_owned();
            match self.player_storage_home(owner) {
                Some(PlayerStorageHome::Game) => {
                    lp.pl.data.recipe_book.custom.restore(key, kept);
                }
                Some(PlayerStorageHome::Guest(index)) => {
                    self.stored_data(lp, owner, index)
                        .recipe_book
                        .custom
                        .restore(key, kept);
                }
                None => {}
            }
        }
        for (owner, kept) in std::mem::take(&mut frame.players) {
            match self.player_storage_home(owner) {
                Some(PlayerStorageHome::Game) => {
                    lp.common.pl.inventory = kept.inventory;
                    lp.common.pl.armor = kept.armor;
                    lp.common.pl.offhand = kept.offhand;
                    lp.common.pl.equipment = kept.equipment;
                    lp.common.pl.carried = kept.carried;
                }
                Some(PlayerStorageHome::Guest(index)) => {
                    let record = self.stored_record(owner, index);
                    record.common.inventory = kept.inventory;
                    record.common.armor = kept.armor;
                    record.common.offhand = kept.offhand;
                    record.common.equipment = kept.equipment;
                    record.common.carried = kept.carried;
                }
                None => {}
            }
        }
        if let Some(sequences) = frame.rand_sequences.take() {
            self.server.rand_sequences = sequences;
        }
    }

    /// Identity of the player body currently swapped into `Game`.
    pub(in crate::game) fn acting_player_body(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> PlayerBodyKey {
        if let Some(conn) = self.server.players.actor_conn() {
            return PlayerBodyKey::Guest(conn);
        }
        if let Some(uuid) = self.server.players.actor_uuid()
            && let Some(conn) = self
                .server
                .lan
                .as_ref()
                .and_then(|host| host.hub.holder_guest(uuid, lp.common.lv.dim().id()))
                .map(|guest| guest.conn)
        {
            return PlayerBodyKey::Guest(conn);
        }
        PlayerBodyKey::Host
    }

    /// Resolves which player body `attachment_slot(Holder::Player(uuid), _)` addresses now.
    pub(in crate::game) fn attachment_player_body(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: u128,
    ) -> Option<PlayerBodyKey> {
        if self.server.players.actor_uuid() == Some(uuid) {
            return Some(self.acting_player_body(lp));
        }
        self.attachment_player_connection(lp, uuid)
            .map(PlayerBodyKey::Guest)
    }

    /// Restore a player body's attachment map directly wherever that exact body's state lives now.
    pub(in crate::game) fn restore_player_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        body: PlayerBodyKey,
        kept: KeptAttachments,
    ) {
        let map = if self.acting_player_body(lp) == body {
            Some(&mut lp.common.pl.player_attachments)
        } else if let PlayerBodyKey::Guest(conn) = body
            && !self.server.players.conn_in_action(conn)
        {
            self.server
                .lan
                .as_mut()
                .and_then(|host| host.hub.guests.attachments_mut(conn))
        } else {
            None
        };
        if let Some(map) = map {
            map.replace_contents(kept.contents);
            if !kept.indexed {
                map.unbind_index();
            }
        }
    }

    pub(in crate::game) fn server_tx_run_after(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        after: After,
    ) {
        match after {
            After::BlockEntityRemoved(effects) => {
                self.apply_removed_block_entity_effects(lp, effects)
            }
            After::DispenseEvent(id, (x, y, z), data) => {
                self.server_level_event_at(lp, id, [x, y, z], data)
            }
            After::Payload(payload) => payload.publish(),
            After::Packet(..) | After::ClientMenuClose { .. } => {
                debug_assert!(!self.is_logical_server(), "client-only transaction effect");
            }
            After::Block(_) | After::BulkBlocks(..) | After::ConnectionCell(..) => {}
            After::RecipeBookSettings(owner, player, book, before) => {
                let key = book.as_str();
                let flags = match self.player_storage_home(owner) {
                    Some(PlayerStorageHome::Game) => lp.pl.data.recipe_book.custom.get(key),
                    Some(PlayerStorageHome::Guest(index)) => self
                        .stored_data(lp, owner, index)
                        .recipe_book
                        .custom
                        .get(key),
                    None => return,
                };
                if flags != before.unwrap_or_default() {
                    self.publish_player_book_settings(lp, player, book, flags);
                }
            }
            After::PlayerRespawn(conn) => self.commit_player_respawn(lp, conn),
            After::Trade(effect) => self.commit_merchant_effect(lp, *effect),
            After::Composter(effects) => self.commit_composter_effects(lp, effects),
            After::FluidWrite(written) => self.commit_fluid_write(lp, *written),
            After::FluidEffects(effects) => self.commit_fluid_effects(lp, *effects),
            After::DispenserDrop {
                pos,
                facing,
                spawn,
                play_events,
            } => {
                self.commit_dispensed(lp, pos, facing, *spawn, play_events);
            }
            After::DispenserFeedback { pos, facing, event } => {
                self.commit_dispense_feedback(lp, pos, facing, event);
            }
            After::LevelWrite(write) => self.commit_level_write(lp, *write),
            After::PlacementEffect(effect) => self.publish_placement_effect(lp, *effect),
            After::WitherPattern(found, cells) => {
                let _ = self.finish_wither_pattern(lp, found, &cells);
            }
            After::UpdatePlacedBlockEntity(pos, generation) => {
                if lp.common.lv.world.block_entities.generation(&pos) == Some(generation) {
                    self.block_entity_updated(lp, pos);
                }
            }
            After::BlockGameEvent(id, pos, who, state) => {
                self.post_block_game_event(lp, id, pos, who, Some(state));
            }
            After::DestroyBlockGameEvent {
                pos,
                state,
                breaker,
            } => {
                self.post_destroy_block_game_event(lp, pos, state, breaker);
            }
            After::BlockDropSpawns(items, orbs) => self.publish_block_spawns(lp, items, orbs),
            After::Changed(pos) => self.container_changed(lp, pos),
            After::ChangedWithoutHook(pos) => self.container_changed_without_hook(lp, pos),
            After::ChangedHolder { holder, silent } => {
                if !silent && let Some(queue) = &mut self.common.transactions.quick_move_notices {
                    queue.push(QuickMoveNotice {
                        dim: lp.common.lv.dim(),
                        holder,
                    });
                } else {
                    self.publish_holder_changed(lp, holder, silent);
                }
            }
            After::MenuOpen(conn, identity, open) => {
                let open = open
                    .downcast::<crate::game::server_side::native_menus::PendingMenuOpen>()
                    .unwrap_or_else(|_| panic!("invalid staged menu open payload"));
                self.publish_menu_open(lp, conn, identity, open);
            }
            After::GuestMenu(conn, effects) => self.publish_guest_menu_effects(lp, conn, *effects),
            After::PersonalSidebar(conn, contents) => {
                if contents.is_some() {
                    self.load_scoreboard();
                }
                let board = &self.common.score.board;
                if let Some(host) = &mut self.server.lan {
                    host.hub.update_guest(conn, |guest| {
                        guest.set_personal_sidebar(board, contents.map(|contents| *contents));
                    });
                }
            }
            After::MountEquipment {
                level,
                id,
                at,
                sound,
                equips,
            } => {
                let ran = self.in_level_key(lp, level, |game, lp| {
                    if let Some((sound, center)) = sound {
                        assert!(
                            game.is_logical_server(),
                            "After::MountEquipment is server-only"
                        );
                        game.server_play_sound(&sound, center, 1.0, 1.0);
                    }
                    game.mob_equip_event(lp, id, at, equips);
                });
                if ran.is_none() {
                    log::warn!("Sunrise: a mount's equip effect found its level gone");
                }
            }
            After::MenuClick(reply) => self.publish_menu_click(lp, *reply),
            After::MenuPlacesNotice(conn, uuid, window) => {
                self.queue_menu_places_notice(conn, uuid, window);
            }
            After::FurnaceMenu(effects) => self.publish_furnace_menu_effects(lp, *effects),
            After::StoreCartItems(pos) => self.common.store_cart_items(&mut lp.common, pos),
            After::BackedMenuClick(conn, uuid, menu, window) => {
                self.publish_backed_menu_click(lp, conn, uuid, menu, window);
            }
            After::BreakProgress(breaker, pos, progress) => {
                self.server_destroy_block_progress(lp, breaker, pos, progress);
            }
            After::Biome(key) => {
                self.commit_biome_columns(lp, &std::collections::HashSet::from([key]), &[key]);
            }
            After::Effect(effect) => match effect {
                DeferredEffect::CustomStat {
                    player,
                    key,
                    amount,
                } => {
                    self.native_as_player(lp, player, |g, lp| g.award_custom_stat(lp, key, amount));
                }
                DeferredEffect::ItemStat {
                    player,
                    stat,
                    item,
                    amount,
                } => {
                    self.native_as_player(lp, player, |g, lp| {
                        g.award_stat(lp, stat, &item, amount)
                    });
                }
                DeferredEffect::Sound {
                    sound,
                    at,
                    volume,
                    pitch,
                } => {
                    assert!(
                        self.is_logical_server(),
                        "DeferredEffect::Sound is server-only"
                    );
                    self.server_play_sound(sound, at, volume, pitch);
                }
                DeferredEffect::RestoreStatistics(player, values) => {
                    self.restore_player_statistics(lp, player, *values);
                }
                DeferredEffect::ChangeAdvancement {
                    player,
                    id,
                    criterion,
                    grant,
                } => {
                    self.apply_deferred_advancement_change(
                        lp,
                        player,
                        &id,
                        criterion.as_deref(),
                        grant,
                    );
                }
            },
            After::Drop(pos, stack) => {
                self.spawn_item(lp, stack, pos.map(|p| f64::from(p) + 0.5), [0.0; 3], 10);
            }
            After::GivePickup {
                uuid,
                level,
                prototype,
            } => {
                self.native_as_player(lp, uuid, |g, lp| {
                    let ran = g.in_level_key(lp, level, move |g, lp| g.give_pickup(lp, prototype));
                    if ran.is_none() {
                        log::warn!("Sunrise: a pickup effect found its level gone");
                    }
                });
            }
            After::InventoryTrigger(uuid) => {
                self.native_as_player(lp, uuid, |g, lp| g.check_inventory_trigger(lp));
            }
            After::GrindstoneEvent(pos) => self.server_level_event_at(lp, 1042, pos, 0),
            After::StationContent(conn, owner, window) => {
                if self
                    .server
                    .lan
                    .as_ref()
                    .and_then(|host| host.menus.get(&conn))
                    .is_some_and(|menus| {
                        menus.station.id() == owner
                            && menus.station.as_ref().is_some_and(|s| s.window == window)
                    })
                {
                    self.lan_send_station(lp, conn);
                }
            }
            After::GiveRest {
                uuid,
                rest,
                owner,
                level,
                eye,
            } => {
                let mut rest = Some(rest);
                self.native_as_player(lp, uuid, |g, lp| {
                    g.in_level_or_here(lp, level, |g, lp| {
                        if let Some(rest) = rest.take() {
                            g.give_remainder(lp, rest, owner);
                        }
                    });
                });
                if let Some(rest) = rest {
                    self.in_level_or_here(lp, level, |g, lp| {
                        g.give_remainder_unheld(lp, rest, owner, eye);
                    });
                }
            }
            After::PlayerEquip(uuid, slot, stack) => {
                self.native_as_player(lp, uuid, |g, lp| {
                    g.player_equipped(lp, &slot, stack.as_ref());
                    g.apply_equipment(lp);
                });
            }
            After::PlayerDrop(uuid, stack) => {
                self.native_as_player(lp, uuid, |g, lp| {
                    g.drop_plain(lp, stack);
                });
            }
            After::Spawn(at, stack) => self.spawn_item(lp, stack, at, [0.0; 3], 10),
            After::Emptied(id) => {
                let emptied = lp
                    .common
                    .lv
                    .entities
                    .dropped
                    .iter()
                    .position(|e| e.core.id == id && e.stack.count == 0);
                if let Some(i) = emptied {
                    self.remove_dropped(lp, i);
                }
            }
            After::EquipmentSync(id) => {
                if let Some(mob) = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter_mut()
                    .find(|m| m.core.id == id && !m.removed)
                {
                    mob.needs_sync = true;
                }
            }
            After::Equip {
                at,
                sound,
                equips,
                who,
            } => {
                let ctx = self.who_context(lp, Some(sunrise_sim::mobs::Who::Mob(who)), None);
                self.equip_item_effects(lp, at, sound, equips, ctx);
            }
        }
    }

    /// Entity `id` is leaving this level with `map` inside a transaction: its index rows stay until the root closes.
    pub(in crate::game) fn defer_departure(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        map: Option<&mut sunrise_mod_runtime::attachments::Attachments>,
    ) {
        use crate::game::entity_residency::SlotAccess;
        let lifetime = std::num::NonZeroU32::new(id)
            .map(|id| self.with_resident_slot(lp, &lp.common.lv.dim().key(), id, std::mem::take))
            .and_then(|access| match access {
                SlotAccess::Done(lifetime) => Some(lifetime),
                _ => None,
            })
            .unwrap_or_default();
        let registration = map.and_then(|map| map.take_index_binding());
        if let Some(frame) = self.common.transactions.last_mut() {
            frame.departed.push(entities::Departure {
                lifetime,
                registration,
            });
        }
    }

    /// The step `next` of the queue of the commit at `index`, with the entities never to join; a removal step gives one removal at a time.
    fn commit_step(
        &mut self,
        index: usize,
        next: usize,
        run: bool,
    ) -> Option<(entities::Step, Vec<u32>)> {
        let commit = self.common.transactions.committing.get_mut(index)?;
        let step = match commit.queue.get_mut(next)? {
            entities::Step::Tell(announcement) => entities::Step::Tell(*announcement),
            entities::Step::Remove(removals) if run && !removals.is_empty() => {
                entities::Step::Remove(vec![removals[0]])
            }
            entities::Step::Remove(_) => entities::Step::Remove(Vec::new()),
        };
        Some((step, commit.removed.clone()))
    }

    /// Drops the removal at the head of step `next` once it has run, so an unwind still finds it queued.
    fn settle_first_removal(&mut self, index: usize, next: usize) {
        if let Some(commit) = self.common.transactions.committing.get_mut(index)
            && let Some(entities::Step::Remove(removals)) = commit.queue.get_mut(next)
            && !removals.is_empty()
        {
            removals.remove(0);
        }
    }

    /// Publish an item spawned by `preRemoveSideEffects` before returning to the block write.
    pub(in crate::game) fn flush_removal_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        watch: u32,
    ) -> bool {
        let key = LevelKey::of(&lp.common.lv);
        let Some(index) = self
            .common
            .transactions
            .committing
            .iter()
            .rposition(|commit| commit.level == key && commit.state != TellState::Sealed)
        else {
            return self.native_joins_flush(lp, false, watch);
        };
        self.tell_commit_joins(lp, index);
        let removed = self.common.transactions.committing[index].removed.clone();
        self.flush_joins(lp, false, watch, &removed, Some(JoinSeq::latest()))
    }

    fn tell_commit_joins(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
    ) -> usize {
        let mut next = 0;
        while let Some((step, removed)) = self.commit_step(index, next, false) {
            next += 1;
            if let entities::Step::Tell(announcement) = step
                && announcement.is_join()
            {
                self.tell_announcement(lp, announcement, &removed);
            }
        }
        next
    }

    /// Tells every join first, as the queue grows, then the remaining steps in order, until the queue is empty.
    fn tell_commit(&mut self, lp: &mut crate::game::server_side::ServerTurn, index: usize) {
        let joined = self.tell_commit_joins(lp, index);
        let mut next = 0;
        while let Some((step, removed)) = self.commit_step(index, next, true) {
            match step {
                entities::Step::Tell(announcement) if next < joined && announcement.is_join() => {}
                entities::Step::Tell(announcement) => {
                    self.tell_announcement(lp, announcement, &removed)
                }
                entities::Step::Remove(removals) if removals.is_empty() => {}
                entities::Step::Remove(removals) => {
                    self.remove_committed(lp, index, removals);
                    self.settle_first_removal(index, next);
                    continue;
                }
            }
            next += 1;
        }
        if let Some(commit) = self.common.transactions.committing.get_mut(index) {
            commit.state = TellState::Sealed;
        }
    }

    fn tell_announcement(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        announcement: entities::Announcement,
        removed: &[u32],
    ) {
        match announcement {
            entities::Announcement::Joins {
                loaded_from_disk,
                through,
            } => {
                self.flush_joins(lp, loaded_from_disk, 0, removed, Some(through));
            }
            entities::Announcement::FreshJoin { handle, id } => {
                if !removed.contains(&id) {
                    self.admit_fresh_join(lp, handle, id);
                }
            }
            entities::Announcement::Left(id) => self.entity_left_now(lp, id),
            entities::Announcement::Leaves => {
                self.native_removals_flush(lp);
                self.leaves_now(lp);
            }
        }
    }

    /// Marks `id` as the entity being removed by the commit at `index`; the mark it replaced.
    fn set_removing(&mut self, index: usize, id: Option<u32>) -> Option<u32> {
        let commit = self.common.transactions.committing.get_mut(index)?;
        std::mem::replace(&mut commit.removing, id)
    }

    /// Runs the removals a commit holds, as a removal outside a transaction does.
    fn remove_committed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        removals: Vec<entities::Removal>,
    ) {
        for removal in removals {
            match removal {
                entities::Removal::Mob { id, killed } => {
                    if killed {
                        self.mob_removal_effects(lp, id);
                    }
                    self.finish_mob_removal(lp, id);
                }
                entities::Removal::Other(entity) | entities::Removal::Kill(entity) => {
                    let outer = self.set_removing(index, Some(entity.id()));
                    if let Some(target) = self.native_entity_target(lp, entity) {
                        if matches!(removal, entities::Removal::Kill(_)) {
                            self.kill_target_in_level(lp, target);
                        } else {
                            self.remove_target_now(lp, entity, target);
                        }
                    }
                    self.set_removing(index, outer);
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl crate::game::ServerGame<'_> {
    pub fn test_ender_items<'a>(
        &self,
        lp: &'a crate::game::server_side::ServerTurn,
    ) -> &'a [Option<sunrise_items::items::ItemStack>] {
        &lp.pl.ender_items
    }
    pub fn test_lan_guest_swaps(&self) -> Vec<u32> {
        let mut conns: Vec<u32> = self.server.players.stack_conns().collect();
        conns.reverse();
        conns
    }
    pub fn test_clear_hopper(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: (i32, i32, i32),
    ) {
        lp.lv.hoppers.remove(&pos);
    }
    pub fn test_attachment_slot<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
        access: mod_api::AttachmentAccess,
    ) -> std::result::Result<&'a mut mod_api::Attachments, mod_api::AttachmentError> {
        self.attachment_slot(lp, holder, access)
    }
}

use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::player_equip::PlayerEquipGameExt2 as _;

use sunrise_gameplay_common::game::resident_state::ResidentStateGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::SharedGameExt1 as _;

use sunrise_world::level::LevelAccess as _;
