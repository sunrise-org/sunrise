use std::{
    any::Any,
    fmt,
    sync::{Arc, Mutex},
};

use sunrise_core::{
    LevelKey,
    geometry::{Aabb, Vec3},
    nbt::Tag,
};
use sunrise_items::items::ItemStack;

use super::{
    base::RemovalReason,
    departures::DepartureMark,
    key::{EntityKey, Occupant},
    owner::DirectoryRow,
    section_index::SectionSeat,
    tags::{BodyUndoTags, TagUndoSlot},
};
use crate::{
    fast_hash::FxHashSet,
    lan::track::{LevelAtRest, ScopeSegment, TrackOutput, TrackerUndo},
};

pub use super::synced::identity::{CanonicalId, SlotIdentity};

pub const CAPTURE_SCAN_THRESHOLD: usize = 32;

pub enum HeapValue {
    String(String),
    OptString(Option<String>),
    Tag(Tag),
    OptTag(Option<Tag>),
    ItemStack(Box<ItemStack>),
    Value(Box<sunrise_protocol::entity_data::Value>),
    Any(Box<dyn Any + Send + Sync>),
}

impl HeapValue {
    pub fn into_any<T: 'static>(self) -> Result<Box<T>, Self> {
        match self {
            Self::Any(boxed) => boxed.downcast::<T>().map_err(Self::Any),
            other => Err(other),
        }
    }

    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        match self {
            Self::Any(boxed) => boxed.downcast_ref::<T>(),
            _ => None,
        }
    }
}

impl fmt::Debug for HeapValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(s) => f.debug_tuple("String").field(s).finish(),
            Self::OptString(s) => f.debug_tuple("OptString").field(s).finish(),
            Self::Tag(t) => f.debug_tuple("Tag").field(t).finish(),
            Self::OptTag(t) => f.debug_tuple("OptTag").field(t).finish(),
            Self::ItemStack(s) => f.debug_tuple("ItemStack").field(s).finish(),
            Self::Value(v) => f.debug_tuple("Value").field(v).finish(),
            Self::Any(_) => f.write_str("Any(..)"),
        }
    }
}

#[derive(Debug)]
pub enum SlotSnapshot {
    Inline([u8; 16]),
    Heap(HeapValue),
    Identified {
        value: HeapValue,
        identity: SlotIdentity,
    },
}

impl SlotSnapshot {
    #[inline]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self::Inline(bytes)
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        let mut buf = [0u8; 16];
        buf[0] = v;
        Self::Inline(buf)
    }

    #[inline]
    pub const fn from_i8(v: i8) -> Self {
        Self::from_u8(v as u8)
    }

    #[inline]
    pub const fn from_bool(v: bool) -> Self {
        Self::from_u8(v as u8)
    }

    #[inline]
    pub const fn from_i32(v: i32) -> Self {
        let b = v.to_le_bytes();
        let mut buf = [0u8; 16];
        buf[0] = b[0];
        buf[1] = b[1];
        buf[2] = b[2];
        buf[3] = b[3];
        Self::Inline(buf)
    }

    #[inline]
    pub const fn from_f32(v: f32) -> Self {
        Self::from_i32(v.to_bits() as i32)
    }

    #[inline]
    pub const fn as_inline(&self) -> Option<&[u8; 16]> {
        match self {
            Self::Inline(bytes) => Some(bytes),
            Self::Heap(_) | Self::Identified { .. } => None,
        }
    }

    #[inline]
    pub const fn identity(&self) -> Option<SlotIdentity> {
        match self {
            Self::Identified { identity, .. } => Some(*identity),
            Self::Inline(_) | Self::Heap(_) => None,
        }
    }
}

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureKey<O: Occupant> {
    Synced { at: O, slot: u8 },
    BodyTags { at: O },
}

#[derive(Debug)]
pub enum Inverse<O: Occupant> {
    Spawned {
        key: EntityKey,
        directory: Option<DirectoryRow>,
        seat: Option<SectionSeat>,
        ticked: bool,
    },
    Removed {
        key: EntityKey,
        was_reason: Option<RemovalReason>,
        directory: Option<DirectoryRow>,
        seat: Option<SectionSeat>,
        tick: Option<u32>,
        vehicle: Option<(O, u16)>,
        passengers: Vec<O>,
    },
    Moved {
        at: O,
        from_pos: Vec3,
        from_seat: Option<SectionSeat>,
        to_seat: Option<SectionSeat>,
    },
    Rode {
        rider: O,
        was: Option<(O, u16)>,
    },
    Ticking {
        o: O,
        was: Option<u32>,
    },
    Synced {
        at: O,
        slot: u8,
        was: SlotSnapshot,
        was_dirty: bool,
    },
    Derived {
        at: O,
        undo: DerivedUndo,
    },
    Tracker(TrackerUndo),
    BodyTags {
        at: O,
        was: BodyUndoTags,
    },
    RemovalFlag {
        key: EntityKey,
        was: Option<RemovalReason>,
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
            Self::Spawned { .. }
            | Self::Removed { .. }
            | Self::Moved { .. }
            | Self::Rode { .. }
            | Self::Ticking { .. }
            | Self::Derived { .. }
            | Self::Tracker(_)
            | Self::RemovalFlag { .. } => None,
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
    level: LevelKey,
    inverse: Vec<Inverse<O>>,
    scopes: Vec<ScopeFrame>,
    active_sets: Vec<Option<FxHashSet<CaptureKey<O>>>>,
    free_sets: Vec<FxHashSet<CaptureKey<O>>>,
    track_outputs: ScopeSegment,
    tag_scratch: TagCaptureScratch<O>,
}

impl<O: Occupant> LevelJournal<O> {
    pub fn new(level: LevelKey) -> Self {
        Self {
            level,
            inverse: Vec::new(),
            scopes: Vec::new(),
            active_sets: Vec::new(),
            free_sets: Vec::new(),
            track_outputs: ScopeSegment::new(),
            tag_scratch: TagCaptureScratch::new(),
        }
    }

    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.level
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

    pub fn begin_scope(
        &mut self,
        notices_start: usize,
        departures_mark: DepartureMark,
        removals_start: usize,
    ) -> usize {
        self.flush_pending_tag_undo();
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

    pub fn record_synced(&mut self, at: O, slot: u8, was: SlotSnapshot, was_dirty: bool) -> bool {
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

    pub fn record_tracker(&mut self, undo: TrackerUndo) {
        self.push_inverse(Inverse::Tracker(undo));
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
        self.flush_pending_tag_undo();
        let child = self.scopes.pop()?;
        if let Some(mut set) = self.active_sets.pop().flatten() {
            set.clear();
            self.free_sets.push(set);
        }
        if self.scopes.is_empty() {
            self.inverse.clear();
            let track_outputs = std::mem::take(&mut self.track_outputs);
            return Some(CommitOutcome::Root { track_outputs });
        }
        if child.capture_count == 0 {
            return Some(CommitOutcome::Nested);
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
        Some(CommitOutcome::Nested)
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
        Some(AbortedScope { frame, reversed })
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

impl<O: Occupant> fmt::Debug for LevelJournal<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LevelJournal")
            .field("level", &self.level)
            .field("depth", &self.scopes.len())
            .field("inverse_len", &self.inverse.len())
            .field("track_outputs_len", &self.track_outputs.len())
            .finish()
    }
}
