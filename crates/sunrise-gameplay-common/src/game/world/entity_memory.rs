use crate::game::commands_common::Target;
use std::collections::{HashMap, HashSet};
use sunrise_core::{geometry::Vec3, nbt::Tag};

/// What Sunrise remembers about loaded entities to save them faithfully.
#[derive(Default)]
pub struct EntityMemory {
    /// Leave notices this lifetime owes the mods (I-SET.6); retires with the level.
    pub departures: crate::game::departures::PendingDepartures,
    /// Runtime-only opt-outs from saving the entity as a root.
    pub transient: HashSet<u32>,
    /// Live entity (id, uuid) pairs tracked for scoreboard cleanup on destruction.
    pub scored_entities: Vec<(u32, [i32; 4])>,
    /// The compound each mob or item entity was loaded with.
    pub raw: HashMap<u32, Tag>,
    /// Destruction callbacks already consumed for geometry retained after removal.
    pub score_destroyed: HashSet<u32>,
    /// Mount notifications currently on the callback stack, keyed by object IDs.
    pub mount_notifications: HashSet<(u32, u32, bool)>,
    /// Deferred native removals already notified their passenger edges.
    pub notified_vehicle_removals: HashSet<u32>,
    /// Pre-removal effects in progress; the vehicle still resolves during these.
    pub preparing_vehicle_removals: HashSet<Target>,
    /// Vehicle destruction is logically visible before its passenger callbacks.
    pub destroying_vehicles: HashSet<Target>,
    /// Bodies that set `Entity.syncPosition` this tick, cleared after tracking.
    pub sync_body_position: HashSet<u32>,
    /// Entities that set `Entity.needsSync` this tick, cleared after tracking.
    pub needs_sync_entities: HashSet<u32>,
    /// Entities that set `Entity.syncVelocity` this tick, cleared after tracking.
    pub sync_velocity_entities: HashSet<u32>,
    /// `Entity.noPhysics` a native mod wrote for a kind whose struct keeps no field for it, never saved.
    pub no_physics: HashMap<u32, bool>,
    /// `Entity.pistonDeltas` and `pistonDeltasGameTime` for entities whose struct keeps no field for it.
    pub piston_movement: HashMap<u32, sunrise_world::piston_movement::PistonMovement>,
    /// Entities of types Sunrise does not simulate, kept per chunk and written back unchanged.
    pub unknown: HashMap<(i32, i32), Vec<Tag>>,
    /// Entity sections loaded before their terrain for a save; owned until unload so a save can clear a departed row.
    pub hidden_entity_sections: HashSet<(i32, i32)>,
    /// Columns whose old entity record the last `prepare_entity_save` could not read; they stay untouched.
    pub unreadable_entity_sections: usize,
    /// The compound of orbs, arrows, falling blocks, tridents, crystals and the dragon as loaded, found again by type and position.
    pub anon: HashMap<(String, [u64; 3]), (Vec3, Tag)>,
    /// UUIDs of the vehicles `restore_saved_vehicle` brought in from the player's file, so chunk copies spawn no second one.
    pub restored: HashSet<[i32; 4]>,
    /// Entities a native mod kept out of the level (`native_entity_join_level`), so `/summon` can fail as vanilla's refused add does.
    pub joins_canceled: u32,
    /// The inclusive `EntityId` watermark mods were told of joins through (`Announcement::Joins`).
    pub joined_through: u32,
    /// The entities mods were told of and that have not left since: id, type, and whether the last leave sweep saw it.
    pub live: Vec<(u32, String, bool)>,
    /// Entities a native mod removed (`entity_discard`): gone for every lookup from the call on, swept at the next departure sweep.
    pub removals: Vec<Target>,
    pub dragon_death_canceled: Option<HashSet<[i32; 4]>>,
    pub entity_metadata_on_disk: bool,
}

impl EntityMemory {
    /// Moves object-owned save state with entity `id` to `destination`.
    pub fn move_object_to(&mut self, id: u32, destination: &mut Self) {
        if let Some(&(_, uuid)) = self.scored_entities.iter().find(|&&(e, _)| e == id) {
            self.untrack_scored(id);
            destination.track_scored(id, uuid);
        }
        if let Some(raw) = self.raw.remove(&id) {
            destination.raw.insert(id, raw);
        }
        if self.transient.remove(&id) {
            destination.transient.insert(id);
        }
        if self.score_destroyed.remove(&id) {
            destination.score_destroyed.insert(id);
        }
    }

    /// Starts or refreshes scoreboard-cleanup tracking of entity `id` under `uuid`.
    pub fn track_scored(&mut self, id: u32, uuid: [i32; 4]) {
        match self.scored_entities.iter_mut().find(|(e, _)| *e == id) {
            Some(entry) => entry.1 = uuid,
            None => self.scored_entities.push((id, uuid)),
        }
    }

    /// Stops scoreboard-cleanup tracking of entity `id`.
    pub fn untrack_scored(&mut self, id: u32) {
        self.scored_entities.retain(|&(e, _)| e != id);
    }

    /// Restores the raw record a spawn overwrote, or removes the one it added (`journal_anon`).
    pub fn put_back_anon(&mut self, (key, was): ((String, [u64; 3]), Option<(Vec3, Tag)>)) {
        match was {
            Some(record) => self.anon.insert(key, record),
            None => self.anon.remove(&key),
        };
    }
}

impl crate::game::CommonGame<'_> {
    /// The compound an entity was loaded with (and commands have edited).
    pub fn persist_raw<'a>(&self, lp: &'a crate::game::CommonTurn, id: u32) -> Option<&'a Tag> {
        lp.lv.persist.raw.get(&id)
    }
}
