//! Idle mobs and items that stay bare while no client could pair with them (#10253).

use mod_api::EntityTypeKey;
use sunrise_level::fast_hash::FxHashMap;
use sunrise_sim::{
    lan::{
        PlayerBodies,
        entity::scaled_range,
        hub::{Hub, levels::HubLevelId},
        track::settings_for_kind,
    },
    store::key::EntityKey,
};

/// Per level, the idle entities the last tracking pass noted.
#[derive(Default)]
pub struct IdleStates {
    levels: FxHashMap<HubLevelId, Kept>, // LOOKUP
}

/// One level's idle entities in the order the last pass met them, with the pass being built and the viewers scratch.
#[derive(Default)]
struct Kept {
    pass: u32,
    keys: Vec<EntityKey>,
    places: Vec<Place>,
    next_keys: Vec<EntityKey>,
    next_places: Vec<Place>,
    viewers: Vec<(usize, [f64; 2], i32)>,
}

/// How many notes past the last one found a pass looks: entities that left since are skipped over.
const LOOK_AHEAD: usize = 4;

/// Where an entity is: position, rotation (yaw, pitch, head yaw), whether it is on the ground, and its velocity.
#[derive(Clone, Copy, PartialEq)]
pub struct Place {
    pub position: [f64; 3],
    pub rotation: (f32, f32, f32),
    pub on_ground: bool,
    pub velocity: [f64; 3],
}

/// The idle entities of one level, for one tracking pass.
pub struct IdlePass<'a> {
    kept: &'a mut Kept,
    last: bool,
    cursor: usize,
    now: u32,
    percent: i32,
    last_kind: Option<(EntityTypeKey, i32)>,
}

impl IdleStates {
    /// `level`'s idle entities, or None before its tracking ran or while a client tracks it from areas.
    pub fn pass(
        &mut self,
        hub: &Hub,
        level: HubLevelId,
        percent: i32,
        players: &impl PlayerBodies,
    ) -> Option<IdlePass<'_>> {
        let now = hub.tracking_ticks(level)?;
        let kept = self.levels.entry(level).or_default();
        if !hub.idle_viewers(level, players, &mut kept.viewers) {
            return None;
        }
        Some(IdlePass::new(kept, now, percent))
    }
}

impl<'a> IdlePass<'a> {
    fn new(kept: &'a mut Kept, now: u32, percent: i32) -> Self {
        kept.viewers
            .retain(|(_, [x, z], _)| x.is_finite() && z.is_finite());
        kept.viewers.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
        kept.next_keys.clear();
        kept.next_places.clear();
        Self {
            last: kept.pass.wrapping_add(1) == now,
            kept,
            cursor: 0,
            now,
            percent,
            last_kind: None,
        }
    }

    /// The type's tracking range in blocks, scaled as the tracker scales it.
    fn range(&mut self, kind: EntityTypeKey) -> i32 {
        match self.last_kind {
            Some((last, range)) if last == kind => range,
            _ => {
                let range = scaled_range(i32::from(settings_for_kind(kind).0), Some(self.percent));
                self.last_kind = Some((kind, range));
                range
            }
        }
    }

    /// Whether the idle entity `key` (protocol id `id`) of type `kind`, now at `at`, can be described bare; notes it either way.
    pub fn bare(
        &mut self,
        hub: &Hub,
        key: EntityKey,
        id: i32,
        kind: EntityTypeKey,
        at: &Place,
    ) -> bool {
        self.unchanged(key, kind, at, |i| hub.guests[i].tracker.is_tracking(id))
            && hub.riding.passengers(id).is_empty()
    }

    /// The place the last pass noted for `key`, if it is found where the pass's order says it would be.
    fn noted(&mut self, key: EntityKey) -> Option<Place> {
        let keys = &self.kept.keys;
        let end = keys.len().min(self.cursor + LOOK_AHEAD);
        let k = (self.cursor..end).find(|&k| keys[k] == key)?;
        self.cursor = k + 1;
        Some(self.kept.places[k])
    }

    /// Whether `key` is where the last pass left it and every client in its tracking range (`tracks` per guest row) already tracks it.
    fn unchanged(
        &mut self,
        key: EntityKey,
        kind: EntityTypeKey,
        at: &Place,
        tracks: impl Fn(usize) -> bool,
    ) -> bool {
        let noted = if self.last { self.noted(key) } else { None };
        self.kept.next_keys.push(key);
        self.kept.next_places.push(*at);
        if noted != Some(*at) {
            return false;
        }
        let range = self.range(kind);
        let reach = f64::from(range) + 1.0;
        let x = at.position[0];
        let viewers = &self.kept.viewers;
        let from = viewers.partition_point(|v| v.1[0] < x - reach);
        !viewers[from..]
            .iter()
            .take_while(|v| v.1[0] <= x + reach)
            .any(|&(i, [vx, vz], view)| {
                let range = f64::from(range.min(view));
                let (dx, dz) = (vx - at.position[0], vz - at.position[2]);
                dx * dx + dz * dz <= range * range && !tracks(i)
            })
    }

    /// This pass's notes replace the last one's: the entities it did not note left or tick again.
    pub fn finish(self) {
        let kept = self.kept;
        std::mem::swap(&mut kept.keys, &mut kept.next_keys);
        std::mem::swap(&mut kept.places, &mut kept.next_places);
        kept.pass = self.now;
    }
}
