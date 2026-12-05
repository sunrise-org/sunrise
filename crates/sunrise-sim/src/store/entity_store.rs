use sunrise_core::{
    LevelKey,
    geometry::{Aabb, Vec3},
};
use sunrise_world::entity_move::MoverType;

use mod_api::{EntityId, EntityTypeKey};

use super::{
    barrier::{BarrierActive, StoreBarrier},
    base::{EntityBase, RemovalReason, SyncedBase},
    cold::ColdBase,
    column::{Column, OccupantKey, SlotColumn},
    departures::{DepartureEvent, Departures, LiveRecord},
    journal::{CommitOutcome, DerivedUndo, Inverse, LevelJournal, SlotSnapshot},
    key::{EntityKey, Occupant},
    move_gate::{MoveGate, MoveOutcome, MoveRecord},
    owner::{DirectoryClash, DirectoryRow, EntityDirectory},
    section_index::{SectionIndex, SectionSeat, section_for_position},
    tags::LiveTagsMut,
    tick_list::{TickList, TickWalk},
};
use crate::lan::track::{LevelAtRest, TrackOutput, TrackerUndo};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Notice<O: Occupant> {
    Joined {
        at: O,
        id: EntityId,
        kind: EntityTypeKey,
    },
    Left {
        at: O,
        id: EntityId,
        reason: RemovalReason,
    },
    Moved {
        at: O,
        from: Vec3,
        to: Vec3,
        section_changed: bool,
    },
    Rode {
        rider: O,
        vehicle: Option<O>,
    },
    Ticking {
        at: O,
        active: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Notices<O: Occupant> {
    staged: Vec<Notice<O>>,
    released: Vec<Notice<O>>,
}

impl<O: Occupant> Default for Notices<O> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O: Occupant> Notices<O> {
    pub const fn new() -> Self {
        Self {
            staged: Vec::new(),
            released: Vec::new(),
        }
    }

    #[inline]
    pub fn mark(&self) -> usize {
        self.staged.len()
    }

    pub fn push_staged(&mut self, notice: Notice<O>) {
        self.staged.push(notice);
    }

    pub fn push_released(&mut self, notice: Notice<O>) {
        self.released.push(notice);
    }

    pub fn abort_to(&mut self, mark: usize) {
        self.staged.truncate(mark);
    }

    pub fn release_at_root_commit(&mut self) {
        self.released.append(&mut self.staged);
    }

    #[inline]
    pub fn staged(&self) -> &[Notice<O>] {
        &self.staged
    }

    #[inline]
    pub fn released(&self) -> &[Notice<O>] {
        &self.released
    }

    pub fn drain_released(&mut self) -> std::vec::Drain<'_, Notice<O>> {
        self.released.drain(..)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionReport {
    pub base_slots: usize,
    pub cold_slots: usize,
    pub bounds_slots: usize,
    pub section_tombstones: usize,
    pub tick_entries: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovedEntity {
    pub key: EntityKey,
    pub id: EntityId,
    pub kind: EntityTypeKey,
    pub reason: RemovalReason,
    pub seat: Option<SectionSeat>,
    pub tick: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
struct PendingRemoval {
    key: EntityKey,
    directory: Option<DirectoryRow>,
}

#[derive(Debug)]
pub struct EntityStore<O: Occupant> {
    level: LevelKey,
    bases: Column<EntityBase>,
    cold: SlotColumn<ColdBase>,
    bounds: SlotColumn<Aabb>,
    sections: SectionIndex<O>,
    tick_list: TickList<O>,
    directory: EntityDirectory,
    departures: Departures,
    notices: Notices<O>,
    journal: LevelJournal<O>,
    barrier: StoreBarrier,
    pending_removals: Vec<PendingRemoval>,
    tracker_stream: Vec<TrackOutput>,
}

impl<O: Occupant> EntityStore<O> {
    pub fn new(level: LevelKey) -> Self {
        Self {
            level,
            bases: Column::new(),
            cold: SlotColumn::new(),
            bounds: SlotColumn::new(),
            sections: SectionIndex::new(),
            tick_list: TickList::new(),
            directory: EntityDirectory::default(),
            departures: Departures::default(),
            notices: Notices::new(),
            journal: LevelJournal::new(level),
            barrier: StoreBarrier::new(),
            pending_removals: Vec::new(),
            tracker_stream: Vec::new(),
        }
    }

    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.level
    }

    #[inline]
    pub fn view(&self) -> StoreView<'_, O> {
        StoreView { store: self }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bases.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bases.is_empty()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        self.bases.get(key)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        self.cold.get(key)
    }

    #[inline]
    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        self.bounds.get(key).copied()
    }

    #[inline]
    pub fn sections(&self) -> &SectionIndex<O> {
        &self.sections
    }

    #[inline]
    pub fn tick_list(&self) -> &TickList<O> {
        &self.tick_list
    }

    #[inline]
    pub fn directory(&self) -> &EntityDirectory {
        &self.directory
    }

    #[inline]
    pub fn departures(&self) -> &Departures {
        &self.departures
    }

    #[inline]
    pub fn departures_mut(&mut self) -> &mut Departures {
        &mut self.departures
    }

    #[inline]
    pub fn notices(&self) -> &Notices<O> {
        &self.notices
    }

    #[inline]
    pub fn notices_mut(&mut self) -> &mut Notices<O> {
        &mut self.notices
    }

    #[inline]
    pub fn journal(&self) -> &LevelJournal<O> {
        &self.journal
    }

    #[inline]
    pub fn barrier(&self) -> &StoreBarrier {
        &self.barrier
    }

    #[inline]
    pub fn level_at_rest(&self) -> Option<LevelAtRest> {
        self.journal.level_at_rest()
    }

    #[inline]
    pub fn tracker_stream(&self) -> &[TrackOutput] {
        &self.tracker_stream
    }

    pub fn drain_tracker_stream(&mut self) -> std::vec::Drain<'_, TrackOutput> {
        self.tracker_stream.drain(..)
    }

    pub fn begin_tick_walk(&mut self) -> TickWalk {
        self.barrier.acquire_walk();
        self.tick_list.begin_walk_raw()
    }

    pub fn next_tick_occupant(&self, walk: &mut TickWalk) -> Option<O> {
        self.tick_list.next_in_walk(walk)
    }

    pub fn end_tick_walk(&mut self, _walk: TickWalk) {
        self.barrier.release_walk();
    }
}

impl<O: OccupantKey> EntityStore<O> {
    #[inline]
    pub fn section_of(&self, o: O) -> Option<SectionSeat> {
        self.sections.section_of(o)
    }

    pub fn edit(&mut self) -> Edit<'_, O> {
        Edit {
            store: self,
            opened_scopes: 0,
        }
    }

    pub fn edit_scoped(&mut self) -> Edit<'_, O> {
        self.begin_scope();
        Edit {
            store: self,
            opened_scopes: 1,
        }
    }

    pub fn begin_scope(&mut self) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_scope(notices_start, departures_mark, removals_start)
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        let outcome = self.journal.commit_scope()?;
        self.barrier.release_journal();
        if let CommitOutcome::Root { mut track_outputs } = outcome {
            let pending: Vec<PendingRemoval> = std::mem::take(&mut self.pending_removals);
            for item in pending {
                if let Some(row) = item.directory {
                    self.directory.remove_exact(row);
                }
                self.bases.remove(item.key, &self.barrier);
                self.cold.remove(item.key);
                self.bounds.remove(item.key);
            }
            self.departures.release_at_root_commit();
            self.notices.release_at_root_commit();
            track_outputs.drain_into(&mut self.tracker_stream);
            return Some(CommitOutcome::Root { track_outputs });
        }
        Some(outcome)
    }

    pub fn abort_scope(&mut self) -> Option<Vec<Inverse<O>>> {
        let mut external = Vec::new();
        if !self.abort_scope_with(|inv| external.push(inv)) {
            return None;
        }
        Some(external)
    }

    pub fn abort_scope_with(&mut self, mut apply_external: impl FnMut(Inverse<O>)) -> bool {
        let Some(aborted) = self.journal.abort_scope() else {
            return false;
        };
        self.notices.abort_to(aborted.frame.notices_start);
        self.departures.abort_to(aborted.frame.departures_mark);
        self.pending_removals.truncate(aborted.frame.removals_start);
        for inv in aborted.reversed {
            match inv {
                Inverse::Spawned {
                    key,
                    directory,
                    seat,
                    ticked,
                } => {
                    let o = O::from_entity_key(key);
                    if ticked {
                        self.tick_list.undo_add(o);
                    }
                    if let Some(s) = seat {
                        self.sections.undo_insert(o, s);
                    }
                    if let Some(row) = directory {
                        self.directory.remove_exact(row);
                    }
                    self.bases.remove(key, &self.barrier);
                    self.cold.remove(key);
                    self.bounds.remove(key);
                }
                Inverse::Removed {
                    key,
                    was_reason,
                    seat,
                    tick,
                    ..
                } => {
                    let o = O::from_entity_key(key);
                    if let Some(base) = self.bases.get_mut(key) {
                        base.set_removal_raw(was_reason);
                    }
                    if let Some(s) = seat {
                        self.sections.undo_remove(o, s);
                    }
                    if let Some(t) = tick {
                        self.tick_list.undo_remove(o, t);
                    }
                }
                Inverse::Moved {
                    at,
                    from_pos,
                    from_seat,
                    to_seat,
                } => {
                    if let Some(key) = at.entity_key()
                        && let Some(base) = self.bases.get_mut(key)
                    {
                        base.set_position_raw(from_pos);
                    }
                    if let (Some(from), Some(to)) = (from_seat, to_seat) {
                        self.sections.undo_move(at, from, to);
                    }
                }
                Inverse::Ticking { o, was } => {
                    self.tick_list.undo_tick(o, was);
                }
                Inverse::BodyTags { at, was } => {
                    if let Some(key) = at.entity_key()
                        && let Some(cold) = self.cold.get_mut(key)
                    {
                        cold.tags = was.0;
                    } else {
                        apply_external(Inverse::BodyTags { at, was });
                    }
                }
                Inverse::RemovalFlag { key, was } => {
                    if let Some(base) = self.bases.get_mut(key) {
                        base.set_removal_raw(was);
                    }
                }
                Inverse::Derived {
                    at,
                    undo:
                        DerivedUndo::Bounds {
                            width,
                            height,
                            eye_height,
                            aabb,
                        },
                } => {
                    if let Some(key) = at.entity_key() {
                        self.bounds.insert(key, aabb);
                    } else {
                        apply_external(Inverse::Derived {
                            at,
                            undo: DerivedUndo::Bounds {
                                width,
                                height,
                                eye_height,
                                aabb,
                            },
                        });
                    }
                }
                Inverse::Derived {
                    at,
                    undo: DerivedUndo::Position(pos),
                } => {
                    if let Some(key) = at.entity_key()
                        && let Some(base) = self.bases.get_mut(key)
                    {
                        base.set_position_raw(pos);
                    } else {
                        apply_external(Inverse::Derived {
                            at,
                            undo: DerivedUndo::Position(pos),
                        });
                    }
                }
                other @ (Inverse::Synced { .. }
                | Inverse::Rode { .. }
                | Inverse::Tracker(_)
                | Inverse::Derived { .. }) => {
                    apply_external(other);
                }
            }
        }
        self.barrier.release_journal();
        true
    }

    pub fn compact(&mut self) -> Result<CompactionReport, BarrierActive> {
        self.barrier.check_compact()?;
        let base_slots = self.bases.compact(&self.barrier)?;
        let cold_slots = self.cold.compact(&self.barrier)?;
        let bounds_slots = self.bounds.compact(&self.barrier)?;
        let section_tombstones = self.sections.compact(&self.barrier)?;
        let tick_entries = self.tick_list.compact(&self.barrier)?;
        Ok(CompactionReport {
            base_slots,
            cold_slots,
            bounds_slots,
            section_tombstones,
            tick_entries,
        })
    }
}

