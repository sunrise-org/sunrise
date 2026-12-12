use std::{
    fmt,
    sync::{Arc, Mutex},
};

use mod_api::EntityId;
use sunrise_core::{
    LevelKey,
    geometry::{Aabb, Vec3},
    nbt::Tag,
};

use super::{
    base::{BaseFlags, RemovalReason},
    codec::RetainedBranch,
    departures::DepartureMark,
    entity_store::PlayerSyncedBody,
    key::{EntityKey, Occupant},
    level_lifetime::{LevelInstance, LevelLifetime, LevelPin},
    owner::{DirectoryRow, PartAlias},
    riding::{RideState, RideUndo},
    section_index::SectionSeat,
    synced::write::{SyncedJournalSink, SyncedSnapshotValue, SyncedUndoEntry},
    tags::{BodyUndoTags, TagUndoSlot},
};
use crate::{
    fast_hash::FxHashSet,
    lan::{
        player_record::PlayerBody,
        track::{LevelAtRest, ScopeSegment, TrackOutput, TrackerUndo, lifecycle::TrackerScopeSink},
    },
};

pub use super::synced::identity::{CanonicalId, SlotIdentity};

pub const CAPTURE_SCAN_THRESHOLD: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DerivedUndo {
    Bounds {
        width: f32,
        height: f32,
        eye_height: f32,
        aabb: Aabb,
    },
    PositionCodecBase(Vec3),
    LatchFlags(u32),
    Position(Vec3),
    DragonPartBounds {
        part: u8,
        aabb: Aabb,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnsyncedBaseSnapshot {
    pub velocity: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fall_distance: f64,
    pub fire_ticks: i32,
    pub portal_cooldown: i32,
    pub tick_count: u32,
    pub flags: BaseFlags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsyncedBodySnapshot {
    Mob { ai_cooldown: u32 },
    Dragon { ai_cooldown: u32 },
    Item { pickup_delay: i16 },
    Display { interpolation_ticks: i32 },
    Cloud { wait_time: i32 },
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnsyncedPlayerSnapshot {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub portal_cooldown: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureKey<O: Occupant> {
    Synced { at: O, slot: u8 },
    BodyTags { at: O },
    UnsyncedBase { key: EntityKey },
    UnsyncedBody { key: EntityKey },
    UnsyncedPlayer { body: PlayerBody },
    PlayerUnknownNbt { body: PlayerBody },
    PlayerRetained { body: PlayerBody },
}

#[derive(Debug)]
pub enum Inverse<O: Occupant> {
    Spawned {
        key: EntityKey,
        directory: Option<DirectoryRow>,
        part_aliases: Vec<(EntityId, PartAlias)>,
        seat: Option<SectionSeat>,
        ticked: bool,
    },
    Removed {
        key: EntityKey,
        was_reason: Option<RemovalReason>,
        directory: Option<DirectoryRow>,
        seat: Option<SectionSeat>,
        tick: Option<u32>,
    },
    Moved {
        at: O,
        from_pos: Vec3,
        from_seat: Option<SectionSeat>,
        to_seat: Option<SectionSeat>,
    },
    Rode(RideUndo<O>),
    RideState {
        vehicle: O,
        was: Option<RideState>,
    },
    Ticking {
        o: O,
        was: Option<u32>,
    },
    Synced {
        at: O,
        slot: u8,
        was: SyncedSnapshotValue,
        was_dirty: bool,
    },
    Derived {
        at: O,
        undo: DerivedUndo,
    },
    Tracker(TrackerUndo<PlayerBody>),
    BodyTags {
        at: O,
        was: BodyUndoTags,
    },
    RemovalFlag {
        key: EntityKey,
        was: Option<RemovalReason>,
    },
    BaseSnapshot {
        key: EntityKey,
        before: UnsyncedBaseSnapshot,
    },
    BodySnapshot {
        key: EntityKey,
        before: UnsyncedBodySnapshot,
    },
    PlayerBaseSnapshot {
        body: PlayerBody,
        before: UnsyncedPlayerSnapshot,
    },
    PlayerUnknownNbt {
        body: PlayerBody,
        before: Vec<(String, Tag)>,
    },
    PlayerRetained {
        body: PlayerBody,
        before: Vec<RetainedBranch<EntityId>>,
    },
    PlayerBodyRegistered {
        body: PlayerBody,
    },
    PlayerBodyUnregistered {
        body: PlayerBody,
        data: Box<PlayerSyncedBody>,
    },
}

impl<O: Occupant> Inverse<O> {
    #[inline]
    pub const fn capture_key(&self) -> Option<CaptureKey<O>> {
        match self {
            Self::Synced { at, slot, .. } => Some(CaptureKey::Synced {
                at: *at,
                slot: *slot,
            }),
            Self::BodyTags { at, .. } => Some(CaptureKey::BodyTags { at: *at }),
            Self::BaseSnapshot { key, .. } => Some(CaptureKey::UnsyncedBase { key: *key }),
            Self::BodySnapshot { key, .. } => Some(CaptureKey::UnsyncedBody { key: *key }),
            Self::PlayerBaseSnapshot { body, .. } => {
                Some(CaptureKey::UnsyncedPlayer { body: *body })
            }
            Self::PlayerUnknownNbt { body, .. } => {
                Some(CaptureKey::PlayerUnknownNbt { body: *body })
            }
            Self::PlayerRetained { body, .. } => Some(CaptureKey::PlayerRetained { body: *body }),
            Self::Spawned { .. }
            | Self::Removed { .. }
            | Self::Moved { .. }
            | Self::Rode(_)
            | Self::RideState { .. }
            | Self::Ticking { .. }
            | Self::Derived { .. }
            | Self::Tracker(_)
            | Self::RemovalFlag { .. }
            | Self::PlayerBodyRegistered { .. }
            | Self::PlayerBodyUnregistered { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeFrame {
    pub inverse_start: usize,
    pub notices_start: usize,
    pub departures_mark: DepartureMark,
    pub removals_start: usize,
    pub track_output_start: usize,
    pub capture_count: usize,
    pub using_set: bool,
}

#[derive(Debug)]
pub enum CommitOutcome {
    Nested,
    Root { track_outputs: ScopeSegment },
}

#[derive(Debug)]
pub struct AbortedScope<O: Occupant> {
    pub frame: ScopeFrame,
    pub reversed: Vec<Inverse<O>>,
    pub released_pin: Option<LevelPin>,
}

struct TagCaptureScratch<O> {
    taken: bool,
    target: Option<O>,
    captured: Arc<Mutex<Option<BodyUndoTags>>>,
    sink: Box<dyn FnMut(BodyUndoTags) + Send + Sync>,
}

impl<O> TagCaptureScratch<O> {
    fn new() -> Self {
        let captured = Arc::new(Mutex::new(None));
        let sink_slot = Arc::clone(&captured);
        let sink: Box<dyn FnMut(BodyUndoTags) + Send + Sync> = Box::new(move |undo| {
            *sink_slot.lock().expect("tag capture scratch poisoned") = Some(undo);
        });
        Self {
            taken: false,
            target: None,
            captured,
            sink,
        }
    }
}

pub struct LevelJournal<O: Occupant> {
    level: LevelLifetime,
    pin: Option<LevelPin>,
    inverse: Vec<Inverse<O>>,
    scopes: Vec<ScopeFrame>,
    active_sets: Vec<Option<FxHashSet<CaptureKey<O>>>>,
    free_sets: Vec<FxHashSet<CaptureKey<O>>>,
    track_outputs: ScopeSegment,
    tag_scratch: TagCaptureScratch<O>,
}

impl<O: Occupant> LevelJournal<O> {
    pub fn new(level: LevelLifetime) -> Self {
        Self {
            level,
            pin: None,
            inverse: Vec::new(),
            scopes: Vec::new(),
            active_sets: Vec::new(),
            free_sets: Vec::new(),
            track_outputs: ScopeSegment::new(),
            tag_scratch: TagCaptureScratch::new(),
        }
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.level
    }

    #[inline]
    pub const fn instance(&self) -> LevelInstance {
        self.level.instance
    }

    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.level.key
    }

    #[inline]
    pub fn held_pin(&self) -> Option<&LevelPin> {
        self.pin.as_ref()
    }

    #[inline]
    pub fn is_pinned(&self) -> bool {
        self.pin.is_some()
    }

    #[inline]
    pub fn depth(&self) -> usize {
        self.scopes.len()
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        !self.scopes.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inverse.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inverse.is_empty()
    }

    #[inline]
    pub fn inverse(&self) -> &[Inverse<O>] {
        &self.inverse
    }

    #[inline]
    pub fn scopes(&self) -> &[ScopeFrame] {
        &self.scopes
    }

    #[inline]
    pub fn current_frame(&self) -> Option<&ScopeFrame> {
        self.scopes.last()
    }

    #[inline]
    pub fn track_outputs(&self) -> &ScopeSegment {
        &self.track_outputs
    }

    #[inline]
    pub fn level_at_rest(&self) -> Option<LevelAtRest> {
        LevelAtRest::assert_at_rest(self.depth())
    }

    pub fn pooled_set_count(&self) -> usize {
        self.free_sets.len()
    }

    pub fn begin_scope_pinned(
        &mut self,
        notices_start: usize,
        departures_mark: DepartureMark,
        removals_start: usize,
        pin: LevelPin,
    ) -> usize {
        self.begin_scope_inner(notices_start, departures_mark, removals_start, Some(pin))
    }

    pub fn begin_nested_scope(
        &mut self,
        notices_start: usize,
        departures_mark: DepartureMark,
        removals_start: usize,
    ) -> usize {
        assert!(self.is_open(), "nested scope requires an open root scope");
        self.begin_scope_inner(notices_start, departures_mark, removals_start, None)
    }

    fn begin_scope_inner(
        &mut self,
        notices_start: usize,
        departures_mark: DepartureMark,
        removals_start: usize,
        pin: Option<LevelPin>,
    ) -> usize {
        self.flush_pending_tag_undo();
        if let Some(pin) = pin {
            assert_eq!(
                pin.lifetime(),
                self.level,
                "journal pin must match exact level lifetime"
            );
            if self.pin.is_none() {
                self.pin = Some(pin);
            }
        }
        let frame = ScopeFrame {
            inverse_start: self.inverse.len(),
            notices_start,
            departures_mark,
            removals_start,
            track_output_start: self.track_outputs.mark(),
            capture_count: 0,
            using_set: false,
        };
        self.scopes.push(frame);
        self.active_sets.push(None);
        self.scopes.len()
    }

    pub fn is_captured_in_current(&mut self, key: CaptureKey<O>) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let start = self.scopes[scope_idx].inverse_start;
        self.scope_has_captured_in_range(scope_idx, start, key)
    }

    pub fn push_inverse(&mut self, inverse: Inverse<O>) {
        self.flush_pending_tag_undo();
        if !self.is_open() {
            return;
        }
        if let Some(key) = inverse.capture_key() {
            let scope_idx = self.scopes.len() - 1;
            let start = self.scopes[scope_idx].inverse_start;
            if self.scope_has_captured_in_range(scope_idx, start, key) {
                return;
            }
            self.inverse.push(inverse);
            self.register_capture_in_scope(scope_idx, key);
        } else {
            self.inverse.push(inverse);
        }
    }

    pub fn record_synced(
        &mut self,
        at: O,
        slot: u8,
        was: SyncedSnapshotValue,
        was_dirty: bool,
    ) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let key = CaptureKey::Synced { at, slot };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, key) {
            return false;
        }
        self.inverse.push(Inverse::Synced {
            at,
            slot,
            was,
            was_dirty,
        });
        self.register_capture_in_scope(scope_idx, key);
        true
    }

    pub fn record_derived(&mut self, at: O, undo: DerivedUndo) {
        self.push_inverse(Inverse::Derived { at, undo });
    }

    pub fn record_rode(&mut self, undo: RideUndo<O>) {
        self.push_inverse(Inverse::Rode(undo));
    }

    pub fn record_ride_state(&mut self, vehicle: O, was: Option<RideState>) {
        self.push_inverse(Inverse::RideState { vehicle, was });
    }

    pub fn record_tracker(&mut self, undo: TrackerUndo<PlayerBody>) {
        self.push_inverse(Inverse::Tracker(undo));
    }

    pub fn record_base_snapshot(&mut self, key: EntityKey, before: UnsyncedBaseSnapshot) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let capture = CaptureKey::UnsyncedBase { key };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, capture) {
            return false;
        }
        self.inverse.push(Inverse::BaseSnapshot { key, before });
        self.register_capture_in_scope(scope_idx, capture);
        true
    }

    pub fn record_body_snapshot(&mut self, key: EntityKey, before: UnsyncedBodySnapshot) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let capture = CaptureKey::UnsyncedBody { key };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, capture) {
            return false;
        }
        self.inverse.push(Inverse::BodySnapshot { key, before });
        self.register_capture_in_scope(scope_idx, capture);
        true
    }

    pub fn record_player_base_snapshot(
        &mut self,
        body: PlayerBody,
        before: UnsyncedPlayerSnapshot,
    ) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let capture = CaptureKey::UnsyncedPlayer { body };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, capture) {
            return false;
        }
        self.inverse
            .push(Inverse::PlayerBaseSnapshot { body, before });
        self.register_capture_in_scope(scope_idx, capture);
        true
    }

    pub fn record_player_unknown_nbt(
        &mut self,
        body: PlayerBody,
        before: Vec<(String, Tag)>,
    ) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let capture = CaptureKey::PlayerUnknownNbt { body };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, capture) {
            return false;
        }
        self.inverse
            .push(Inverse::PlayerUnknownNbt { body, before });
        self.register_capture_in_scope(scope_idx, capture);
        true
    }

    pub fn record_player_retained(
        &mut self,
        body: PlayerBody,
        before: Vec<RetainedBranch<EntityId>>,
    ) -> bool {
        self.flush_pending_tag_undo();
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let capture = CaptureKey::PlayerRetained { body };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, capture) {
            return false;
        }
        self.inverse.push(Inverse::PlayerRetained { body, before });
        self.register_capture_in_scope(scope_idx, capture);
        true
    }

    pub fn record_body_tags(&mut self, at: O, was: BodyUndoTags) -> bool {
        self.flush_pending_tag_undo();
        self.record_body_tags_inner(at, was)
    }

    fn record_body_tags_inner(&mut self, at: O, was: BodyUndoTags) -> bool {
        let Some(scope_idx) = self.scopes.len().checked_sub(1) else {
            return false;
        };
        let key = CaptureKey::BodyTags { at };
        let start = self.scopes[scope_idx].inverse_start;
        if self.scope_has_captured_in_range(scope_idx, start, key) {
            return false;
        }
        self.inverse.push(Inverse::BodyTags { at, was });
        self.register_capture_in_scope(scope_idx, key);
        true
    }

    pub fn push_track_output(&mut self, output: TrackOutput) {
        self.track_outputs.push(output);
    }

    pub fn has_synced_capture(&mut self, at: O) -> bool {
        self.flush_pending_tag_undo();
        self.inverse
            .iter()
            .any(|inv| matches!(inv, Inverse::Synced { at: target, .. } if *target == at))
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        let (outcome, _released_pin) = self.commit_scope_keep_pin()?;
        Some(outcome)
    }

    pub(super) fn commit_scope_keep_pin(&mut self) -> Option<(CommitOutcome, Option<LevelPin>)> {
        self.flush_pending_tag_undo();
        let child = self.scopes.pop()?;
        if let Some(mut set) = self.active_sets.pop().flatten() {
            set.clear();
            self.free_sets.push(set);
        }
        if self.scopes.is_empty() {
            self.inverse.clear();
            let track_outputs = std::mem::take(&mut self.track_outputs);
            let released_pin = self.pin.take();
            return Some((CommitOutcome::Root { track_outputs }, released_pin));
        }
        if child.capture_count == 0 {
            return Some((CommitOutcome::Nested, None));
        }
        let parent_idx = self.scopes.len() - 1;
        let parent_start = self.scopes[parent_idx].inverse_start;
        let child_records: Vec<Inverse<O>> = self.inverse.drain(child.inverse_start..).collect();
        for record in child_records {
            if let Some(key) = record.capture_key() {
                if self.scope_has_captured_in_range(parent_idx, parent_start, key) {
                    continue;
                }
                self.inverse.push(record);
                self.register_capture_in_scope(parent_idx, key);
            } else {
                self.inverse.push(record);
            }
        }
        Some((CommitOutcome::Nested, None))
    }

    pub fn abort_scope(&mut self) -> Option<AbortedScope<O>> {
        self.flush_pending_tag_undo();
        let frame = self.scopes.pop()?;
        if let Some(mut set) = self.active_sets.pop().flatten() {
            set.clear();
            self.free_sets.push(set);
        }
        self.track_outputs.truncate(frame.track_output_start);
        let reversed: Vec<Inverse<O>> = self.inverse.drain(frame.inverse_start..).rev().collect();
        let released_pin = self.scopes.is_empty().then(|| self.pin.take()).flatten();
        Some(AbortedScope {
            frame,
            reversed,
            released_pin,
        })
    }

    pub(super) fn prepare_tag_slot(&mut self, at: O) -> Option<TagUndoSlot<'_>> {
        self.flush_pending_tag_undo();
        if !self.is_open() {
            return None;
        }
        let already = self.is_captured_in_current(CaptureKey::BodyTags { at });
        self.tag_scratch.taken = already;
        self.tag_scratch.target = Some(at);
        Some(TagUndoSlot::new(
            &mut self.tag_scratch.taken,
            &mut self.tag_scratch.sink,
        ))
    }

    pub(crate) fn flush_pending_tag_undo(&mut self) {
        let pending = self
            .tag_scratch
            .captured
            .lock()
            .expect("tag capture scratch poisoned")
            .take();
        let target = self.tag_scratch.target.take();
        if let (Some(at), Some(was)) = (target, pending) {
            self.record_body_tags_inner(at, was);
        }
    }

    fn scope_has_captured_in_range(
        &self,
        scope_idx: usize,
        start: usize,
        key: CaptureKey<O>,
    ) -> bool {
        if let Some(ref set) = self.active_sets[scope_idx] {
            return set.contains(&key);
        }
        self.inverse[start..]
            .iter()
            .any(|inv| inv.capture_key() == Some(key))
    }

    fn register_capture_in_scope(&mut self, scope_idx: usize, key: CaptureKey<O>) {
        self.scopes[scope_idx].capture_count += 1;
        if let Some(ref mut set) = self.active_sets[scope_idx] {
            set.insert(key);
            return;
        }
        if self.scopes[scope_idx].capture_count > CAPTURE_SCAN_THRESHOLD {
            let mut set = self.free_sets.pop().unwrap_or_default();
            let start = self.scopes[scope_idx].inverse_start;
            for inv in &self.inverse[start..] {
                if let Some(k) = inv.capture_key() {
                    set.insert(k);
                }
            }
            self.active_sets[scope_idx] = Some(set);
            self.scopes[scope_idx].using_set = true;
        }
    }
}

impl<O: Occupant> SyncedJournalSink<O> for LevelJournal<O> {
    fn is_open(&self) -> bool {
        LevelJournal::is_open(self)
    }

    fn already_captured(&mut self, occupant: O, slot: u8) -> bool {
        self.is_captured_in_current(CaptureKey::Synced { at: occupant, slot })
    }

    fn record_undo(&mut self, entry: SyncedUndoEntry<O>) {
        self.record_synced(entry.occupant, entry.slot, entry.was, entry.was_dirty);
    }
}

impl<O: Occupant> TrackerScopeSink<PlayerBody> for LevelJournal<O> {
    fn record_tracker_undo(&mut self, undo: TrackerUndo<PlayerBody>) {
        self.record_tracker(undo);
    }

    fn push_track_output(&mut self, output: TrackOutput) {
        LevelJournal::push_track_output(self, output);
    }
}

impl<O: Occupant> fmt::Debug for LevelJournal<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LevelJournal")
            .field("level", &self.level)
            .field("pinned", &self.pin.is_some())
            .field("depth", &self.scopes.len())
            .field("inverse_len", &self.inverse.len())
            .field("track_outputs_len", &self.track_outputs.len())
            .finish()
    }
}