#[derive(Debug)]
pub struct StoreView<'a, O: Occupant> {
    store: &'a EntityStore<O>,
}

impl<O: Occupant> Copy for StoreView<'_, O> {}

impl<O: Occupant> Clone for StoreView<'_, O> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, O: Occupant> StoreView<'a, O> {
    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.store.level
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.store.bases.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.store.bases.is_empty()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&'a EntityBase> {
        self.store.bases.get(key)
    }

    #[inline]
    pub fn is_live(&self, key: EntityKey) -> bool {
        self.store.bases.get(key).is_some_and(|b| !b.is_removed())
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&'a ColdBase> {
        self.store.cold.get(key)
    }

    #[inline]
    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        self.store.bounds.get(key).copied()
    }

    #[inline]
    pub fn is_ticking(&self, o: O) -> bool {
        self.store.tick_list.contains(o)
    }

    #[inline]
    pub fn sections(&self) -> &'a SectionIndex<O> {
        &self.store.sections
    }

    #[inline]
    pub fn tick_list(&self) -> &'a TickList<O> {
        &self.store.tick_list
    }

    #[inline]
    pub fn directory(&self) -> &'a EntityDirectory {
        &self.store.directory
    }

    #[inline]
    pub fn barrier(&self) -> &'a StoreBarrier {
        &self.store.barrier
    }
}

impl<O: OccupantKey> StoreView<'_, O> {
    #[inline]
    pub fn section_of(&self, o: O) -> Option<SectionSeat> {
        self.store.sections.section_of(o)
    }
}

pub struct Edit<'a, O: OccupantKey> {
    store: &'a mut EntityStore<O>,
    opened_scopes: usize,
}

impl<'a, O: OccupantKey> Edit<'a, O> {
    #[inline]
    pub fn view(&self) -> StoreView<'_, O> {
        StoreView { store: self.store }
    }

    #[inline]
    pub fn is_journal_open(&self) -> bool {
        self.store.journal.is_open()
    }

    #[inline]
    pub fn journal_depth(&self) -> usize {
        self.store.journal.depth()
    }

    pub fn begin_scope(&mut self) -> usize {
        let depth = self.store.begin_scope();
        self.opened_scopes += 1;
        depth
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        let outcome = self.store.commit_scope()?;
        self.opened_scopes = self.opened_scopes.saturating_sub(1);
        Some(outcome)
    }

    pub fn abort_scope(&mut self) -> Option<Vec<Inverse<O>>> {
        let res = self.store.abort_scope()?;
        self.opened_scopes = self.opened_scopes.saturating_sub(1);
        Some(res)
    }

    pub fn abort_scope_with(&mut self, apply_external: impl FnMut(Inverse<O>)) -> bool {
        let ok = self.store.abort_scope_with(apply_external);
        if ok {
            self.opened_scopes = self.opened_scopes.saturating_sub(1);
        }
        ok
    }

    pub fn spawn(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        ticking: bool,
    ) -> Result<EntityKey, DirectoryClash> {
        self.store.journal.flush_pending_tag_undo();
        let id = base.id;
        let kind = base.kind;
        let uuid = base.uuid_u128();
        let pos = base.position();
        if let Some(held) = self.store.directory.by_id(id) {
            return Err(DirectoryClash::Id(held));
        }
        if let Some(held) = self.store.directory.by_uuid(uuid) {
            return Err(DirectoryClash::Uuid(held));
        }
        let key = self.store.bases.alloc(base);
        if let Some(slot) = self.store.bases.get_mut(key) {
            slot.set_key(key);
        }
        self.store.cold.insert(key, cold);
        self.store.bounds.insert(key, bounds);
        let o = O::from_entity_key(key);
        let dir_row = o
            .as_server_occupant()
            .map(|at| DirectoryRow { id, uuid, at });
        if let Some(row) = dir_row {
            self.store
                .directory
                .insert(row)
                .expect("prechecked directory clash");
        }
        let seat = self.store.sections.insert(o, section_for_position(pos));
        let added_tick = ticking && self.store.tick_list.add(o);
        let notice = Notice::Joined { at: o, id, kind };
        if self.store.journal.is_open() {
            self.store.journal.push_inverse(Inverse::Spawned {
                key,
                directory: dir_row,
                seat: Some(seat),
                ticked: added_tick,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        Ok(key)
    }

    pub fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.remove_with_persistence(key, reason, reason.should_save())
    }

    pub fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.store.journal.flush_pending_tag_undo();
        let (id, kind, uuid, was_reason) = {
            let base = self.store.bases.get(key)?;
            if base.is_removed() {
                return None;
            }
            (base.id, base.kind, base.uuid_u128(), base.removal())
        };
        let o = O::from_entity_key(key);
        let dir_row = o
            .as_server_occupant()
            .map(|at| DirectoryRow { id, uuid, at });
        if let Some(base) = self.store.bases.get_mut(key) {
            base.set_removal_raw(Some(reason));
        }
        let seat = self.store.sections.remove(o, &self.store.barrier);
        let tick = self.store.tick_list.remove(o);
        let record = LiveRecord {
            id,
            kind,
            persistent,
        };
        let departure = if reason == RemovalReason::ChangedDimension {
            DepartureEvent::Transferred(record)
        } else {
            DepartureEvent::Removed(record)
        };
        let notice = Notice::Left { at: o, id, reason };
        if self.store.journal.is_open() {
            self.store.departures.stage(departure);
            self.store.notices.push_staged(notice);
            self.store.pending_removals.push(PendingRemoval {
                key,
                directory: dir_row,
            });
            self.store.journal.push_inverse(Inverse::Removed {
                key,
                was_reason,
                directory: dir_row,
                seat,
                tick,
                vehicle: None,
                passengers: Vec::new(),
            });
        } else {
            if let Some(row) = dir_row {
                self.store.directory.remove_exact(row);
            }
            self.store.departures.stage(departure);
            self.store.departures.release_at_root_commit();
            self.store.notices.push_released(notice);
            self.store.bases.remove(key, &self.store.barrier);
            self.store.cold.remove(key);
            self.store.bounds.remove(key);
        }
        Some(RemovedEntity {
            key,
            id,
            kind,
            reason,
            seat,
            tick,
        })
    }

    pub fn set_position(&mut self, at: O, to: Vec3) -> MoveOutcome {
        if !MoveGate::is_finite(to) {
            return MoveOutcome::Skipped;
        }
        let Some(key) = at.entity_key() else {
            return MoveOutcome::Missing;
        };
        let Some(from_pos) = self
            .store
            .bases
            .get(key)
            .filter(|b| !b.is_removed())
            .map(EntityBase::position)
        else {
            return MoveOutcome::Missing;
        };
        let delta = from_pos.vector_to(to);
        let mut gate = MoveGate::arm(MoverType::SelfMovement, delta);
        gate.resolve(delta, self.store.bounds.get(key).copied());
        self.apply_entity_move(at, key, from_pos, to, &gate)
    }

    pub fn move_entity(&mut self, at: O, gate: &MoveGate) -> MoveOutcome {
        if gate.skipped() {
            return MoveOutcome::Skipped;
        }
        let Some(key) = at.entity_key() else {
            return MoveOutcome::Missing;
        };
        let Some(from_pos) = self
            .store
            .bases
            .get(key)
            .filter(|b| !b.is_removed())
            .map(EntityBase::position)
        else {
            return MoveOutcome::Missing;
        };
        let to_pos = from_pos.add_vector(gate.resolved());
        if !MoveGate::is_finite(to_pos) {
            return MoveOutcome::Skipped;
        }
        self.apply_entity_move(at, key, from_pos, to_pos, gate)
    }

    fn apply_entity_move(
        &mut self,
        at: O,
        key: EntityKey,
        from_pos: Vec3,
        to_pos: Vec3,
        gate: &MoveGate,
    ) -> MoveOutcome {
        self.store.journal.flush_pending_tag_undo();
        if let Some(base) = self.store.bases.get_mut(key) {
            base.set_position_raw(to_pos);
        }
        let old_bounds = self.store.bounds.get(key).copied();
        if let Some(new_bounds) = gate.bounds() {
            self.store.bounds.insert(key, new_bounds);
            if self.store.journal.is_open()
                && let Some(was_aabb) = old_bounds
            {
                self.store.journal.record_derived(
                    at,
                    DerivedUndo::Bounds {
                        width: 0.0,
                        height: 0.0,
                        eye_height: 0.0,
                        aabb: was_aabb,
                    },
                );
            }
        }
        let from_seat = self.store.sections.section_of(at);
        let to_section = section_for_position(to_pos);
        let moved_seats = match from_seat {
            Some(from) if from.section != to_section => {
                self.store.sections.move_section(at, to_section)
            }
            _ => None,
        };
        let (record_from, record_to) = match moved_seats {
            Some((from, to)) => (Some(from), Some(to)),
            None => (from_seat, from_seat),
        };
        let section_changed = moved_seats.is_some();
        let notice = Notice::Moved {
            at,
            from: from_pos,
            to: to_pos,
            section_changed,
        };
        if self.store.journal.is_open() {
            let (undo_from, undo_to) = match moved_seats {
                Some((from, to)) => (Some(from), Some(to)),
                None => (None, None),
            };
            self.store.journal.push_inverse(Inverse::Moved {
                at,
                from_pos,
                from_seat: undo_from,
                to_seat: undo_to,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        MoveOutcome::Moved(MoveRecord {
            cause: gate.cause(),
            requested: gate.requested(),
            applied: gate.resolved(),
            from_pos,
            to_pos,
            from_section: record_from,
            to_section: record_to,
            bounds: gate.bounds().or(old_bounds),
            overridden: gate.overridden(),
        })
    }

    pub fn move_occupant_section(
        &mut self,
        at: O,
        from_pos: Vec3,
        to_pos: Vec3,
    ) -> Option<(SectionSeat, SectionSeat)> {
        self.store.journal.flush_pending_tag_undo();
        let to_section = section_for_position(to_pos);
        let moved = self.store.sections.move_section(at, to_section);
        let section_changed = moved.is_some();
        let notice = Notice::Moved {
            at,
            from: from_pos,
            to: to_pos,
            section_changed,
        };
        if self.store.journal.is_open() {
            let (undo_from, undo_to) = match moved {
                Some((from, to)) => (Some(from), Some(to)),
                None => (None, None),
            };
            self.store.journal.push_inverse(Inverse::Moved {
                at,
                from_pos,
                from_seat: undo_from,
                to_seat: undo_to,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        moved
    }

    pub fn set_ticking(&mut self, o: O, on: bool) -> bool {
        self.store.journal.flush_pending_tag_undo();
        let changed = if on {
            let added = self.store.tick_list.add(o);
            if added && self.store.journal.is_open() {
                self.store
                    .journal
                    .push_inverse(Inverse::Ticking { o, was: None });
            }
            added
        } else {
            let removed = self.store.tick_list.remove(o);
            if let Some(idx) = removed
                && self.store.journal.is_open()
            {
                self.store
                    .journal
                    .push_inverse(Inverse::Ticking { o, was: Some(idx) });
            }
            removed.is_some()
        };
        if changed {
            let notice = Notice::Ticking { at: o, active: on };
            if self.store.journal.is_open() {
                self.store.notices.push_staged(notice);
            } else {
                self.store.notices.push_released(notice);
            }
        }
        changed
    }

    pub fn seat_occupant(&mut self, at: O, pos: Vec3) -> SectionSeat {
        self.store.sections.insert(at, section_for_position(pos))
    }

    pub fn unseat_occupant(&mut self, at: O) -> Option<SectionSeat> {
        self.store.sections.remove(at, &self.store.barrier)
    }

    pub fn tags(&mut self, o: O) -> Option<LiveTagsMut<'_>> {
        let key = o.entity_key()?;
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        let undo = self.store.journal.prepare_tag_slot(o);
        let cold = self.store.cold.get_mut(key)?;
        Some(LiveTagsMut::new(&mut cold.tags, undo))
    }

    pub fn base_mut(&mut self, key: EntityKey) -> Option<&mut EntityBase> {
        let base = self.store.bases.get_mut(key)?;
        (!base.is_removed()).then_some(base)
    }

    pub fn base_pair_mut(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(&mut EntityBase, &mut EntityBase)> {
        let (ba, bb) = self.store.bases.get_pair_mut(a, b)?;
        (!ba.is_removed() && !bb.is_removed()).then_some((ba, bb))
    }

    pub fn cold_mut(&mut self, key: EntityKey) -> Option<&mut ColdBase> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.cold.get_mut(key)
    }

    pub fn synced_base(&self, key: EntityKey) -> Option<&SyncedBase> {
        self.store.bases.get(key).map(EntityBase::synced)
    }

    #[allow(dead_code)]
    pub(crate) fn synced_base_mut(&mut self, key: EntityKey) -> Option<&mut SyncedBase> {
        self.store.bases.get_mut(key).map(EntityBase::synced_mut)
    }

    #[allow(dead_code)]
    pub(crate) fn synced_base_and_cold_mut(
        &mut self,
        key: EntityKey,
    ) -> Option<(&mut SyncedBase, &mut ColdBase)> {
        let base = self.store.bases.get_mut(key)?;
        let cold = self.store.cold.get_mut(key)?;
        Some((base.synced_mut(), cold))
    }

    pub fn is_synced_captured(&mut self, at: O, slot: u8) -> bool {
        self.store
            .journal
            .is_captured_in_current(super::journal::CaptureKey::Synced { at, slot })
    }

    pub fn record_synced_inverse(
        &mut self,
        at: O,
        slot: u8,
        was: SlotSnapshot,
        was_dirty: bool,
    ) -> bool {
        self.store.journal.record_synced(at, slot, was, was_dirty)
    }

    pub fn record_derived_inverse(&mut self, at: O, undo: DerivedUndo) {
        self.store.journal.record_derived(at, undo);
    }

    pub fn record_rode_inverse(&mut self, rider: O, was: Option<(O, u16)>) {
        self.store
            .journal
            .push_inverse(Inverse::Rode { rider, was });
    }

    pub fn record_tracker_undo(&mut self, undo: TrackerUndo) {
        self.store.journal.record_tracker(undo);
    }

    pub fn emit_track_output(&mut self, output: TrackOutput) {
        if self.store.journal.is_open() {
            self.store.journal.push_track_output(output);
        } else {
            self.store.tracker_stream.push(output);
        }
    }

    pub fn push_notice(&mut self, notice: Notice<O>) {
        if self.store.journal.is_open() {
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
    }

    pub fn set_bounds(
        &mut self,
        at: O,
        width: f32,
        height: f32,
        eye_height: f32,
        new_aabb: Aabb,
    ) -> Option<Aabb> {
        let key = at.entity_key()?;
        let prev = self.store.bounds.insert(key, new_aabb);
        if self.store.journal.is_open()
            && let Some(aabb) = prev
        {
            self.store.journal.record_derived(
                at,
                DerivedUndo::Bounds {
                    width,
                    height,
                    eye_height,
                    aabb,
                },
            );
        }
        prev
    }

    pub fn flush(&mut self) {
        self.store.journal.flush_pending_tag_undo();
    }
}

impl<O: OccupantKey> Drop for Edit<'_, O> {
    fn drop(&mut self) {
        self.store.journal.flush_pending_tag_undo();
        while self.opened_scopes > 0 {
            self.store.abort_scope();
            self.opened_scopes -= 1;
        }
    }
}
