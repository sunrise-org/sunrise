//! Entity tracking (ChunkMap.TrackedEntity / ServerEntity) for a level's clients.
use super::track::{
    self, Audience, ConnIncarnation, DataEntry, Delivery, General, LevelAtRest, PairingInputs,
    PairingSnapshot, SentState, TrackClock, TrackKey, TrackOrder, TrackOutput, TrackTag,
    TrackedRow, TrackerMap, TrackingView, ViewerCaps, encode_output_for_caps,
};
#[cfg(test)]
use super::track::{data_needs_split, project_data_entries};
use crate::lan::player_record::PlayerBody;
use crate::store::{entity_store::StoreTrackRead, section_index::section_for_position};
use mod_api::{__private::entity_types, EntityTypeKey};
use smallvec::SmallVec;
use std::sync::Arc;
use sunrise_mod_runtime::attachments::{AttachmentSyncInput, Holder as AttachmentHolder};
use sunrise_protocol::{
    buf::pack_degrees,
    general_entity,
    item::Stack,
    packets::configuration::CustomPayload,
    packets::play::{
        self, AddEntity, AttributeSnapshot, EntityPositionSync, MoveEntity, MoveEntityPos,
        MoveEntityPosRot, MoveEntityRot, PositionPath, RotateHead, SetEntityData, SetEntityLink,
        SetEntityMotion, SetEquipment, SetPassengers, UpdateAttributes, VecDelta,
    },
};

/// What the game says about one entity this tick.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityState {
    pub id: i32,
    pub uuid: u128,
    pub kind: EntityTypeKey,
    /// The mod-declared type id of a custom or general entity; None for a vanilla kind.
    pub custom_kind: Option<String>,
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    pub on_ground: bool,
    pub velocity: [f64; 3],
    /// NewMinecartBehavior steps drained since its last export; None selects the ordinary move packets.
    pub minecart_steps: Option<Vec<play::MinecartStep>>,
    /// ClientboundAddEntityPacket.data (item frame direction, block state ...).
    pub data: i32,
    /// The dirty synched data entries packed this tick (`SynchedEntityData.packDirty`).
    pub dirty_meta: Vec<DataEntry>,
    /// The non-default synched data now, which the row's pairing snapshot takes after a dirty pack.
    pub pairing_meta: Option<PairingSnapshot>,
    /// The attribute instances that changed since they were last sent (`AttributeMap.getAttributesToSync`).
    pub dirty_attributes: Vec<AttributeSnapshot>,
    /// EquipmentSlot ordinals (0 main hand ... 7 saddle) and their stacks.
    pub equipment: Vec<(u8, Option<Stack>)>,
    /// A living entity's client-syncable attribute instances, by registry id.
    pub attributes: Vec<AttributeSnapshot>,
    /// `Entity.getRequiresPrecisePosition`: moves are sent as full position syncs.
    pub precise: bool,
    /// `HappyGhast.setServerStillTimeout`: `precise` turning on sends a position sync at once.
    pub sync_when_precise: bool,
    /// `AbstractHurtingProjectile.accelerationPower`, sent with each velocity update; None for any other entity.
    pub acceleration: Option<f64>,
    /// `Entity.verticalCollision` of the last move.
    pub vertical_collision: bool,
    /// `Entity.horizontalCollision` of the last move.
    pub horizontal_collision: bool,
    /// `Entity.needsSync`: send its changes this tick, due or not.
    pub needs_sync: bool,
    /// `Entity.syncPosition`: a living entity bounced this tick and becomes a step of the next move.
    pub sync_position: bool,
    /// `Entity.syncVelocity` (`markHurt`): its motion goes to every tracker once its changes are sent.
    pub sync_velocity: bool,
    /// A `SteppedInterpolationTracker` entity (`LivingEntity`) sends stepped paths.
    pub stepped: bool,
    /// Outside `DistanceManager.inEntityTickingRange`: its changes are sent only if it changed section or needs sync.
    pub idle: bool,
    /// Where it is and none of its data: an idle entity no client can pair with this tick, never paired.
    pub bare: bool,
    /// `Leashable.getLeashHolder`: the entity holding its lead.
    pub leash: Option<i32>,
    /// `ServerPlayer.isSpectator`: only the clients of other spectators track it.
    pub spectator: bool,
    /// `ServerPlayer.getCamera() != this`: a spectator watching through another entity is shown to nobody.
    pub watching: bool,
    /// A player a native mod hid: only clients whose player has at least this permission level track it.
    pub hidden: Option<u8>,
    /// A native mod's live general row, introduced on `sunrise:general_entity` with its type's settings.
    pub general: Option<General>,
}

impl Default for EntityState {
    fn default() -> Self {
        Self {
            id: 0,
            uuid: 0,
            kind: entity_types::MARKER,
            custom_kind: None,
            position: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            head_yaw: 0.0,
            on_ground: false,
            velocity: [0.0; 3],
            minecart_steps: None,
            data: 0,
            dirty_meta: Vec::new(),
            pairing_meta: None,
            dirty_attributes: Vec::new(),
            equipment: Vec::new(),
            attributes: Vec::new(),
            precise: false,
            sync_when_precise: false,
            acceleration: None,
            vertical_collision: false,
            horizontal_collision: false,
            needs_sync: false,
            sync_position: false,
            sync_velocity: false,
            stepped: false,
            idle: false,
            bare: false,
            leash: None,
            spectator: false,
            watching: false,
            hidden: None,
            general: None,
        }
    }
}

impl EntityState {
    /// The entity `id` of type `kind` as a fresh state has it, keeping the vectors' allocations.
    pub fn reset(&mut self, id: i32, uuid: u128, kind: EntityTypeKey) {
        self.id = id;
        self.uuid = uuid;
        self.kind = kind;
        self.custom_kind = None;
        self.position = [0.0; 3];
        (self.yaw, self.pitch, self.head_yaw) = (0.0, 0.0, 0.0);
        self.on_ground = false;
        self.velocity = [0.0; 3];
        self.minecart_steps = None;
        self.data = 0;
        self.dirty_meta.clear();
        self.pairing_meta = None;
        self.dirty_attributes.clear();
        self.equipment.clear();
        self.attributes.clear();
        self.precise = false;
        self.sync_when_precise = false;
        self.acceleration = None;
        self.vertical_collision = false;
        self.horizontal_collision = false;
        self.needs_sync = false;
        self.sync_position = false;
        self.sync_velocity = false;
        self.stepped = false;
        self.idle = false;
        self.bare = false;
        self.leash = None;
        self.spectator = false;
        self.watching = false;
        self.hidden = None;
        self.general = None;
    }

    /// The registry id mods hear of this entity's type.
    fn registry_name(&self) -> Arc<str> {
        match &self.custom_kind {
            Some(custom) => Arc::from(custom.as_str()),
            None => Arc::from(
                crate::store::classes_generated::kind_spec(self.kind).map_or("", |spec| spec.id),
            ),
        }
    }
}

/// The states a level describes its entities with, kept from tick to tick:
/// each tick's are written over the last tick's in place, so the strings and
/// vectors in them are reused instead of being made and freed again for every
/// entity on every tick.
#[derive(Default)]
pub struct States {
    list: Vec<EntityState>,
    len: usize,
}

impl States {
    /// Start a new tick's states.
    pub fn clear(&mut self) {
        self.len = 0;
    }
    /// The next entity's state, reset (`EntityState::reset`).
    pub fn add(&mut self, id: i32, uuid: u128, kind: EntityTypeKey) -> &mut EntityState {
        if self.len == self.list.len() {
            self.list.push(EntityState::default());
        }
        let e = &mut self.list[self.len];
        self.len += 1;
        e.reset(id, uuid, kind);
        e
    }
    /// The next entity's state for a mod-declared type `custom_kind` built on `kind`.
    pub fn add_custom(
        &mut self,
        id: i32,
        uuid: u128,
        kind: EntityTypeKey,
        custom_kind: &str,
    ) -> &mut EntityState {
        let e = self.add(id, uuid, kind);
        e.custom_kind = Some(custom_kind.to_owned());
        e
    }
    pub fn push(&mut self, e: EntityState) {
        match self.list.get_mut(self.len) {
            Some(slot) => *slot = e,
            None => self.list.push(e),
        }
        self.len += 1;
    }
    pub fn as_slice(&self) -> &[EntityState] {
        &self.list[..self.len]
    }
    pub fn as_mut_slice(&mut self) -> &mut [EntityState] {
        &mut self.list[..self.len]
    }
    /// Keep only the states `keep` accepts, preserving their order and the
    /// pooled backing allocations.
    pub fn retain(&mut self, mut keep: impl FnMut(&EntityState) -> bool) {
        let mut write = 0;
        for read in 0..self.len {
            if keep(&self.list[read]) {
                if write != read {
                    self.list.swap(write, read);
                }
                write += 1;
            }
        }
        self.len = write;
    }
}

impl Extend<EntityState> for States {
    fn extend<I: IntoIterator<Item = EntityState>>(&mut self, states: I) {
        for e in states {
            self.push(e);
        }
    }
}

/// `AbstractArrow`: every update sends its position and rotation.
fn is_arrow(kind: EntityTypeKey) -> bool {
    kind == entity_types::ARROW
        || kind == entity_types::SPECTRAL_ARROW
        || kind == entity_types::TRIDENT
}

/// Who rides what this tick (`Entity.getPassengers`, `isPassenger`).
#[derive(Default)]
pub struct Riding {
    /// Each vehicle's passengers, in order.
    pub passengers: crate::fast_hash::FxHashMap<i32, Vec<i32>>, // LOOKUP
    /// Each passenger's vehicle.
    pub vehicle: crate::fast_hash::FxHashMap<i32, i32>, // LOOKUP
    /// The passengers each vehicle player's own client was last told it
    /// carries (a mob a mod seated on it): no tracker tells a client of its
    /// own entity. Kept across `clear`; empty in every vanilla game.
    pub told_self: crate::fast_hash::FxHashMap<i32, Vec<i32>>, // LOOKUP
}

impl Riding {
    pub fn clear(&mut self) {
        self.passengers.clear();
        self.vehicle.clear();
    }
    /// `passenger` rides `vehicle`, after the ones already riding it.
    pub fn add(&mut self, vehicle: i32, passenger: i32) {
        self.passengers.entry(vehicle).or_default().push(passenger);
        self.vehicle.insert(passenger, vehicle);
    }
    pub fn passengers(&self, id: i32) -> &[i32] {
        self.passengers.get(&id).map_or(&[], Vec::as_slice)
    }
    #[cfg(test)]
    fn set_passengers(&self, vehicle: i32) -> play::Clientbound {
        play::Clientbound::SetPassengers(SetPassengers {
            vehicle,
            passengers: self.passengers(vehicle).to_vec(),
        })
    }
}

/// How pairing introduces an entity to a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `AddEntity` with the registry id of its type.
    Type(i32),
    /// A native mod's general row (#792), whose type no client registry holds: a
    /// `sunrise:general_entity` spawn, to the clients that read it.
    General,
}

impl Viewer<'_> {
    /// Whether this client may be paired with an entity introduced as `kind`.
    fn pairs_with(&self, kind: Kind) -> bool {
        kind != Kind::General || self.general_entity
    }
}

/// What a level's clients were last told about one entity (ServerEntity's fields), shared by every client that tracks it.
struct ServerEntity {
    /// What the mods hear of it when a client starts or stops tracking it.
    tracked: Arc<Tracked>,
    /// How pairing introduces it (None: a type the clients don't know, never paired).
    kind: Option<Kind>,
    /// Custom registry key kept only for `Kind::General` pairing payloads.
    custom_kind: Option<String>,
    /// Unquantized `[yaw, pitch]` kept for `Kind::General` pairing payloads.
    general_rotation: [f32; 2],
    /// The type's tracking range in chunks.
    range: i32,
    /// The update interval clock and whether velocity is tracked.
    clock: TrackClock,
    /// Whether it is an `AbstractArrow`.
    arrow: bool,
    /// VecDeltaCodec's base: the last position sent.
    base: [f64; 3],
    /// What the clients were last told `Entity.getRequiresPrecisePosition` was.
    precise: bool,
    /// What the clients were last sent of each attribute instance (`AttributeMap.getSyncableAttributes`).
    attributes: Vec<AttributeSnapshot>,
    /// lastSentYRot / lastSentXRot.
    rotation: (i8, i8),
    /// lastSentYHeadRot.
    head: i8,
    /// lastSentMovement.
    velocity: [f64; 3],
    /// NewMinecartBehavior.lerpSteps accumulated across tracking intervals.
    minecart_steps: Vec<play::MinecartStep>,
    /// SteppedInterpolationTracker: the positions where it bounced since the last move sent, with the ticks between them.
    tracked_steps: Vec<([f64; 3], i32)>,
    /// The ticks since the last step (-1 before the first update).
    ticks_since_step: i32,
    /// trackedDataValues: the non-default entity data a client pairing now is given.
    pairing: PairingSnapshot,
    pending_attributes: Vec<AttributeSnapshot>,
    equipment: Vec<(u8, Option<Stack>)>,
    was_on_ground: bool,
    teleport_delay: u32,
    /// lastPassengers: a passenger's position isn't synced.
    passengers: Vec<i32>,
    /// wasRiding: the first update after it dismounts is a full position sync.
    was_riding: bool,
    /// The lead's holder the clients were told of.
    leash: Option<i32>,
    /// The level tick it was last seen in.
    seen: u32,
    /// Its place in that tick's list.
    index: usize,
    /// Whether it was added in that tick (its first update is the next tick's, but for one in `Entities::synced`).
    added: bool,
    /// TrackedEntity.lastSectionPos: its pairs are checked again when it moves to another section.
    section: [i32; 3],
    /// Whether it was a spectator last tick: its pairs are checked again when that changes.
    spectator: bool,
    /// Likewise for a spectator who watches through a camera.
    watching: bool,
    /// Likewise for a player a native mod hid.
    hidden: Option<u8>,
}

/// SectionPos.of(entity).
fn section_of(position: [f64; 3]) -> [i32; 3] {
    position.map(|v| (v.floor() as i32) >> 4)
}

fn section_pack(position: [f64; 3]) -> u64 {
    section_for_position(sunrise_core::geometry::Vec3::new(
        position[0],
        position[1],
        position[2],
    ))
}

/// VecDeltaCodec.encode.
fn encode(v: f64) -> i64 {
    sunrise_core::jmath::round(v * 4096.0)
}

/// `VecDeltaCodec.tryEncode`: linear when `steps` is empty, else step by step
/// from the previous raw coordinate; None when a delta is too big for a short.
fn try_encode_steps(
    base: [f64; 3],
    steps: &[([f64; 3], i32)],
    linear: [f64; 3],
) -> Option<VecDelta> {
    let delta = |from: [f64; 3], to: [f64; 3]| {
        let d = [0, 1, 2].map(|k| encode(to[k]) - encode(from[k]));
        d.iter()
            .all(|v| i16::try_from(*v).is_ok())
            .then(|| d.map(|v| v as i16))
    };
    if steps.is_empty() {
        delta(base, linear).map(VecDelta::Linear)
    } else {
        let mut from = base;
        let mut out = Vec::with_capacity(steps.len());
        for &(p, ticks) in steps {
            out.push((delta(from, p)?, ticks));
            from = p;
        }
        Some(VecDelta::Stepped(out))
    }
}

/// `VecDelta.hasDeltaX` and `hasDeltaZ` (any step's, for a stepped delta), as
/// the nonzero x and z `full_precision_required` reads.
fn delta_axes(delta: &VecDelta) -> [i64; 3] {
    match delta {
        VecDelta::Linear(d) => d.map(i64::from),
        VecDelta::Stepped(steps) => [
            i64::from(steps.iter().any(|(d, _)| d[0] != 0)),
            0,
            i64::from(steps.iter().any(|(d, _)| d[2] != 0)),
        ],
    }
}

/// `ClientboundEntityPositionSyncPacket.of`: the position, or the stepped path when `steps` is not empty.
fn position_sync(e: &EntityState, steps: &[([f64; 3], i32)]) -> EntityPositionSync {
    EntityPositionSync {
        id: e.id,
        path: if steps.is_empty() {
            PositionPath::Linear(e.position)
        } else {
            PositionPath::Stepped(steps.to_vec())
        },
        yaw: e.yaw,
        pitch: e.pitch,
        on_ground: e.on_ground,
    }
}

/// `ServerEntity.isFullPrecisionEncodingRequired`: an item whose last move was
/// stopped by a block rests where the collision solver left it, which is not on
/// the 1/4096 grid a delta decodes to; vanilla sends its exact position instead.
/// The axis pairs are vanilla's own: a vertical stop looks at x and z, a
/// horizontal one at z and x.
fn full_precision_required(e: &EntityState, delta: [i64; 3]) -> bool {
    if e.kind != entity_types::ITEM {
        return false;
    }
    let loss = |v: f64| encode(v) as f64 / 4096.0 - v;
    let vertical =
        delta[0] != 0 && loss(e.position[0]) != 0.0 || delta[2] != 0 && loss(e.position[2]) != 0.0;
    let horizontal =
        delta[0] != 0 && loss(e.position[2]) != 0.0 || delta[2] != 0 && loss(e.position[0]) != 0.0;
    e.vertical_collision && vertical || e.horizontal_collision && horizontal
}

/// One entity's packets in order, with a vanilla client's replacement of each data packet naming a native mod's particle.
#[cfg(test)]
#[derive(Default)]
struct Staged {
    packets: Vec<play::Clientbound>,
    vanilla: Vec<(usize, Option<play::Clientbound>)>,
}

#[cfg(test)]
impl Staged {
    fn clear(&mut self) {
        self.packets.clear();
        self.vanilla.clear();
    }

    fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    fn push(&mut self, packet: play::Clientbound) {
        self.packets.push(packet);
    }

    /// A `SetEntityData` of `entries`, projected for Sunrise clients and, when a mod's particle is among them, for vanilla ones.
    fn push_data(&mut self, id: i32, entries: &[DataEntry]) {
        if data_needs_split(entries) {
            let values = project_data_entries(entries, ViewerCaps::VANILLA);
            self.vanilla.push((
                self.packets.len(),
                (!values.is_empty()).then_some(play::Clientbound::SetEntityData(SetEntityData {
                    id,
                    values,
                })),
            ));
        }
        self.packets
            .push(play::Clientbound::SetEntityData(SetEntityData {
                id,
                values: project_data_entries(entries, ViewerCaps::SUNRISE),
            }));
    }
}

impl ServerEntity {
    /// The tracker as the entity joins the level. A zero base range has no tracker.
    fn new(
        e: &EntityState,
        kind: &mut impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
        riding: &Riding,
    ) -> Option<Self> {
        let (range, clock) = if let Some(general) = e.general {
            let clock = TrackClock {
                update_interval: general.interval,
                tracking_range: u8::try_from(general.range).unwrap_or(u8::MAX),
                track_deltas: true,
                ..TrackClock::default()
            };
            (general.range, clock)
        } else {
            let clock = track::clock_for_kind(e.kind);
            (i32::from(clock.tracking_range), clock)
        };
        if range == 0 {
            return None;
        }
        let kind = if e.general.is_some() {
            Some(Kind::General)
        } else {
            kind(e.kind, e.custom_kind.as_deref()).map(Kind::Type)
        };
        Some(Self {
            tracked: Arc::new(Tracked {
                uuid: e.uuid,
                kind: e.registry_name(),
            }),
            kind,
            custom_kind: e.general.is_some().then(|| e.custom_kind.clone()).flatten(),
            general_rotation: [e.yaw, e.pitch],
            range,
            clock,
            arrow: is_arrow(e.kind),
            base: e.position,
            precise: e.precise,
            attributes: e.attributes.clone(),
            rotation: (pack_degrees(e.pitch), pack_degrees(e.yaw)),
            head: pack_degrees(e.head_yaw),
            velocity: e.velocity,
            minecart_steps: e.minecart_steps.clone().unwrap_or_default(),
            tracked_steps: Vec::new(),
            ticks_since_step: -1,
            pairing: e.pairing_meta.clone().unwrap_or_default(),
            pending_attributes: Vec::new(),
            equipment: e.equipment.clone(),
            was_on_ground: e.on_ground,
            teleport_delay: 0,
            passengers: riding.passengers(e.id).to_vec(),
            was_riding: false,
            leash: e.leash,
            seen: 0,
            index: 0,
            added: true,
            section: section_of(e.position),
            spectator: e.spectator,
            watching: e.watching,
            hidden: e.hidden,
        })
    }

    #[cfg(test)]
    #[must_use]
    fn pairing(&self, e: &EntityState, kind: Kind, riding: &Riding, out: &mut Staged) -> bool {
        match kind {
            Kind::Type(kind) => out.push(play::Clientbound::AddEntity(AddEntity {
                id: e.id,
                uuid: e.uuid,
                kind,
                position: e.position,
                velocity: e.velocity,
                pitch: pack_degrees(e.pitch),
                yaw: pack_degrees(e.yaw),
                head_yaw: pack_degrees(e.head_yaw),
                data: e.data,
            })),
            Kind::General => {
                let Some(type_key) = e.custom_kind.clone() else {
                    log::warn!("Sunrise: general entity {} has no type id", e.id);
                    return false;
                };
                let spawn = general_entity::Message::Spawn {
                    id: e.id,
                    uuid: e.uuid,
                    type_key,
                    position: self.base,
                    rotation: [e.yaw, e.pitch],
                    velocity: e.velocity,
                };
                match general_entity::encode(&spawn) {
                    Ok(data) => out.push(play::Clientbound::CustomPayload(CustomPayload {
                        channel: general_entity::CHANNEL.into(),
                        data,
                    })),
                    Err(error) => {
                        log::warn!("Sunrise: general entity {} not paired: {error}", e.id);
                        return false;
                    }
                }
            }
        }
        if !self.pairing.is_empty() {
            out.push_data(e.id, self.pairing.as_slice());
        }
        if !e.attributes.is_empty() {
            out.push(play::Clientbound::UpdateAttributes(UpdateAttributes {
                id: e.id,
                values: e.attributes.clone(),
            }));
        }
        if !self.equipment.is_empty() {
            let mut slots = self.equipment.clone();
            slots.sort_by_key(|&(slot, _)| slot);
            out.push(play::Clientbound::SetEquipment(SetEquipment {
                id: e.id,
                slots,
            }));
        }
        if !riding.passengers(e.id).is_empty() {
            out.push(riding.set_passengers(e.id));
        }
        if let Some(&vehicle) = riding.vehicle.get(&e.id) {
            out.push(riding.set_passengers(vehicle));
        }
        if let Some(dest) = e.leash {
            out.push(play::Clientbound::SetEntityLink(SetEntityLink {
                source: e.id,
                dest,
            }));
        }
        true
    }

    fn pairing_inputs(
        &self,
        e: &EntityState,
        kind: Kind,
        riding: &Riding,
        pairing: &PairingSnapshot,
    ) -> Option<Arc<PairingInputs>> {
        let add = match kind {
            Kind::Type(registry_id) => AddEntity {
                id: e.id,
                uuid: e.uuid,
                kind: registry_id,
                position: e.position,
                velocity: e.velocity,
                pitch: pack_degrees(e.pitch),
                yaw: pack_degrees(e.yaw),
                head_yaw: pack_degrees(e.head_yaw),
                data: e.data,
            },
            Kind::General => {
                let Some(type_key) = self.custom_kind.clone().or_else(|| e.custom_kind.clone())
                else {
                    log::warn!("Sunrise: general entity {} has no type id", e.id);
                    return None;
                };
                let spawn = general_entity::Message::Spawn {
                    id: e.id,
                    uuid: e.uuid,
                    type_key,
                    position: self.base,
                    rotation: self.general_rotation,
                    velocity: e.velocity,
                };
                if let Err(error) = general_entity::encode(&spawn) {
                    log::warn!("Sunrise: general entity {} not paired: {error}", e.id);
                    return None;
                }
                AddEntity {
                    id: e.id,
                    uuid: e.uuid,
                    kind: -1,
                    position: self.base,
                    velocity: e.velocity,
                    pitch: pack_degrees(e.pitch),
                    yaw: pack_degrees(e.yaw),
                    head_yaw: pack_degrees(e.head_yaw),
                    data: 0,
                }
            }
        };
        let mut equipment: SmallVec<[(u8, Option<Stack>); 6]> = SmallVec::new();
        if !self.equipment.is_empty() {
            equipment.extend(self.equipment.iter().cloned());
            equipment.sort_by_key(|&(slot, _)| slot);
        }
        let passengers = SmallVec::from_slice(riding.passengers(e.id));
        let vehicle = riding
            .vehicle
            .get(&e.id)
            .map(|&v| (v, SmallVec::from_slice(riding.passengers(v))));
        Some(Arc::new(PairingInputs {
            add,
            data: pairing.clone(),
            attributes: e.attributes.clone(),
            equipment,
            passengers,
            vehicle,
            leash_holder: e.leash,
        }))
    }

    fn encode_general_pair_packets(
        &self,
        id: u32,
        inputs: &PairingInputs,
        caps: ViewerCaps,
    ) -> SmallVec<[Vec<u8>; 8]> {
        let mut packets = SmallVec::new();
        let Some(type_key) = self.custom_kind.clone() else {
            return packets;
        };
        let spawn = general_entity::Message::Spawn {
            id: id as i32,
            uuid: inputs.add.uuid,
            type_key,
            position: inputs.add.position,
            rotation: self.general_rotation,
            velocity: inputs.add.velocity,
        };
        let Ok(data) = general_entity::encode(&spawn) else {
            return packets;
        };
        packets.push(
            play::Clientbound::CustomPayload(CustomPayload {
                channel: general_entity::CHANNEL.into(),
                data,
            })
            .encode(),
        );
        let values = inputs.data.project(caps);
        if !values.is_empty() {
            packets.push(
                play::Clientbound::SetEntityData(SetEntityData {
                    id: id as i32,
                    values,
                })
                .encode(),
            );
        }
        if !inputs.attributes.is_empty() {
            packets.push(
                play::Clientbound::UpdateAttributes(UpdateAttributes {
                    id: id as i32,
                    values: inputs.attributes.clone(),
                })
                .encode(),
            );
        }
        if !inputs.equipment.is_empty() {
            packets.push(
                play::Clientbound::SetEquipment(SetEquipment {
                    id: id as i32,
                    slots: inputs.equipment.to_vec(),
                })
                .encode(),
            );
        }
        if !inputs.passengers.is_empty() {
            packets.push(
                play::Clientbound::SetPassengers(SetPassengers {
                    vehicle: id as i32,
                    passengers: inputs.passengers.to_vec(),
                })
                .encode(),
            );
        }
        if let Some((vehicle, passengers)) = &inputs.vehicle {
            packets.push(
                play::Clientbound::SetPassengers(SetPassengers {
                    vehicle: *vehicle,
                    passengers: passengers.to_vec(),
                })
                .encode(),
            );
        }
        if let Some(holder) = inputs.leash_holder {
            packets.push(
                play::Clientbound::SetEntityLink(SetEntityLink {
                    source: id as i32,
                    dest: holder,
                })
                .encode(),
            );
        }
        packets
    }

    fn emit_k9_trackers(
        view: &mut TrackingView<'_, PlayerBody>,
        id: u32,
        packet: play::Clientbound,
    ) {
        let Some(row) = view.order().get(id) else {
            return;
        };
        if row.seen_by().is_empty() {
            return;
        }
        let to = row.seen_by().to_audience();
        view.emit(TrackOutput::Broadcast { id, to, packet });
    }

    fn has_idle_bypass_dirty(
        &self,
        id: u32,
        e: &EntityState,
        store_read: Option<&StoreTrackRead<'_>>,
    ) -> bool {
        !e.dirty_meta.is_empty()
            || !e.dirty_attributes.is_empty()
            || (!e.bare && (e.equipment != self.equipment || e.attributes != self.attributes))
            || store_read.is_some_and(|sr| sr.has_dirty(id))
    }

    fn emit_k9_changes(
        &mut self,
        id: u32,
        e: &EntityState,
        riding: &Riding,
        view: &mut TrackingView<'_, PlayerBody>,
        self_caps: Option<ViewerCaps>,
        store_read: Option<&StoreTrackRead<'_>>,
    ) -> bool {
        let drained = self.emit_k9_update(id, e, riding, view, self_caps, store_read);
        if e.sync_velocity {
            Self::emit_k9_trackers(
                view,
                id,
                play::Clientbound::SetEntityMotion(SetEntityMotion {
                    id: e.id,
                    velocity: e.velocity,
                }),
            );
        }
        if view.order().get(id).is_some_and(|r| r.clock != self.clock) {
            view.set_clock(id, self.clock);
        }
        drained
    }

    fn emit_k9_update(
        &mut self,
        id: u32,
        e: &EntityState,
        riding: &Riding,
        view: &mut TrackingView<'_, PlayerBody>,
        self_caps: Option<ViewerCaps>,
        store_read: Option<&StoreTrackRead<'_>>,
    ) -> bool {
        for value in &e.dirty_attributes {
            self.queue_attribute(value);
        }
        if !e.bare && e.attributes != self.attributes {
            for value in &e.attributes {
                if !self.attributes.contains(value) {
                    self.queue_attribute(value);
                }
            }
            self.attributes.clone_from(&e.attributes);
        }
        if e.precise && !self.precise && e.sync_when_precise {
            self.base = e.position;
            Self::emit_k9_trackers(
                view,
                id,
                play::Clientbound::EntityPositionSync(position_sync(e, &[])),
            );
        }
        self.precise = e.precise;
        if let Some(steps) = &e.minecart_steps {
            self.minecart_steps.extend_from_slice(steps);
        } else {
            self.minecart_steps.clear();
        }
        let passengers = riding.passengers(e.id);
        if passengers != self.passengers.as_slice() {
            if let Some(row) = view.order().get(id)
                && !row.seen_by().is_empty()
            {
                let to = row.seen_by().to_audience();
                view.emit(TrackOutput::Passengers {
                    vehicle: id,
                    to,
                    passengers: SmallVec::from_slice(passengers),
                });
            }
            self.passengers.clear();
            self.passengers.extend_from_slice(passengers);
        }
        self.emit_k9_leash(id, e, view);
        let flushed = self.clock.tick_count.is_multiple_of(10)
            && (e.kind == entity_types::ITEM_FRAME || e.kind == entity_types::GLOW_ITEM_FRAME);
        let mut drained = false;
        if flushed {
            drained = self.emit_k9_dirty(id, e, view, self_caps, store_read);
        }
        if e.stepped {
            self.ticks_since_step += 1;
            if e.sync_position {
                self.add_step(e.position);
            }
        }
        if e.sync_position {
            self.clock.advance_sync_position();
        }
        let dirty = !flushed && !e.dirty_meta.is_empty();
        if self.clock.interval_due() || dirty || e.needs_sync {
            let rotation = (pack_degrees(e.pitch), pack_degrees(e.yaw));
            let turned = |a: i8, b: i8| (i32::from(a) - i32::from(b)).abs() >= 1;
            let rotate = self.arrow
                || turned(rotation.1, self.rotation.1)
                || turned(rotation.0, self.rotation.0);
            if riding.vehicle.contains_key(&e.id) {
                if rotate {
                    Self::emit_k9_trackers(
                        view,
                        id,
                        play::Clientbound::MoveEntityRot(MoveEntityRot(MoveEntity {
                            id: e.id,
                            delta: None,
                            rotation: Some((rotation.1, rotation.0)),
                            on_ground: e.on_ground,
                        })),
                    );
                    self.rotation = rotation;
                }
                self.tracked_steps.clear();
                self.ticks_since_step = 0;
                self.base = e.position;
                self.was_riding = true;
                if !flushed {
                    drained = self.emit_k9_dirty(id, e, view, self_caps, store_read);
                }
                self.emit_k9_head(id, e, view);
                self.clock.step_tick();
                self.emit_k9_equipment(id, e, view);
                return drained;
            }
            if e.minecart_steps.is_some() {
                if !flushed {
                    drained = self.emit_k9_dirty(id, e, view, self_caps, store_read);
                }
                self.emit_k9_minecart(id, e, rotation, rotate, view);
                self.emit_k9_head(id, e, view);
                self.clock.step_tick();
                self.emit_k9_equipment(id, e, view);
                return drained;
            }
            self.teleport_delay += 1;
            let d: f64 = (0..3).map(|k| (e.position[k] - self.base[k]).powi(2)).sum();
            let send_position =
                self.arrow || d >= 7.629_394_5e-6 || self.clock.tick_count.is_multiple_of(60);
            if e.stepped {
                self.add_step(e.position);
            }
            let packet = if e.precise
                || self.teleport_delay > 400
                || self.was_riding
                || self.was_on_ground != e.on_ground
            {
                self.was_on_ground = e.on_ground;
                self.teleport_delay = 0;
                self.was_riding = false;
                Some(play::Clientbound::EntityPositionSync(position_sync(
                    e,
                    &self.tracked_steps,
                )))
            } else if send_position {
                let delta = try_encode_steps(self.base, &self.tracked_steps, e.position)
                    .filter(|d| !full_precision_required(e, delta_axes(d)));
                if let Some(delta) = delta {
                    let m = MoveEntity {
                        id: e.id,
                        delta: Some(delta),
                        rotation: rotate.then_some((rotation.1, rotation.0)),
                        on_ground: e.on_ground,
                    };
                    Some(if rotate {
                        play::Clientbound::MoveEntityPosRot(MoveEntityPosRot(m))
                    } else {
                        play::Clientbound::MoveEntityPos(MoveEntityPos(m))
                    })
                } else {
                    Some(play::Clientbound::EntityPositionSync(position_sync(
                        e,
                        &self.tracked_steps,
                    )))
                }
            } else if rotate {
                Some(play::Clientbound::MoveEntityRot(MoveEntityRot(
                    MoveEntity {
                        id: e.id,
                        delta: None,
                        rotation: Some((rotation.1, rotation.0)),
                        on_ground: e.on_ground,
                    },
                )))
            } else {
                None
            };
            self.tracked_steps.clear();
            self.ticks_since_step = 0;
            if self.clock.track_deltas || e.needs_sync {
                let diff: f64 = (0..3)
                    .map(|k| (e.velocity[k] - self.velocity[k]).powi(2))
                    .sum();
                let still = e.velocity.iter().all(|v| *v == 0.0);
                if diff > 1.0e-7 || diff > 0.0 && still {
                    self.velocity = e.velocity;
                    let motion = play::Clientbound::SetEntityMotion(SetEntityMotion {
                        id: e.id,
                        velocity: e.velocity,
                    });
                    match e.acceleration {
                        Some(power) => {
                            Self::emit_k9_trackers(
                                view,
                                id,
                                play::Clientbound::BundleDelimiter(
                                    sunrise_protocol::packets::Empty,
                                ),
                            );
                            Self::emit_k9_trackers(view, id, motion);
                            Self::emit_k9_trackers(
                                view,
                                id,
                                play::Clientbound::ProjectilePower(play::ProjectilePower {
                                    id: e.id,
                                    power,
                                }),
                            );
                            Self::emit_k9_trackers(
                                view,
                                id,
                                play::Clientbound::BundleDelimiter(
                                    sunrise_protocol::packets::Empty,
                                ),
                            );
                        }
                        None => Self::emit_k9_trackers(view, id, motion),
                    }
                }
            }
            if let Some(packet) = packet {
                let (position, rotated) = match &packet {
                    play::Clientbound::EntityPositionSync(_)
                    | play::Clientbound::MoveEntityPosRot(_) => (true, true),
                    play::Clientbound::MoveEntityPos(_) => (true, false),
                    _ => (false, true),
                };
                Self::emit_k9_trackers(view, id, packet);
                if position {
                    self.base = e.position;
                }
                if rotated {
                    self.rotation = rotation;
                }
            }
            if !flushed {
                drained = self.emit_k9_dirty(id, e, view, self_caps, store_read);
            }
            self.emit_k9_head(id, e, view);
        }
        self.clock.step_tick();
        self.emit_k9_equipment(id, e, view);
        drained
    }

    fn emit_k9_leash(&mut self, id: u32, e: &EntityState, view: &mut TrackingView<'_, PlayerBody>) {
        if e.leash != self.leash {
            if let Some(row) = view.order().get(id)
                && !row.seen_by().is_empty()
            {
                let to = row.seen_by().to_audience();
                view.emit(TrackOutput::Link {
                    source: id,
                    dest: e.leash.unwrap_or(0),
                    to,
                });
            }
            self.leash = e.leash;
        }
    }

    fn emit_k9_minecart(
        &mut self,
        id: u32,
        e: &EntityState,
        rotation: (i8, i8),
        rotate: bool,
        view: &mut TrackingView<'_, PlayerBody>,
    ) {
        if self.minecart_steps.is_empty() {
            let distance: f64 = (0..3).map(|k| (e.position[k] - self.base[k]).powi(2)).sum();
            let motion: f64 = (0..3)
                .map(|k| (e.velocity[k] - self.velocity[k]).powi(2))
                .sum();
            if distance >= 7.629_394_531_25e-6
                || self.clock.tick_count.is_multiple_of(60)
                || rotate
                || motion > 1.0e-7
            {
                self.minecart_steps.push(play::MinecartStep {
                    position: e.position,
                    movement: e.velocity,
                    yaw: rotation.1,
                    pitch: rotation.0,
                    weight: 1.0,
                });
            }
        }
        if !self.minecart_steps.is_empty() {
            let steps = std::mem::take(&mut self.minecart_steps);
            Self::emit_k9_trackers(
                view,
                id,
                play::Clientbound::MoveMinecartAlongTrack(play::MoveMinecartAlongTrack {
                    id: e.id,
                    steps,
                }),
            );
        }
        self.rotation = rotation;
        self.base = e.position;
    }

    fn emit_k9_dirty(
        &mut self,
        id: u32,
        e: &EntityState,
        view: &mut TrackingView<'_, PlayerBody>,
        self_caps: Option<ViewerCaps>,
        store_read: Option<&StoreTrackRead<'_>>,
    ) -> bool {
        let has_data = !e.dirty_meta.is_empty();
        let has_attrs = !self.pending_attributes.is_empty();
        if !has_data && !has_attrs {
            return false;
        }
        let dirty_data = if has_data {
            e.dirty_meta.clone()
        } else {
            Vec::new()
        };
        let dirty_attrs = std::mem::take(&mut self.pending_attributes);
        view.send_dirty_entity_data(
            id,
            self_caps,
            dirty_data,
            |out| {
                if let Some(snapshot) = &e.pairing_meta {
                    out.extend_from_slice(snapshot.as_slice());
                } else if !store_read.is_some_and(|read| read.pack_non_default(id, None, out)) {
                    out.extend_from_slice(self.pairing.as_slice());
                }
            },
            dirty_attrs,
        );
        if has_data && let Some(row) = view.order().get(id) {
            self.pairing = row.pairing.clone();
        }
        has_data
    }

    fn emit_k9_head(&mut self, id: u32, e: &EntityState, view: &mut TrackingView<'_, PlayerBody>) {
        let head = pack_degrees(e.head_yaw);
        if (i32::from(head) - i32::from(self.head)).abs() >= 1 {
            Self::emit_k9_trackers(
                view,
                id,
                play::Clientbound::RotateHead(RotateHead {
                    id: e.id,
                    head_yaw: head,
                }),
            );
            self.head = head;
        }
    }

    fn emit_k9_equipment(
        &mut self,
        id: u32,
        e: &EntityState,
        view: &mut TrackingView<'_, PlayerBody>,
    ) {
        if !e.bare && e.equipment != self.equipment {
            let mut slots: SmallVec<[(u8, Option<Stack>); 6]> = SmallVec::new();
            for m in &e.equipment {
                if !self.equipment.contains(m) {
                    slots.push(m.clone());
                }
            }
            for (slot, _) in &self.equipment {
                if !e.equipment.iter().any(|(k, _)| k == slot) {
                    slots.push((*slot, None));
                }
            }
            if !slots.is_empty()
                && let Some(row) = view.order().get(id)
                && !row.seen_by().is_empty()
            {
                let to = row.seen_by().to_audience();
                view.emit(TrackOutput::Equipment { id, to, slots });
            }
            self.equipment.clone_from(&e.equipment);
        }
    }

    /// `SteppedInterpolationTracker.addStep`: a step at `position` with the
    /// ticks since the last one, if any passed.
    fn add_step(&mut self, position: [f64; 3]) {
        if self.ticks_since_step > 0 {
            self.tracked_steps.push((position, self.ticks_since_step));
            self.ticks_since_step = 0;
        }
    }

    #[cfg(test)]
    fn send_changes(
        &mut self,
        e: &EntityState,
        riding: &Riding,
        out: &mut Staged,
        self_out: Option<&mut Staged>,
    ) -> bool {
        let drained = self.send_update(e, riding, out, self_out);
        if e.sync_velocity {
            out.push(play::Clientbound::SetEntityMotion(SetEntityMotion {
                id: e.id,
                velocity: e.velocity,
            }));
        }
        drained
    }

    #[cfg(test)]
    fn send_update(
        &mut self,
        e: &EntityState,
        riding: &Riding,
        out: &mut Staged,
        mut self_out: Option<&mut Staged>,
    ) -> bool {
        for value in &e.dirty_attributes {
            self.queue_attribute(value);
        }
        if e.attributes != self.attributes {
            for value in &e.attributes {
                if !self.attributes.contains(value) {
                    self.queue_attribute(value);
                }
            }
            self.attributes.clone_from(&e.attributes);
        }
        if e.precise && !self.precise && e.sync_when_precise {
            self.force_position_sync(e, out);
        }
        self.precise = e.precise;
        if let Some(steps) = &e.minecart_steps {
            self.minecart_steps.extend_from_slice(steps);
        } else {
            self.minecart_steps.clear();
        }
        let passengers = riding.passengers(e.id);
        if passengers != self.passengers.as_slice() {
            out.push(riding.set_passengers(e.id));
            self.passengers.clear();
            self.passengers.extend_from_slice(passengers);
        }
        self.send_leash(e, out);
        // ServerEntity.sendChanges: an item frame sends its dirty data every 10 ticks.
        let flushed = self.clock.tick_count.is_multiple_of(10)
            && (e.kind == entity_types::ITEM_FRAME || e.kind == entity_types::GLOW_ITEM_FRAME);
        let mut drained = false;
        if flushed {
            drained = self.send_dirty(e, out, self_out.as_deref_mut());
        }
        // SteppedInterpolationTracker.updateTracking: a tick more and a step where the entity bounced.
        if e.stepped {
            self.ticks_since_step += 1;
            if e.sync_position {
                self.add_step(e.position);
            }
        }
        // A bounce moves the update clock onto its next send tick (`UpdateInterval.nextInterval`).
        if e.sync_position {
            self.clock.advance_sync_position();
        }
        // SynchedEntityData.isDirty: once for every client, unless the item frame call above sent it.
        let dirty = !flushed && !e.dirty_meta.is_empty();
        if self.clock.interval_due() || dirty || e.needs_sync {
            let rotation = (pack_degrees(e.pitch), pack_degrees(e.yaw));
            let turned = |a: i8, b: i8| (i32::from(a) - i32::from(b)).abs() >= 1;
            let rotate = self.arrow
                || turned(rotation.1, self.rotation.1)
                || turned(rotation.0, self.rotation.0);
            if riding.vehicle.contains_key(&e.id) {
                // A passenger: its rotation alone (its vehicle places it).
                if rotate {
                    out.push(play::Clientbound::MoveEntityRot(MoveEntityRot(
                        MoveEntity {
                            id: e.id,
                            delta: None,
                            rotation: Some((rotation.1, rotation.0)),
                            on_ground: e.on_ground,
                        },
                    )));
                    self.rotation = rotation;
                }
                // interpolationTracker.clear: a passenger's steps are never sent.
                self.tracked_steps.clear();
                self.ticks_since_step = 0;
                self.base = e.position;
                self.was_riding = true;
                if !flushed {
                    drained = self.send_dirty(e, out, self_out);
                }
                self.send_head(e, out);
                self.clock.step_tick();
                self.send_equipment(e, out);
                return drained;
            }
            if e.minecart_steps.is_some() {
                if !flushed {
                    drained = self.send_dirty(e, out, self_out);
                }
                self.send_minecart(e, rotation, rotate, out);
                self.send_head(e, out);
                self.clock.step_tick();
                self.send_equipment(e, out);
                return drained;
            }
            self.teleport_delay += 1;
            let d: f64 = (0..3).map(|k| (e.position[k] - self.base[k]).powi(2)).sum();
            let send_position =
                self.arrow || d >= 7.629_394_5e-6 || self.clock.tick_count.is_multiple_of(60);
            // SteppedInterpolationTracker.getPositionPath, then clear: the
            // current position is the last step of a bounced path.
            if e.stepped {
                self.add_step(e.position);
            }
            // ServerEntity.createMovePacket.
            let packet = if e.precise
                || self.teleport_delay > 400
                || self.was_riding
                || self.was_on_ground != e.on_ground
            {
                self.was_on_ground = e.on_ground;
                self.teleport_delay = 0;
                self.was_riding = false;
                Some(play::Clientbound::EntityPositionSync(position_sync(
                    e,
                    &self.tracked_steps,
                )))
            } else if send_position {
                let delta = try_encode_steps(self.base, &self.tracked_steps, e.position)
                    .filter(|d| !full_precision_required(e, delta_axes(d)));
                if let Some(delta) = delta {
                    let m = MoveEntity {
                        id: e.id,
                        delta: Some(delta),
                        rotation: rotate.then_some((rotation.1, rotation.0)),
                        on_ground: e.on_ground,
                    };
                    Some(if rotate {
                        play::Clientbound::MoveEntityPosRot(MoveEntityPosRot(m))
                    } else {
                        play::Clientbound::MoveEntityPos(MoveEntityPos(m))
                    })
                } else {
                    Some(play::Clientbound::EntityPositionSync(position_sync(
                        e,
                        &self.tracked_steps,
                    )))
                }
            } else if rotate {
                Some(play::Clientbound::MoveEntityRot(MoveEntityRot(
                    MoveEntity {
                        id: e.id,
                        delta: None,
                        rotation: Some((rotation.1, rotation.0)),
                        on_ground: e.on_ground,
                    },
                )))
            } else {
                None
            };
            self.tracked_steps.clear();
            self.ticks_since_step = 0;
            if self.clock.track_deltas || e.needs_sync {
                let diff: f64 = (0..3)
                    .map(|k| (e.velocity[k] - self.velocity[k]).powi(2))
                    .sum();
                let still = e.velocity.iter().all(|v| *v == 0.0);
                if diff > 1.0e-7 || diff > 0.0 && still {
                    self.velocity = e.velocity;
                    let motion = play::Clientbound::SetEntityMotion(SetEntityMotion {
                        id: e.id,
                        velocity: e.velocity,
                    });
                    match e.acceleration {
                        // A bundle: the motion and the projectile's power.
                        Some(power) => out.packets.extend([
                            play::Clientbound::BundleDelimiter(sunrise_protocol::packets::Empty),
                            motion,
                            play::Clientbound::ProjectilePower(play::ProjectilePower {
                                id: e.id,
                                power,
                            }),
                            play::Clientbound::BundleDelimiter(sunrise_protocol::packets::Empty),
                        ]),
                        None => out.push(motion),
                    }
                }
            }
            if let Some(packet) = packet {
                let (position, rotated) = match &packet {
                    play::Clientbound::EntityPositionSync(_)
                    | play::Clientbound::MoveEntityPosRot(_) => (true, true),
                    play::Clientbound::MoveEntityPos(_) => (true, false),
                    _ => (false, true),
                };
                out.push(packet);
                if position {
                    self.base = e.position;
                }
                if rotated {
                    self.rotation = rotation;
                }
            }
            if !flushed {
                drained = self.send_dirty(e, out, self_out);
            }
            self.send_head(e, out);
        }
        self.clock.step_tick();
        self.send_equipment(e, out);
        drained
    }

    /// Keeps the newest snapshot of each attribute instance until the clients are sent it.
    fn queue_attribute(&mut self, value: &AttributeSnapshot) {
        match self
            .pending_attributes
            .iter_mut()
            .find(|kept| kept.attribute == value.attribute)
        {
            Some(kept) => kept.clone_from(value),
            None => self.pending_attributes.push(value.clone()),
        }
    }

    #[cfg(test)]
    fn force_position_sync(&mut self, e: &EntityState, out: &mut Staged) {
        self.base = e.position;
        out.push(play::Clientbound::EntityPositionSync(position_sync(e, &[])));
    }

    #[cfg(test)]
    fn send_leash(&mut self, e: &EntityState, out: &mut Staged) {
        if e.leash != self.leash {
            out.push(play::Clientbound::SetEntityLink(SetEntityLink {
                source: e.id,
                dest: e.leash.unwrap_or(0),
            }));
            self.leash = e.leash;
        }
    }

    #[cfg(test)]
    fn send_minecart(
        &mut self,
        e: &EntityState,
        rotation: (i8, i8),
        rotate: bool,
        out: &mut Staged,
    ) {
        if self.minecart_steps.is_empty() {
            let distance: f64 = (0..3).map(|k| (e.position[k] - self.base[k]).powi(2)).sum();
            let motion: f64 = (0..3)
                .map(|k| (e.velocity[k] - self.velocity[k]).powi(2))
                .sum();
            if distance >= 7.629_394_531_25e-6
                || self.clock.tick_count.is_multiple_of(60)
                || rotate
                || motion > 1.0e-7
            {
                self.minecart_steps.push(play::MinecartStep {
                    position: e.position,
                    movement: e.velocity,
                    yaw: rotation.1,
                    pitch: rotation.0,
                    weight: 1.0,
                });
            }
        }
        if !self.minecart_steps.is_empty() {
            out.push(play::Clientbound::MoveMinecartAlongTrack(
                play::MoveMinecartAlongTrack {
                    id: e.id,
                    steps: std::mem::take(&mut self.minecart_steps),
                },
            ));
        }
        // Vanilla updates these even when no packet was needed; its
        // lastSentMovement is deliberately unchanged in this branch.
        self.rotation = rotation;
        self.base = e.position;
    }

    #[cfg(test)]
    fn send_dirty(
        &mut self,
        e: &EntityState,
        out: &mut Staged,
        mut self_out: Option<&mut Staged>,
    ) -> bool {
        let mut drained = false;
        if !e.dirty_meta.is_empty() {
            if let Some(snapshot) = &e.pairing_meta {
                self.pairing.clone_from(snapshot);
            }
            out.push_data(e.id, &e.dirty_meta);
            if let Some(self_out) = self_out.as_deref_mut() {
                self_out.push_data(e.id, &e.dirty_meta);
            }
            drained = true;
        }
        if !self.pending_attributes.is_empty() {
            let values = std::mem::take(&mut self.pending_attributes);
            if let Some(self_out) = self_out {
                self_out.push(play::Clientbound::UpdateAttributes(UpdateAttributes {
                    id: e.id,
                    values: values.clone(),
                }));
            }
            out.push(play::Clientbound::UpdateAttributes(UpdateAttributes {
                id: e.id,
                values,
            }));
        }
        drained
    }

    #[cfg(test)]
    fn send_head(&mut self, e: &EntityState, out: &mut Staged) {
        let head = pack_degrees(e.head_yaw);
        if (i32::from(head) - i32::from(self.head)).abs() >= 1 {
            out.push(play::Clientbound::RotateHead(RotateHead {
                id: e.id,
                head_yaw: head,
            }));
            self.head = head;
        }
    }

    #[cfg(test)]
    fn send_equipment(&mut self, e: &EntityState, out: &mut Staged) {
        if e.equipment != self.equipment {
            // Cleared slots are sent as empty stacks.
            let mut slots: Vec<(u8, Option<Stack>)> = e
                .equipment
                .iter()
                .filter(|m| !self.equipment.contains(m))
                .cloned()
                .collect();
            for (slot, _) in &self.equipment {
                if !e.equipment.iter().any(|(k, _)| k == slot) {
                    slots.push((*slot, None));
                }
            }
            if !slots.is_empty() {
                out.push(play::Clientbound::SetEquipment(SetEquipment {
                    id: e.id,
                    slots,
                }));
            }
            self.equipment.clone_from(&e.equipment);
        }
    }
}

/// An entity a client tracks, as the mods hear of it.
#[derive(Debug)]
pub struct Tracked {
    pub uuid: u128,
    /// Its type's registry id (`minecraft:zombie`).
    pub kind: Arc<str>,
}

/// A client started or stopped tracking an entity (`ServerEntity.addPairing`
/// and `removePairing`).
#[derive(Debug)]
pub struct TrackEvent {
    pub start: bool,
    pub entity: i32,
    pub tracked: Arc<Tracked>,
    /// Where its packet ends in the client's output of the pass that made it (`Viewer::out`): the
    /// spawn bundle of a start, the removal of a stop. A mod told of it sends what follows that
    /// packet (`Hub::cut_tracking_out`). None for a stop without a packet of the pass: the caller
    /// removes the entities itself (`Tracker::clear`, `Tracker::forget`).
    pub at: Option<usize>,
    /// The holder and exclusive watermark covered by this viewer's initial attachment state.
    pub attachment_sync_from: Option<(AttachmentHolder, u64)>,
}

/// The entities one client tracks (`TrackedEntity.seenBy`, from the
/// client's side), and what started and stopped since the game last took
/// the events.
#[derive(Default)]
pub struct Tracker {
    seen: crate::fast_hash::FxHashMap<i32, Arc<Tracked>>, // LOOKUP
    events: Vec<TrackEvent>,
    k9_cleared: bool,
    k9_forgotten: Vec<u32>,
}

impl Tracker {
    /// The bytes of its tables, from their capacities.
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.seen.capacity() * (size_of::<(i32, Arc<Tracked>)>() + 1)
            + self.events.capacity() * size_of::<TrackEvent>()
            + self.k9_forgotten.capacity() * size_of::<u32>()
    }
    pub fn is_tracking(&self, id: i32) -> bool {
        self.seen.contains_key(&id)
    }
    pub fn ids(&self) -> Vec<i32> {
        // ORDER-FREE: every caller removes each id from the client alike
        self.seen.keys().copied().collect()
    }
    /// Stop tracking everything without a packet: the caller removes them from the client.
    pub fn clear(&mut self) {
        let events = &mut self.events;
        // ORDER-FREE: each stop is its own event and the caller removes every entity alike
        events.extend(self.seen.drain().map(|(entity, tracked)| TrackEvent {
            start: false,
            entity,
            tracked,
            at: None,
            attachment_sync_from: None,
        }));
        self.k9_cleared = true;
        self.k9_forgotten.clear();
    }
    /// Stop tracking `id` without a packet so the next pass pairs it again if still in range.
    pub fn forget(&mut self, id: i32) -> bool {
        let Some(tracked) = self.seen.remove(&id) else {
            return false;
        };
        self.events.push(TrackEvent {
            start: false,
            entity: id,
            tracked,
            at: None,
            attachment_sync_from: None,
        });
        if !self.k9_cleared {
            self.k9_forgotten.push(id as u32);
        }
        true
    }
    pub fn len(&self) -> usize {
        self.seen.len()
    }
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
    /// Whether a start or stop since the last call has a packet in the pass's output
    /// (`TrackEvent::at`): the output can be cut there for the mods.
    pub fn cut(&self) -> bool {
        self.events.iter().any(|e| e.at.is_some())
    }
    pub(in crate::lan) fn record_pair(
        &mut self,
        id: i32,
        tracked: Arc<Tracked>,
        at: Option<usize>,
        attachment_sync_from: Option<(AttachmentHolder, u64)>,
    ) -> bool {
        if self.seen.insert(id, Arc::clone(&tracked)).is_some() {
            return false;
        }
        self.events.push(TrackEvent {
            start: true,
            entity: id,
            tracked,
            at,
            attachment_sync_from,
        });
        true
    }
    pub(in crate::lan) fn record_unpair(&mut self, id: i32, at: Option<usize>) -> bool {
        let Some(tracked) = self.seen.remove(&id) else {
            return false;
        };
        self.events.push(TrackEvent {
            start: false,
            entity: id,
            tracked,
            at,
            attachment_sync_from: None,
        });
        true
    }
    /// The starts and stops since the last call, in order.
    pub fn take_events(&mut self) -> Vec<TrackEvent> {
        std::mem::take(&mut self.events)
    }
}

/// Who a level's entities are tracked by this tick: a client's position,
/// view distance and chunks.
pub struct Viewer<'a> {
    pub entity_id: i32,
    /// Its player is in spectator mode: it tracks the other spectators too.
    pub spectator: bool,
    /// Its player's permission level: players a native mod hid from lower
    /// levels are not tracked by it.
    pub permission: u8,
    /// Its client is Sunrise's (`Guest::is_sunrise`): it may be sent a native
    /// mod's particle.
    pub sunrise: bool,
    /// Its client reads `sunrise:general_entity` (`Guest::negotiated_general_entity`): only
    /// such a client is paired with a native mod's general row. Another never tracks one: no
    /// spawn, no move and no removal names it.
    pub general_entity: bool,
    /// Connection sender when the viewer is placed in this level and negotiated
    /// `sunrise:attachment_sync` (`Guest::negotiated_attachment_sync`): non-empty
    /// initial synced attachments are prepared against this sender's current epoch
    /// and included inside each entity's pairing bundle.
    pub attachment_sender: Option<super::conn::PlayerSender>,
    /// It accepted a move since the last tick (ChunkMap.move): every pair
    /// of it is checked again.
    pub moved: bool,
    pub position: [f64; 3],
    pub view_distance: i32,
    pub chunks: &'a crate::fast_hash::FxHashSet<(i32, i32)>, // LOOKUP
    /// A client that views this level from another (#3716): its areas here, centre and radius in
    /// chunks, which it tracks from in place of its position (`viewed_levels::entities`), and at
    /// most `MAX_ENTITIES` entities. None for a player in the level.
    pub sources: Option<&'a [((i32, i32), i32)]>,
    /// A player in the level whose client keeps areas of it past its view
    /// (`viewed_levels::own`): their centres and radii, which it also tracks
    /// from, as a viewing client does. Empty for any other.
    pub far: &'a [((i32, i32), i32)],
    pub tracker: &'a mut Tracker,
    /// What the tick sends it, in order.
    pub out: &'a mut Vec<super::Body>,
}

/// One entity as this tick's range checks read it: where it is
/// horizontally, its id, its tracking range in blocks (scaled by
/// `entity-broadcast-range-percentage`) and the chunk it is in (an index
/// into the tick's chunks).
#[derive(Clone, Copy)]
struct Probe {
    x: f64,
    z: f64,
    id: i32,
    range: i32,
    chunk: u32,
    /// Index in the level's input, which also contains untracked entities.
    input: u32,
    spectator: bool,
    watching: bool,
    hidden: Option<u8>,
    /// A general row: seen only by a client that reads its spawn.
    general: bool,
}

/// `MinecraftServer.getScaledTrackingDistance` of a range in chunks, in blocks:
/// `entity-broadcast-range-percentage` (None: 100) applied in a wide integer, so
/// a general type's declared range keeps its share however far it reaches.
pub fn scaled_range(chunks: i32, percent: Option<i32>) -> i32 {
    let blocks = i64::from(chunks) * 16;
    let scaled = percent.map_or(blocks, |p| i64::from(p) * blocks / 100);
    scaled.clamp(0, i64::from(i32::MAX)) as i32
}

/// `ServerPlayer.broadcastToPlayer` (`Entity`'s is `true`): to a spectator,
/// a player is shown only while its camera is itself; to anyone else, a
/// spectator is hidden. A player a native mod hid is shown only to players
/// of at least its level.
fn broadcast_to_player(v: &Viewer, p: &Probe) -> bool {
    super::player_shown::player_shown(v.spectator, v.permission, p.spectator, p.watching, p.hidden)
}

/// TrackedEntity.updatePlayer: within the type's range (capped by the view
/// distance) horizontally, shown to the client (`Entity.broadcastToPlayer`:
/// `ServerPlayer`'s hides a spectator from players who are not spectators;
/// a guest's camera is always its own player, so a spectating client sees
/// every player) and in a chunk the client has. `held` remembers for
/// each of the tick's chunks whether the client has it (0: not looked up
/// yet, 1: no, 2: yes), so each chunk is looked up once per client.
fn sees(v: &Viewer, p: &Probe, chunks: &[(i32, i32)], held: &mut [u8]) -> bool {
    // A general row is introduced on `sunrise:general_entity` alone: a client
    // that cannot read it never sees the row, so the row never takes one of a
    // viewed level's starts or a pairing it could not use.
    if p.general && !v.general_entity {
        return false;
    }
    let near = match v.sources {
        None => {
            let range = f64::from(p.range.min(v.view_distance * 16));
            let (dx, dz) = (v.position[0] - p.x, v.position[2] - p.z);
            dx * dx + dz * dz <= range * range
                || (!v.far.is_empty()
                    && super::viewed_levels::entities::in_reach(
                        v.far,
                        chunks[p.chunk as usize],
                        p.range,
                    ))
        }
        Some(areas) => {
            super::viewed_levels::entities::in_reach(areas, chunks[p.chunk as usize], p.range)
        }
    };
    near && broadcast_to_player(v, p) && {
        let held = &mut held[p.chunk as usize];
        if *held == 0 {
            *held = 1 + u8::from(v.chunks.contains(&chunks[p.chunk as usize]));
        }
        *held == 2
    }
}

/// One level's tracked entities (ChunkMap.entityMap).
#[derive(Default)]
pub struct Entities {
    /// `entity-broadcast-range-percentage` (None: 100), which scales every
    /// type's tracking range (MinecraftServer.getScaledTrackingDistance).
    pub range_percent: Option<i32>,
    states: TrackerMap<ServerEntity>,
    /// The level tick, stamped on every entity still in the level.
    tick: u32,
    /// This tick's entities as the range checks read them, the chunks they
    /// are in (and each one's index), whether the client being checked has
    /// each chunk, and what each client makes of each entity ([`SEES`],
    /// [`TRACKS`]), kept between ticks.
    probes: Vec<Probe>,
    chunks: Vec<(i32, i32)>,
    chunk_index: crate::fast_hash::FxHashMap<(i32, i32), u32>, // LOOKUP
    /// The entities in each of `chunks` (indices into `probes`): a client
    /// that moved checks only the chunks within its view distance.
    chunk_members: Vec<Vec<u32>>,
    flags: Vec<Vec<u8>>,
    /// Per-viewer newly paired entity indices collected during the sweep, kept between ticks.
    starts: Vec<Vec<usize>>,
    /// Per-viewer entity ids leaving range during the sweep, kept between ticks.
    stops: Vec<Vec<u32>>,
    /// Per-viewer chunk lookups of the sweep (0 unknown, 1 not held, 2 held), kept between ticks.
    held: Vec<Vec<u8>>,
    /// The passengers a vehicle's range is widened by, kept between ticks.
    pending_passengers: Vec<i32>,
    /// Entities with updates or new pairings this tick in tracker order, kept between ticks.
    active: Vec<usize>,
    /// The ids of rows that left the level this tick, kept between ticks.
    gone: Vec<u32>,
    /// Whether a client starts tracking each entity this tick.
    pairs: Vec<bool>,
    /// Entities that appeared or moved section this tick, kept between ticks.
    moved: Vec<usize>,
    is_moved: Vec<bool>,
    /// Idle entities with nothing to send unless a viewer pairs with them.
    quiet: Vec<bool>,
    standalone_order: Option<TrackOrder<PlayerBody>>,
    standalone_stream: Vec<TrackOutput>,
    standalone_viewer_meta: Vec<(ConnIncarnation, ViewerCaps)>,
    standalone_present: crate::fast_hash::FxHashSet<u32>, // LOOKUP
    deliver_index: crate::fast_hash::FxHashMap<ConnIncarnation, usize>, // LOOKUP
    unpair_pending: Vec<Vec<i32>>,
    unpair_scratch: Vec<u32>,
    pair_input_lookup: crate::fast_hash::FxHashMap<u32, usize>, // LOOKUP
    #[cfg(test)]
    packets: Staged,
    #[cfg(test)]
    bodies: Bodies,
    #[cfg(test)]
    self_packets: Staged,
    #[cfg(test)]
    self_bodies: Bodies,
    drained_dirty: Vec<i32>,
    /// Tests: force the send strategy.
    #[cfg(test)]
    send_apart_always: Option<bool>,
}

#[cfg(test)]
const SEND_APART_VIEWERS: usize = 400;
#[cfg(test)]
const SEND_APART_ENTITIES: usize = 400;

/// The client sees the entity this tick, and already tracked it.
const SEES: u8 = 1;
const TRACKS: u8 = 2;

#[cfg(test)]
#[derive(Default)]
struct Bodies {
    all: Vec<super::Body>,
    vanilla: Option<Vec<super::Body>>,
}

#[cfg(test)]
impl Bodies {
    fn encode(&mut self, staged: &Staged) {
        self.all.clear();
        self.all.extend(
            staged
                .packets
                .iter()
                .map(|p| super::Body::shared(p.encode())),
        );
        self.vanilla = (!staged.vanilla.is_empty()).then(|| {
            let replacement = |at: usize| staged.vanilla.iter().find(|(i, _)| *i == at);
            staged
                .packets
                .iter()
                .enumerate()
                .filter_map(|(at, p)| match replacement(at) {
                    Some((_, Some(v))) => Some(super::Body::shared(v.encode())),
                    Some((_, None)) => None,
                    None => Some(super::Body::shared(p.encode())),
                })
                .collect()
        });
    }

    fn of(staged: &Staged) -> Self {
        let mut bodies = Self::default();
        bodies.encode(staged);
        bodies
    }

    fn to(&self, viewer: &Viewer) -> &[super::Body] {
        match &self.vanilla {
            Some(vanilla) if !viewer.sunrise => vanilla,
            _ => &self.all,
        }
    }
}

/// The encoded `BundleDelimiter` packet, shared across every pairing bundle.
pub(in crate::lan) fn bundle_delimiter() -> super::Body {
    static DELIMITER: std::sync::OnceLock<super::Body> = std::sync::OnceLock::new();
    DELIMITER
        .get_or_init(|| {
            super::Body::shared(
                play::Clientbound::BundleDelimiter(sunrise_protocol::packets::Empty).encode(),
            )
        })
        .clone()
}

fn empty_pairing_inputs() -> Arc<PairingInputs> {
    static EMPTY: std::sync::OnceLock<Arc<PairingInputs>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| {
        Arc::new(PairingInputs {
            add: AddEntity {
                id: 0,
                uuid: 0,
                kind: 0,
                position: [0.0; 3],
                velocity: [0.0; 3],
                pitch: 0,
                yaw: 0,
                head_yaw: 0,
                data: 0,
            },
            data: PairingSnapshot::default(),
            attributes: Vec::new(),
            equipment: SmallVec::new(),
            passengers: SmallVec::new(),
            vehicle: None,
            leash_holder: None,
        })
    }))
}

/// Lazy source of initial synced attachments for an entity that is actually
/// pairing with at least one attachment-capable viewer.
/// Returns `(Holder::Player(uuid), &Attachments)` for tracked players and
/// `(Holder::Entity(id), &Attachments)` for non-player entities, or `None`
/// when the entity has no attachments map.
pub type InitialAttachmentLookup<'a> = dyn Fn(
        &EntityState,
    ) -> Option<(
        sunrise_mod_runtime::attachments::Holder,
        &'a sunrise_mod_runtime::attachments::Attachments,
    )> + Sync
    + 'a;

/// One entity's lazily encoded initial attachment sync payload, shared across
/// all attachment-capable viewers of the same pairing pass.
struct EncodedAttachmentSnapshot {
    holder: sunrise_mod_runtime::attachments::Holder,
    body: Result<Vec<u8>, String>,
}

pub fn report_attachment_sync_refusal(
    holder: sunrise_mod_runtime::attachments::Holder,
    error: impl std::fmt::Display,
) {
    log::warn!("Sunrise: attachment sync for {holder:?} not sent: {error}");
}

fn capture_attachment_projection(
    codec_context: sunrise_mod_runtime::attachments::SharedCodecContext,
    initial: bool,
) -> impl Fn(
    AttachmentHolder,
    &mod_api::JavaString,
    &mod_api::JavaString,
    AttachmentSyncInput<'_>,
) -> Option<mod_api::Compound>
+ Sync {
    let project = mod_api::__private::attachment_sync_projection(codec_context, initial);
    move |holder, namespace, name, input| match project(namespace, name, input) {
        Ok(value) => value,
        Err(error) => {
            report_attachment_sync_refusal(
                holder,
                format_args!(
                    "{}:{}: {error}",
                    namespace.to_string_lossy(),
                    name.to_string_lossy()
                ),
            );
            None
        }
    }
}

pub fn project_attachment_sync(
    holder: AttachmentHolder,
    codec_context: sunrise_mod_runtime::attachments::SharedCodecContext,
    initial: bool,
) -> impl FnMut(
    &mod_api::JavaString,
    &mod_api::JavaString,
    AttachmentSyncInput<'_>,
) -> Option<mod_api::Compound> {
    let project = capture_attachment_projection(codec_context, initial);
    move |namespace, name, input| project(holder, namespace, name, input)
}

fn encode_initial_attachment_snapshot(
    entity: &EntityState,
    attachments: Option<&InitialAttachmentLookup<'_>>,
    project: &impl Fn(
        AttachmentHolder,
        &mod_api::JavaString,
        &mod_api::JavaString,
        AttachmentSyncInput<'_>,
    ) -> Option<mod_api::Compound>,
) -> Option<EncodedAttachmentSnapshot> {
    let (holder, map) = attachments?(entity)?;
    let changes = map.synced(|namespace, name, input| project(holder, namespace, name, input));
    if changes.is_empty() {
        return None;
    }
    let message = sunrise_protocol::attachment_sync::Message {
        holder,
        replace: true,
        changes,
    };
    let body =
        match sunrise_protocol::attachment_sync::encode_retaining(&message, |change, error| {
            report_attachment_sync_refusal(
                holder,
                format_args!(
                    "{}:{}: {error}",
                    change.namespace.to_string_lossy(),
                    change.name.to_string_lossy()
                ),
            );
        }) {
            Ok(Some(body)) => Ok(body),
            Ok(None) => return None,
            Err(error) => Err(error.to_string()),
        };
    Some(EncodedAttachmentSnapshot { holder, body })
}

fn prepare_pairing_attachment_sync(
    sender: &super::conn::PlayerSender,
    snapshot: &EncodedAttachmentSnapshot,
) -> Option<super::Body> {
    use mod_api::{PayloadBytes, PayloadId, PayloadSendError};
    let epoch = sender.payload_transport().epoch()?;
    let result = match &snapshot.body {
        Ok(bytes) => crate::raw_payloads::HostedEndpoint::new(sender.clone())
            .prepare_pairing(
                &epoch,
                &PayloadId(sunrise_protocol::attachment_sync::CHANNEL.into()),
                PayloadBytes(bytes.clone()),
            )
            .map(super::Body::Prepared),
        Err(reason) => Err(PayloadSendError::EncodeFailed(reason.clone())),
    };
    match result {
        Ok(body) => Some(body),
        Err(error) => {
            let refused = !matches!(
                error,
                PayloadSendError::UnsupportedPeer(_)
                    | PayloadSendError::NotNegotiated
                    | PayloadSendError::WrongProtocol(_)
                    | PayloadSendError::StaleEpoch
                    | PayloadSendError::Disconnected
            );
            if refused {
                log::warn!(
                    "Sunrise: attachment sync for {:?} not sent: {error:?}",
                    snapshot.holder
                );
            }
            if matches!(error, PayloadSendError::Backpressure) {
                sender.close();
            }
            None
        }
    }
}

#[cfg(test)]
type PairingAttachments = ((AttachmentHolder, u64), Option<EncodedAttachmentSnapshot>);

#[cfg(test)]
struct PairingBodies {
    base: Bodies,
    attachment_sync: std::sync::OnceLock<PairingAttachments>,
}

#[cfg(test)]
impl PairingBodies {
    fn of(staged: &Staged) -> Self {
        Self {
            base: Bodies::of(staged),
            attachment_sync: std::sync::OnceLock::new(),
        }
    }

    fn prepare_attachments(
        &self,
        entity: &EntityState,
        attachments: Option<&InitialAttachmentLookup<'_>>,
        project: &impl Fn(
            AttachmentHolder,
            &mod_api::JavaString,
            &mod_api::JavaString,
            AttachmentSyncInput<'_>,
        ) -> Option<mod_api::Compound>,
    ) {
        self.attachment_sync.get_or_init(|| {
            let holder = if entity.kind == entity_types::PLAYER {
                AttachmentHolder::Player(entity.uuid)
            } else {
                AttachmentHolder::Entity(entity.id as u32)
            };
            let from = sunrise_mod_runtime::attachments::attachment_sync_watermark();
            (
                (holder, from),
                encode_initial_attachment_snapshot(entity, attachments, project),
            )
        });
    }

    fn write_to(&self, viewer: &mut Viewer) -> Option<(AttachmentHolder, u64)> {
        let delimiter = bundle_delimiter();
        let base = self.base.to(viewer);
        let mut attachment_sync_from = None;
        let prepared_sync = viewer.attachment_sender.as_ref().and_then(|sender| {
            let (from, snapshot) = self.attachment_sync.get()?;
            attachment_sync_from = Some(*from);
            prepare_pairing_attachment_sync(sender, snapshot.as_ref()?)
        });
        viewer.out.push(delimiter.clone());
        viewer.out.extend(base.iter().cloned());
        if let Some(sync) = prepared_sync {
            viewer.out.push(sync);
        }
        viewer.out.push(delimiter);
        attachment_sync_from
    }
}

/// A tick's entities: the players' states, then the rest of the level's.
#[derive(Clone, Copy)]
pub(in crate::lan) struct Rows<'a> {
    pub guests: &'a [EntityState],
    pub world: &'a [EntityState],
}

impl<'a> Rows<'a> {
    fn iter(self) -> impl Iterator<Item = &'a EntityState> {
        self.guests.iter().chain(self.world)
    }

    fn get(self, input: usize) -> &'a EntityState {
        match self.guests.get(input) {
            Some(e) => e,
            None => &self.world[input - self.guests.len()],
        }
    }
}

fn fill_standalone_viewer_meta(viewers: &[Viewer], out: &mut Vec<(ConnIncarnation, ViewerCaps)>) {
    out.clear();
    for (idx, v) in viewers.iter().enumerate() {
        let mut dup = 0u64;
        for prev in &viewers[..idx] {
            if prev.entity_id == v.entity_id && prev.sources.is_some() == v.sources.is_some() {
                dup += 1;
            }
        }
        let raw =
            ((v.entity_id as u32 as u64) << 16) | (u64::from(v.sources.is_some()) << 8) | (dup + 1);
        let conn = ConnIncarnation::from_u64(raw).expect("non-zero standalone conn");
        let caps = ViewerCaps {
            sunrise_mod_particles: v.sunrise,
        };
        out.push((conn, caps));
    }
}

fn flush_pending_unpairs(v_idx: usize, viewers: &mut [Viewer], unpair_pending: &mut [Vec<i32>]) {
    if unpair_pending[v_idx].is_empty() {
        return;
    }
    let ids = std::mem::take(&mut unpair_pending[v_idx]);
    let stops = ids.len();
    let v = &mut viewers[v_idx];
    v.out.push(
        play::Clientbound::RemoveEntities(play::RemoveEntities { ids })
            .encode()
            .into(),
    );
    let at = v.out.len();
    for e in v.tracker.events.iter_mut().rev().take(stops) {
        e.at = Some(at);
    }
}

impl Entities {
    pub(in crate::lan) fn tracked_meta(&self, id: u32) -> Option<Arc<Tracked>> {
        self.states.get(id).map(|s| Arc::clone(&s.tracked))
    }

    pub(in crate::lan) fn encode_pair_for_caps(
        &self,
        id: u32,
        output: &TrackOutput,
        caps: ViewerCaps,
    ) -> SmallVec<[Vec<u8>; 8]> {
        if let TrackOutput::Pair { inputs, .. } = output
            && let Some(s) = self.states.get(id)
            && matches!(s.kind, Some(Kind::General))
        {
            return s.encode_general_pair_packets(id, inputs, caps);
        }
        encode_output_for_caps(output, caps)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::lan) fn admit_k9(
        &mut self,
        view: &mut TrackingView<'_, PlayerBody>,
        key: TrackKey<PlayerBody>,
        delivery: Delivery,
        e: &EntityState,
        riding: &Riding,
        initial_viewers: Audience,
        mut kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
        mark_added: bool,
    ) -> bool {
        let id = key.id();
        if view.order().contains(id) {
            return false;
        }
        let Some(mut s) = ServerEntity::new(e, &mut kind, riding) else {
            return false;
        };
        s.seen = self.tick;
        s.added = mark_added;
        s.general_rotation = [e.yaw, e.pitch];
        let row = TrackedRow::new(
            key,
            SentState {
                position: s.base,
                velocity: s.velocity,
                yaw: s.rotation.1 as u8,
                pitch: s.rotation.0 as u8,
                head_yaw: s.head as u8,
                on_ground: s.was_on_ground,
                passengers: SmallVec::from_slice(&s.passengers),
            },
            s.clock,
            delivery,
            s.pairing.clone(),
            section_pack(e.position),
        );
        let (effective_viewers, inputs) = if !initial_viewers.is_empty()
            && !e.bare
            && let Some(k) = s.kind
            && let Some(inp) = s.pairing_inputs(e, k, riding, &s.pairing)
        {
            (initial_viewers, inp)
        } else {
            (Audience::new(), empty_pairing_inputs())
        };
        view.admit(row, effective_viewers, inputs);
        self.states.insert(id, s);
        true
    }

    pub(in crate::lan) fn ensure_aux_for_admitted(
        &mut self,
        order: &TrackOrder<PlayerBody>,
        e: &EntityState,
        riding: &Riding,
        mut kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        let id = e.id as u32;
        if self.states.contains_key(id) {
            return;
        }
        let Some(row) = order.get(id) else {
            return;
        };
        let Some(mut s) = ServerEntity::new(e, &mut kind, riding) else {
            return;
        };
        s.seen = self.tick;
        s.clock = row.clock;
        if !row.pairing.is_empty() {
            s.pairing = row.pairing.clone();
        }
        s.general_rotation = [e.yaw, e.pitch];
        self.states.insert(id, s);
    }

    pub(in crate::lan) fn remove_aux(&mut self, id: u32) {
        self.states.remove(id);
    }

    pub(in crate::lan) fn seed_transient_order(
        &self,
        order: &mut TrackOrder<PlayerBody>,
        rest: &LevelAtRest,
        include_world: bool,
        mut key_and_delivery: impl FnMut(u32) -> Option<(TrackKey<PlayerBody>, Delivery)>,
        mut viewers_of: impl FnMut(u32) -> Audience,
    ) {
        let mut drop_stream = Vec::new();
        let mut view = TrackingView::at_rest(order, rest, &mut drop_stream);
        for (id, s) in self.states.iter() {
            let (key, delivery) = match key_and_delivery(id) {
                Some(pair) => pair,
                None if include_world => (TrackKey::Entity(TrackTag { id }), Delivery::Trackers),
                None => continue,
            };
            let row = TrackedRow::new(
                key,
                SentState {
                    position: s.base,
                    velocity: s.velocity,
                    yaw: s.rotation.1 as u8,
                    pitch: s.rotation.0 as u8,
                    head_yaw: s.head as u8,
                    on_ground: s.was_on_ground,
                    passengers: SmallVec::from_slice(&s.passengers),
                },
                s.clock,
                delivery,
                s.pairing.clone(),
                section_pack(s.base),
            );
            let viewers = viewers_of(id);
            view.admit(row, viewers, empty_pairing_inputs());
        }
    }

    pub(in crate::lan) fn retire_k9(
        &mut self,
        view: &mut TrackingView<'_, PlayerBody>,
        id: u32,
    ) -> bool {
        let retired = view.retire(id);
        self.states.remove(id);
        retired
    }

    pub(in crate::lan) fn prune_retired_aux(&mut self, order: &TrackOrder<PlayerBody>) {
        self.gone.clear();
        for (id, _) in self.states.iter() {
            if !order.contains(id) {
                self.gone.push(id);
            }
        }
        for &id in &self.gone {
            self.states.remove(id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::lan) fn admit_k9_batch(
        &mut self,
        order: &mut TrackOrder<PlayerBody>,
        stream: &mut Vec<TrackOutput>,
        rest: &LevelAtRest,
        entities: &[EntityState],
        riding: &Riding,
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        viewer_meta: &[(ConnIncarnation, ViewerCaps)],
        attachments: Option<&InitialAttachmentLookup<'_>>,
        mut kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        for e in entities {
            let id = e.id as u32;
            if order.contains(id) {
                continue;
            }
            let base_range = match &e.general {
                Some(general) => general.range,
                None => i32::from(track::settings_for_kind(e.kind).0),
            };
            if base_range == 0 {
                continue;
            }
            let mut range = base_range;
            let mut pending = riding.passengers(e.id).to_vec();
            while let Some(passenger_id) = pending.pop() {
                if let Some(passenger) = self.states.get(passenger_id as u32) {
                    range = range.max(passenger.range);
                } else if let Some(passenger) = entities.iter().find(|p| p.id == passenger_id) {
                    range = range.max(i32::from(track::settings_for_kind(passenger.kind).0));
                }
                pending.extend_from_slice(riding.passengers(passenger_id));
            }
            let probe = Probe {
                x: e.position[0],
                z: e.position[2],
                id: e.id,
                range: scaled_range(range, self.range_percent),
                chunk: 0,
                input: 0,
                spectator: e.spectator,
                watching: e.watching,
                hidden: e.hidden,
                general: e.general.is_some(),
            };
            let chunks = [(
                (e.position[0].floor() as i32) >> 4,
                (e.position[2].floor() as i32) >> 4,
            )];
            let mut initial_viewers = Audience::new();
            let mut resolved_kind: Option<Option<Kind>> = None;
            for (v, &(conn, caps)) in viewers.iter().zip(viewer_meta) {
                if v.entity_id == e.id
                    || v.tracker.is_tracking(e.id)
                    || !sees(v, &probe, &chunks, &mut [0])
                {
                    continue;
                }
                let k = *resolved_kind.get_or_insert_with(|| match &e.general {
                    Some(_) => Some(Kind::General),
                    None => kind(e.kind, e.custom_kind.as_deref()).map(Kind::Type),
                });
                if k.is_some_and(|k| v.pairs_with(k)) {
                    initial_viewers.push(conn, caps);
                }
            }
            let mut view = TrackingView::at_rest(order, rest, stream);
            self.admit_k9(
                &mut view,
                TrackKey::Entity(TrackTag { id }),
                Delivery::Trackers,
                e,
                riding,
                initial_viewers,
                |t, c| match resolved_kind {
                    Some(Some(Kind::Type(id))) => Some(id),
                    Some(None) => None,
                    _ => kind(t, c),
                },
                false,
            );
        }
        self.deliver_outputs_to_viewers(
            stream,
            Rows {
                guests: &[],
                world: entities,
            },
            codec_context,
            viewers,
            viewer_meta,
            attachments,
        );
    }

    /// `ChunkMap.addEntity` after this tick's tracking pass: pair now without advancing either clock.
    pub fn pair_after_tick(
        &mut self,
        entities: &[EntityState],
        riding: &Riding,
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        attachments: Option<&InitialAttachmentLookup<'_>>,
        kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        let mut order = self.standalone_order.take().unwrap_or_default();
        let mut stream = std::mem::take(&mut self.standalone_stream);
        let mut viewer_meta = std::mem::take(&mut self.standalone_viewer_meta);
        fill_standalone_viewer_meta(viewers, &mut viewer_meta);
        let rest = LevelAtRest::assert_at_rest(0).expect("standalone tracker at rest");
        self.admit_k9_batch(
            &mut order,
            &mut stream,
            &rest,
            entities,
            riding,
            codec_context,
            viewers,
            &viewer_meta,
            attachments,
            kind,
        );
        self.standalone_order = Some(order);
        self.standalone_stream = stream;
        self.standalone_viewer_meta = viewer_meta;
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// How many passes the level's tracking has run.
    pub fn ticks(&self) -> u32 {
        self.tick
    }

    /// Whether the entity `id` is tracked (it was in the last tick's pass).
    pub fn tracks(&self, id: i32) -> bool {
        self.states.contains_key(id as u32)
    }

    pub fn drained_dirty(&self) -> &[i32] {
        &self.drained_dirty
    }

    pub fn take_drained_dirty(&mut self) -> Vec<i32> {
        std::mem::take(&mut self.drained_dirty)
    }

    #[cfg(test)]
    pub(in crate::lan) fn active_capacity(&self) -> usize {
        self.active.capacity()
    }

    #[cfg(test)]
    pub(in crate::lan) fn reset_scratch_for_test(&mut self) {
        self.active = Vec::new();
        self.starts = Vec::new();
    }

    /// One tick of ChunkMap.tick for standalone callers and tests using the K9 tracking path.
    pub fn tick(
        &mut self,
        entities: &[EntityState],
        riding: &Riding,
        viewers: &mut [Viewer],
        attachments: Option<&InitialAttachmentLookup<'_>>,
        kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        self.tick_with_context(
            &[],
            entities,
            riding,
            &[],
            &sunrise_mod_runtime::attachments::SharedCodecContext::empty(),
            viewers,
            attachments,
            kind,
        );
    }

    /// [`Self::tick`] with borrowed `synced` id ranges and `codec_context` for initial attachment sync.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_with_context(
        &mut self,
        guests: &[EntityState],
        world_entities: &[EntityState],
        riding: &Riding,
        synced: &[(i32, i32)],
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        attachments: Option<&InitialAttachmentLookup<'_>>,
        kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        let rows = Rows {
            guests,
            world: world_entities,
        };
        let mut order = self.standalone_order.take().unwrap_or_default();
        let mut stream = std::mem::take(&mut self.standalone_stream);
        let mut viewer_meta = std::mem::take(&mut self.standalone_viewer_meta);
        fill_standalone_viewer_meta(viewers, &mut viewer_meta);
        let rest = LevelAtRest::assert_at_rest(0).expect("standalone tracker at rest");
        self.sync_standalone_transitions(
            &mut order,
            &mut stream,
            &rest,
            rows,
            riding,
            viewers,
            &viewer_meta,
            kind,
        );
        self.run_k9_pass(
            &mut order,
            &mut stream,
            &rest,
            None,
            rows,
            riding,
            synced,
            codec_context,
            viewers,
            &viewer_meta,
            attachments,
        );
        self.standalone_order = Some(order);
        self.standalone_stream = stream;
        self.standalone_viewer_meta = viewer_meta;
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_standalone_transitions(
        &mut self,
        order: &mut TrackOrder<PlayerBody>,
        stream: &mut Vec<TrackOutput>,
        rest: &LevelAtRest,
        rows: Rows<'_>,
        riding: &Riding,
        viewers: &[Viewer],
        viewer_meta: &[(ConnIncarnation, ViewerCaps)],
        mut kind: impl FnMut(EntityTypeKey, Option<&str>) -> Option<i32>,
    ) {
        self.standalone_present.clear();
        let mut view = TrackingView::at_rest(order, rest, stream);
        for e in rows.iter() {
            let id = e.id as u32;
            self.standalone_present.insert(id);
            if !view.order().contains(id) {
                let delivery = if e.kind == entity_types::PLAYER {
                    viewers
                        .iter()
                        .zip(viewer_meta)
                        .find_map(|(v, &(conn, _))| {
                            (v.sources.is_none() && v.entity_id == e.id)
                                .then_some(Delivery::TrackersAndSelf(conn))
                        })
                        .unwrap_or(Delivery::Trackers)
                } else {
                    Delivery::Trackers
                };
                self.admit_k9(
                    &mut view,
                    TrackKey::Entity(TrackTag { id }),
                    delivery,
                    e,
                    riding,
                    Audience::new(),
                    &mut kind,
                    true,
                );
            }
        }
        self.gone.clear();
        for (id, _) in view.order().iter() {
            if !self.standalone_present.contains(&id) {
                self.gone.push(id);
            }
        }
        let mut retired_idx = 0;
        while retired_idx < self.gone.len() {
            let id = self.gone[retired_idx];
            retired_idx += 1;
            self.retire_k9(&mut view, id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::lan) fn run_k9_pass(
        &mut self,
        order: &mut TrackOrder<PlayerBody>,
        stream: &mut Vec<TrackOutput>,
        rest: &LevelAtRest,
        store_read: Option<&StoreTrackRead<'_>>,
        rows: Rows<'_>,
        riding: &Riding,
        synced: &[(i32, i32)],
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        viewer_meta: &[(ConnIncarnation, ViewerCaps)],
        attachments: Option<&InitialAttachmentLookup<'_>>,
    ) {
        let mut laps = crate::spans::laps();
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;
        self.probes.clear();
        self.chunks.clear();
        self.chunk_index.clear();
        for members in &mut self.chunk_members {
            members.clear();
        }
        self.moved.clear();
        self.is_moved.clear();
        self.quiet.clear();
        self.drained_dirty.clear();
        for (v, &(conn, _)) in viewers.iter_mut().zip(viewer_meta) {
            if v.tracker.k9_cleared {
                self.unpair_scratch.clear();
                for (id, row) in order.iter() {
                    if row.seen_by().contains(conn) {
                        self.unpair_scratch.push(id);
                    }
                }
                let mut view = TrackingView::at_rest(order, rest, stream);
                for &id in &self.unpair_scratch {
                    view.remove_viewer(id, conn);
                }
                v.tracker.k9_cleared = false;
                v.tracker.k9_forgotten.clear();
            } else if !v.tracker.k9_forgotten.is_empty() {
                let mut view = TrackingView::at_rest(order, rest, stream);
                for id in v.tracker.k9_forgotten.drain(..) {
                    view.remove_viewer(id, conn);
                }
            }
        }
        let mut chunk_run: Option<((i32, i32), u32)> = None;
        for (input, e) in rows.iter().enumerate() {
            let key = e.id as u32;
            if !order.contains(key) {
                continue;
            }
            let Some(s) = self.states.get_mut(key) else {
                continue;
            };
            let index = self.probes.len();
            s.seen = now;
            s.index = index;
            let section = section_of(e.position);
            let section_key = section_pack(e.position);
            let moved = s.added
                || section != s.section
                || e.spectator != s.spectator
                || e.watching != s.watching
                || e.hidden != s.hidden;
            if moved {
                s.section = section;
                s.spectator = e.spectator;
                s.watching = e.watching;
                s.hidden = e.hidden;
                self.moved.push(index);
            }
            if order
                .get(key)
                .is_some_and(|r| r.last_section != section_key)
            {
                TrackingView::at_rest(order, rest, stream).set_last_section(key, section_key);
            }
            self.is_moved.push(moved);
            self.quiet.push(
                !moved
                    && !s.added
                    && e.idle
                    && !e.needs_sync
                    && !e.sync_velocity
                    && !s.has_idle_bypass_dirty(key, e, store_read)
                    && e.leash == s.leash,
            );
            let at = (
                (e.position[0].floor() as i32) >> 4,
                (e.position[2].floor() as i32) >> 4,
            );
            let chunk = match chunk_run {
                Some((last, chunk)) if last == at => chunk,
                _ => {
                    let next = self.chunks.len() as u32;
                    let chunk = *self.chunk_index.entry(at).or_insert(next);
                    if chunk == next {
                        self.chunks.push(at);
                        if self.chunk_members.len() == chunk as usize {
                            self.chunk_members.push(Vec::new());
                        }
                    }
                    chunk_run = Some((at, chunk));
                    chunk
                }
            };
            self.chunk_members[chunk as usize].push(index as u32);
            self.probes.push(Probe {
                x: e.position[0],
                z: e.position[2],
                id: e.id,
                range: scaled_range(s.range, self.range_percent),
                chunk,
                input: input as u32,
                spectator: e.spectator,
                watching: e.watching,
                hidden: e.hidden,
                general: e.general.is_some(),
            });
        }
        let mut pending = std::mem::take(&mut self.pending_passengers);
        // ORDER-FREE: a vehicle takes its widest indirect passenger's range into its own probe.
        for (&vehicle, passengers) in &riding.passengers {
            let Some(own) = self.states.get(vehicle as u32).filter(|s| s.seen == now) else {
                continue;
            };
            let (index, mut range) = (own.index, own.range);
            pending.clear();
            pending.extend_from_slice(passengers);
            while let Some(id) = pending.pop() {
                if let Some(s) = self.states.get(id as u32).filter(|s| s.seen == now) {
                    range = range.max(s.range);
                }
                pending.extend_from_slice(riding.passengers(id));
            }
            self.probes[index].range = scaled_range(range, self.range_percent);
        }
        self.pending_passengers = pending;
        laps.lap("lan_track_index");
        self.pairs.clear();
        self.pairs.resize(self.probes.len(), false);
        let mut flags = std::mem::take(&mut self.flags);
        flags.resize_with(viewers.len(), Vec::new);
        let mut starts = std::mem::take(&mut self.starts);
        starts.resize_with(viewers.len(), Vec::new);
        let mut stops = std::mem::take(&mut self.stops);
        stops.resize_with(viewers.len(), Vec::new);
        let mut helds = std::mem::take(&mut self.held);
        helds.resize_with(viewers.len(), Vec::new);
        {
            let mut players: Vec<(
                &Viewer,
                &mut Vec<u8>,
                &mut Vec<usize>,
                &mut Vec<u32>,
                &mut Vec<u8>,
            )> = viewers
                .iter()
                .zip(&mut flags)
                .zip(&mut starts)
                .zip(&mut stops)
                .zip(&mut helds)
                .map(|((((viewer, flags), starts), stops), held)| {
                    (viewer, flags, starts, stops, held)
                })
                .collect();
            let (probes, chunks, members, states, is_moved, moved, order_ref) = (
                &self.probes,
                &self.chunks,
                &self.chunk_members,
                &self.states,
                &self.is_moved,
                &self.moved,
                &*order,
            );
            crate::parallel::par_chunks_mut(&mut players, 16, |players| {
                for (v, flags, starts, stops, held) in players {
                    flags.clear();
                    starts.clear();
                    stops.clear();
                    held.clear();
                    held.resize(chunks.len(), 0);
                    let (chunks, held) = (&**chunks, held.as_mut_slice());
                    let mut kept = 0;
                    let room = sunrise_protocol::viewed_levels::MAX_ENTITIES;
                    let all = v.moved
                        || states
                            .get(v.entity_id as u32)
                            .is_none_or(|s| s.seen != now || is_moved[s.index]);
                    if all {
                        flags.resize(probes.len(), 0);
                        let reach = v.view_distance + 1;
                        let (vx, vz) = (
                            (v.position[0].floor() as i32) >> 4,
                            (v.position[2].floor() as i32) >> 4,
                        );
                        // ORDER-FREE: the chunk list is a slice and each member sets only its own flag.
                        for (&(cx, cz), members) in chunks.iter().zip(members) {
                            if v.sources.is_none()
                                && ((cx - vx).abs() > reach || (cz - vz).abs() > reach)
                                && !super::viewed_levels::view::covers(v.far, cx, cz)
                            {
                                continue;
                            }
                            for &index in members {
                                let index = index as usize;
                                let p = &probes[index];
                                if p.id == v.entity_id || !sees(v, p, chunks, held) {
                                    continue;
                                }
                                if v.tracker.seen.contains_key(&p.id) {
                                    flags[index] = SEES | TRACKS;
                                    kept += 1;
                                } else if v.sources.is_none() || starts.len() + kept < room {
                                    flags[index] = SEES;
                                    starts.push(index);
                                }
                            }
                        }
                    } else if v.tracker.seen.len() * 4 > probes.len() {
                        flags.reserve(probes.len());
                        for (index, (p, &entity_moved)) in probes.iter().zip(is_moved).enumerate() {
                            let tracks = v.tracker.seen.contains_key(&p.id);
                            let flag = if p.id == v.entity_id
                                || (entity_moved && !sees(v, p, chunks, held))
                            {
                                0
                            } else if tracks {
                                kept += 1;
                                SEES | TRACKS
                            } else if entity_moved {
                                starts.push(index);
                                SEES
                            } else {
                                0
                            };
                            flags.push(flag);
                        }
                    } else {
                        flags.resize(probes.len(), 0);
                        // ORDER-FREE: each tracked entity sets only its own flag.
                        for id in v.tracker.seen.keys() {
                            if let Some(s) = states.get(*id as u32).filter(|s| s.seen == now) {
                                flags[s.index] = SEES | TRACKS;
                                kept += 1;
                            }
                        }
                        for &index in moved {
                            let p = &probes[index];
                            let tracks = flags[index] & TRACKS != 0;
                            if p.id != v.entity_id && sees(v, p, chunks, held) {
                                if !tracks {
                                    flags[index] = SEES;
                                    starts.push(index);
                                }
                            } else if tracks {
                                flags[index] = 0;
                                kept -= 1;
                            }
                        }
                    }
                    if kept != v.tracker.seen.len() {
                        // ORDER-FREE: removals coalesce into one RemoveEntities packet per viewer.
                        for &id in v.tracker.seen.keys() {
                            let still_tracked = states
                                .get(id as u32)
                                .is_some_and(|s| s.seen == now && flags[s.index] & TRACKS != 0);
                            if !still_tracked && order_ref.contains(id as u32) {
                                stops.push(id as u32);
                            }
                        }
                    }
                    if v.sources.is_some() {
                        let room = room.saturating_sub(kept);
                        for &index in starts.iter().skip(room) {
                            flags[index] = 0;
                        }
                        starts.truncate(room);
                    }
                }
            });
        }
        for (viewer_stops, &(conn, _)) in stops.iter().zip(viewer_meta) {
            if viewer_stops.is_empty() {
                continue;
            }
            let mut view = TrackingView::at_rest(order, rest, stream);
            for &id in viewer_stops {
                view.remove_viewer(id, conn);
            }
        }
        self.flags = flags;
        self.held = helds;
        for viewer_starts in &starts {
            for &index in viewer_starts {
                self.pairs[index] = true;
            }
        }
        self.starts = starts;
        self.stops = stops;
        let mut active = std::mem::take(&mut self.active);
        active.clear();
        let (quiet, pairs) = (&self.quiet, &self.pairs);
        active.extend(
            order
                .iter()
                .filter_map(|(id, _)| self.states.get(id))
                .filter(|s| s.seen == now && (!quiet[s.index] || pairs[s.index]))
                .map(|s| s.index),
        );
        laps.lap("lan_track_visibility");
        {
            let mut view = TrackingView::at_rest(order, rest, stream);
            for &index in &active {
                let e = rows.get(self.probes[index].input as usize);
                let id = e.id as u32;
                let s = self.states.get_mut(id).expect("an active row is tracked");
                let synced_entity = s.added
                    && e.kind != entity_types::PLAYER
                    && !s.arrow
                    && synced
                        .iter()
                        .any(|&(after, through)| e.id > after && e.id <= through);
                let self_caps = if e.kind == entity_types::PLAYER {
                    viewers
                        .iter()
                        .zip(viewer_meta)
                        .find_map(|(v, &(conn, caps))| {
                            (v.sources.is_none() && v.entity_id == e.id).then_some((conn, caps))
                        })
                        .map(|(conn, caps)| {
                            let target = Delivery::TrackersAndSelf(conn);
                            if view.order().get(id).is_some_and(|r| r.delivery != target) {
                                view.set_delivery(id, target);
                            }
                            caps
                        })
                } else {
                    None
                };
                let pair_new_viewers = |s: &mut ServerEntity,
                                        view: &mut TrackingView<'_, PlayerBody>,
                                        pairs: bool,
                                        flags: &[Vec<u8>]| {
                    if !pairs || e.bare {
                        return;
                    }
                    let Some(kind) = s.kind else {
                        return;
                    };
                    s.general_rotation = [e.yaw, e.pitch];
                    let mut cached_inputs: Option<Option<Arc<PairingInputs>>> = None;
                    for ((v, v_flags), &(conn, caps)) in viewers.iter().zip(flags).zip(viewer_meta)
                    {
                        let f = v_flags[index];
                        if f & TRACKS != 0 || f & SEES == 0 || !v.pairs_with(kind) {
                            continue;
                        }
                        let built = cached_inputs.get_or_insert_with(|| {
                            let pairing = view
                                .order()
                                .get(id)
                                .map(|r| &r.pairing)
                                .unwrap_or(&s.pairing);
                            s.pairing_inputs(e, kind, riding, pairing)
                        });
                        let Some(inputs) = built else {
                            continue;
                        };
                        if view
                            .order()
                            .get(id)
                            .is_some_and(|r| r.seen_by().contains(conn))
                        {
                            view.remove_viewer(id, conn);
                        }
                        view.add_viewer(id, conn, caps, Arc::clone(inputs));
                    }
                };
                let is_moved = self.is_moved[index];
                let run_changes = |s: &mut ServerEntity,
                                   view: &mut TrackingView<'_, PlayerBody>,
                                   drained_dirty: &mut Vec<i32>| {
                    if e.idle
                        && !is_moved
                        && !e.needs_sync
                        && !e.sync_velocity
                        && !s.has_idle_bypass_dirty(id, e, store_read)
                    {
                        s.emit_k9_leash(id, e, view);
                    } else if s.emit_k9_changes(id, e, riding, view, self_caps, store_read) {
                        drained_dirty.push(e.id);
                    }
                };
                if s.added && synced_entity {
                    pair_new_viewers(s, &mut view, self.pairs[index], &self.flags);
                    run_changes(s, &mut view, &mut self.drained_dirty);
                } else if !s.added {
                    run_changes(s, &mut view, &mut self.drained_dirty);
                    pair_new_viewers(s, &mut view, self.pairs[index], &self.flags);
                } else {
                    pair_new_viewers(s, &mut view, self.pairs[index], &self.flags);
                }
                s.added = false;
            }
        }
        for &index in &active {
            let id = self.probes[index].id as u32;
            if let (Some(s), Some(row)) = (self.states.get(id), order.get_mut(id)) {
                row.last_sent.position = s.base;
                row.last_sent.velocity = s.velocity;
                row.last_sent.yaw = s.rotation.1 as u8;
                row.last_sent.pitch = s.rotation.0 as u8;
                row.last_sent.head_yaw = s.head as u8;
                row.last_sent.on_ground = s.was_on_ground;
                if row.last_sent.passengers.as_slice() != s.passengers.as_slice() {
                    row.last_sent.passengers.clear();
                    row.last_sent.passengers.extend_from_slice(&s.passengers);
                }
            }
        }
        self.active = active;
        self.deliver_outputs_to_viewers(
            stream,
            rows,
            codec_context,
            viewers,
            viewer_meta,
            attachments,
        );
        laps.lap("lan_track_diff_encode_fanout");
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::lan) fn deliver_outputs_to_viewers(
        &mut self,
        stream: &mut Vec<TrackOutput>,
        rows: Rows<'_>,
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        viewer_meta: &[(ConnIncarnation, ViewerCaps)],
        attachments: Option<&InitialAttachmentLookup<'_>>,
    ) {
        if stream.is_empty() {
            return;
        }
        self.deliver_index.clear();
        for (idx, &(conn, _)) in viewer_meta.iter().enumerate() {
            self.deliver_index.insert(conn, idx);
        }
        self.unpair_pending.resize_with(viewers.len(), Vec::new);
        for pending in &mut self.unpair_pending {
            pending.clear();
        }
        let want_attachments = attachments.is_some()
            && viewers.iter().any(|v| v.attachment_sender.is_some())
            && stream.iter().any(|o| matches!(o, TrackOutput::Pair { .. }));
        let project =
            want_attachments.then(|| capture_attachment_projection(codec_context.clone(), true));
        if want_attachments {
            self.pair_input_lookup.clear();
            for (input, e) in rows.iter().enumerate() {
                self.pair_input_lookup.insert(e.id as u32, input);
            }
        }
        let mut delimiter_cache: Option<super::Body> = None;
        for output in stream.drain(..) {
            match &output {
                TrackOutput::Unpair { id, to } => {
                    for &(conn, _) in to.iter() {
                        let Some(&v_idx) = self.deliver_index.get(&conn) else {
                            continue;
                        };
                        if viewers[v_idx].tracker.record_unpair(*id as i32, None) {
                            self.unpair_pending[v_idx].push(*id as i32);
                        }
                    }
                }
                TrackOutput::Pair { id, to, .. } => {
                    let id = *id;
                    let split = output.needs_capability_split();
                    let mut sunrise_bodies: Option<SmallVec<[super::Body; 8]>> = None;
                    let mut vanilla_bodies: Option<SmallVec<[super::Body; 8]>> = None;
                    let mut attachment_prepared: Option<
                        Option<((AttachmentHolder, u64), Option<EncodedAttachmentSnapshot>)>,
                    > = None;
                    let tracked = self.tracked_meta(id);
                    for &(conn, caps) in to.iter() {
                        let Some(&v_idx) = self.deliver_index.get(&conn) else {
                            continue;
                        };
                        flush_pending_unpairs(v_idx, viewers, &mut self.unpair_pending);
                        let bodies = if !split || caps.sunrise_mod_particles {
                            sunrise_bodies.get_or_insert_with(|| {
                                let eff = if split { ViewerCaps::SUNRISE } else { caps };
                                self.encode_pair_for_caps(id, &output, eff)
                                    .into_iter()
                                    .map(super::Body::shared)
                                    .collect()
                            })
                        } else {
                            vanilla_bodies.get_or_insert_with(|| {
                                self.encode_pair_for_caps(id, &output, ViewerCaps::VANILLA)
                                    .into_iter()
                                    .map(super::Body::shared)
                                    .collect()
                            })
                        };
                        if bodies.is_empty() {
                            continue;
                        }
                        let v = &mut viewers[v_idx];
                        let mut attachment_sync_from = None;
                        let prepared_sync = v.attachment_sender.as_ref().and_then(|sender| {
                            let entry = attachment_prepared.get_or_insert_with(|| {
                                let project = project.as_ref()?;
                                let &input = self.pair_input_lookup.get(&id)?;
                                let entity = rows.get(input);
                                let holder = if entity.kind == entity_types::PLAYER {
                                    AttachmentHolder::Player(entity.uuid)
                                } else {
                                    AttachmentHolder::Entity(entity.id as u32)
                                };
                                let from =
                                    sunrise_mod_runtime::attachments::attachment_sync_watermark();
                                Some((
                                    (holder, from),
                                    encode_initial_attachment_snapshot(
                                        entity,
                                        attachments,
                                        project,
                                    ),
                                ))
                            });
                            let (from, snapshot) = entry.as_ref()?;
                            attachment_sync_from = Some(*from);
                            prepare_pairing_attachment_sync(sender, snapshot.as_ref()?)
                        });
                        let delimiter = delimiter_cache.get_or_insert_with(bundle_delimiter);
                        v.out.push(delimiter.clone());
                        v.out.extend(bodies.iter().cloned());
                        if let Some(sync) = prepared_sync {
                            v.out.push(sync);
                        }
                        v.out.push(delimiter.clone());
                        let at = v.out.len();
                        if let Some(tracked) = &tracked {
                            v.tracker.record_pair(
                                id as i32,
                                Arc::clone(tracked),
                                Some(at),
                                attachment_sync_from,
                            );
                        }
                    }
                }
                _ => {
                    let split = output.needs_capability_split();
                    let mut sunrise_bodies: Option<SmallVec<[super::Body; 8]>> = None;
                    let mut vanilla_bodies: Option<SmallVec<[super::Body; 8]>> = None;
                    for &(conn, caps) in output.audience().iter() {
                        let Some(&v_idx) = self.deliver_index.get(&conn) else {
                            continue;
                        };
                        flush_pending_unpairs(v_idx, viewers, &mut self.unpair_pending);
                        let bodies = if !split || caps.sunrise_mod_particles {
                            sunrise_bodies.get_or_insert_with(|| {
                                let eff = if split { ViewerCaps::SUNRISE } else { caps };
                                encode_output_for_caps(&output, eff)
                                    .into_iter()
                                    .map(super::Body::shared)
                                    .collect()
                            })
                        } else {
                            vanilla_bodies.get_or_insert_with(|| {
                                encode_output_for_caps(&output, ViewerCaps::VANILLA)
                                    .into_iter()
                                    .map(super::Body::shared)
                                    .collect()
                            })
                        };
                        viewers[v_idx].out.extend(bodies.iter().cloned());
                    }
                }
            }
        }
        for v_idx in 0..viewers.len() {
            flush_pending_unpairs(v_idx, viewers, &mut self.unpair_pending);
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn send_in_order(
        &mut self,
        rows: Rows,
        riding: &Riding,
        synced_ranges: &[(i32, i32)],
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        active: &[usize],
        attachments: Option<&InitialAttachmentLookup<'_>>,
    ) {
        let project = (attachments.is_some()
            && viewers.iter().any(|v| v.attachment_sender.is_some()))
        .then(|| capture_attachment_projection(codec_context.clone(), true));
        for &index in active {
            let e = rows.get(self.probes[index].input as usize);
            let s = self
                .states
                .get_mut(e.id as u32)
                .expect("an active row is tracked");
            self.packets.clear();
            self.self_packets.clear();
            // Paired as it joined, then its first changes go to everyone
            // tracking it, those just paired with it included. Arrows wait for the
            // next tick's send_changes so impact updates (e.g. IN_GROUND) arrive after
            // the client's first tick (#7461).
            let synced = s.added
                && e.kind != entity_types::PLAYER
                && !s.arrow
                && synced_ranges
                    .iter()
                    .any(|&(after, through)| e.id > after && e.id <= through);
            if !s.added || synced {
                // ChunkMap.tick: sendChanges for an entity that changed
                // section, needs sync or is in entity-ticking range. An idle
                // one's update clock stands still and its changes wait.
                if e.idle && !self.is_moved[index] && !e.needs_sync && !e.sync_velocity {
                    s.send_leash(e, &mut self.packets);
                } else {
                    let self_out =
                        (e.kind == entity_types::PLAYER).then_some(&mut self.self_packets);
                    if s.send_changes(e, riding, &mut self.packets, self_out) {
                        self.drained_dirty.push(e.id);
                    }
                }
            }
            s.added = false;
            // Nothing to send: no changes, and nobody starts tracking it.
            if self.packets.is_empty() && self.self_packets.is_empty() && !self.pairs[index] {
                continue;
            }
            let mut encoded = false;
            let mut self_encoded = false;
            let mut pairing: Option<Option<PairingBodies>> = None;
            for (v, flags) in viewers.iter_mut().zip(&self.flags) {
                let f = flags[index];
                if f & TRACKS != 0 {
                    if self.packets.is_empty() {
                        continue;
                    }
                    if !encoded {
                        self.bodies.encode(&self.packets);
                        encoded = true;
                    }
                    v.out.extend(self.bodies.to(v).iter().cloned());
                } else if v.sources.is_none()
                    && v.entity_id == e.id
                    && !self.self_packets.is_empty()
                {
                    if !self_encoded {
                        self.self_bodies.encode(&self.self_packets);
                        self_encoded = true;
                    }
                    v.out.extend(self.self_bodies.to(v).iter().cloned());
                } else if f & SEES != 0
                    && !e.bare
                    && let Some(kind) = s.kind.filter(|&kind| v.pairs_with(kind))
                    && let Some(bodies) = pairing.get_or_insert_with(|| {
                        let mut staged = Staged::default();
                        s.pairing(e, kind, riding, &mut staged)
                            .then(|| PairingBodies::of(&staged))
                    })
                {
                    if let Some(project) = &project
                        && v.attachment_sender.is_some()
                    {
                        bodies.prepare_attachments(e, attachments, project);
                    }
                    let attachment_sync_from = bodies.write_to(v);
                    // The bundle ends here: its changes follow (sendChanges), after
                    // what a mod sends for the pairing.
                    let at = v.out.len();
                    if synced && !self.packets.is_empty() {
                        if !encoded {
                            self.bodies.encode(&self.packets);
                            encoded = true;
                        }
                        v.out.extend(self.bodies.to(v).iter().cloned());
                    }
                    if v.tracker
                        .seen
                        .insert(e.id, Arc::clone(&s.tracked))
                        .is_none()
                    {
                        v.tracker.events.push(TrackEvent {
                            start: true,
                            entity: e.id,
                            tracked: Arc::clone(&s.tracked),
                            at: Some(at),
                            attachment_sync_from,
                        });
                    }
                }
            }
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn send_on_threads(
        &mut self,
        rows: Rows,
        riding: &Riding,
        synced_ranges: &[(i32, i32)],
        codec_context: &sunrise_mod_runtime::attachments::SharedCodecContext,
        viewers: &mut [Viewer],
        now: u32,
        attachments: Option<&InitialAttachmentLookup<'_>>,
    ) {
        /// One entity's part of the tick: its changes and its pairing, encoded.
        struct Made<'s> {
            index: usize,
            state: &'s mut ServerEntity,
            changes: Bodies,
            self_changes: Bodies,
            pairing: Option<PairingBodies>,
            synced: bool,
            drained_dirty: bool,
        }
        let Self {
            states,
            pairs,
            is_moved,
            flags,
            probes,
            quiet,
            drained_dirty,
            ..
        } = self;
        let mut laps = crate::spans::laps();
        let mut made: Vec<Made> = states
            .iter_mut()
            .filter(|(_, s)| s.seen == now && (!quiet[s.index] || pairs[s.index]))
            .map(|(_, state)| Made {
                index: state.index,
                state,
                changes: Bodies::default(),
                self_changes: Bodies::default(),
                pairing: None,
                synced: false,
                drained_dirty: false,
            })
            .collect();
        let (pairs, is_moved) = (&*pairs, &*is_moved);
        sunrise_threads::par_chunks_mut(&mut made, 64, |part| {
            let mut packets = Staged::default();
            let mut self_packets = Staged::default();
            for m in part {
                let (s, e) = (&mut *m.state, rows.get(probes[m.index].input as usize));
                packets.clear();
                self_packets.clear();
                // As in `send_in_order`: paired as it joined, its first changes go out with
                // the pairing; an idle one sends only its leash.
                m.synced = s.added
                    && e.kind != entity_types::PLAYER
                    && !s.arrow
                    && synced_ranges
                        .iter()
                        .any(|&(after, through)| e.id > after && e.id <= through);
                if !s.added || m.synced {
                    if e.idle && !is_moved[m.index] && !e.needs_sync && !e.sync_velocity {
                        s.send_leash(e, &mut packets);
                    } else {
                        let self_out =
                            (e.kind == entity_types::PLAYER).then_some(&mut self_packets);
                        m.drained_dirty = s.send_changes(e, riding, &mut packets, self_out);
                    }
                }
                s.added = false;
                m.changes.encode(&packets);
                if !self_packets.is_empty() {
                    m.self_changes.encode(&self_packets);
                }
                if pairs[m.index]
                    && !e.bare
                    && let Some(kind) = s.kind
                {
                    packets.clear();
                    m.pairing = s
                        .pairing(e, kind, riding, &mut packets)
                        .then(|| PairingBodies::of(&packets));
                }
            }
        });
        for m in &made {
            if m.drained_dirty {
                drained_dirty.push(probes[m.index].id);
            }
        }
        // Nothing to send and nobody to pair with.
        made.retain(|m| {
            !m.changes.all.is_empty() || !m.self_changes.all.is_empty() || m.pairing.is_some()
        });
        // Only a new, eligible negotiated tracker causes an encode. Mod codecs
        // run on the server owner; parallel packet assembly consumes only bytes.
        if attachments.is_some() && viewers.iter().any(|v| v.attachment_sender.is_some()) {
            let project = capture_attachment_projection(codec_context.clone(), true);
            for m in &made {
                if let (Some(pairing), Some(kind)) = (&m.pairing, m.state.kind)
                    && viewers.iter().zip(&*flags).any(|(v, flags)| {
                        flags[m.index] & (TRACKS | SEES) == SEES
                            && v.attachment_sender.is_some()
                            && v.pairs_with(kind)
                    })
                {
                    let entity = rows.get(probes[m.index].input as usize);
                    pairing.prepare_attachments(entity, attachments, &project);
                }
            }
        }
        laps.lap("lan_track_diff_encode");
        let made = &made;
        let mut clients: Vec<(&mut Viewer, &Vec<u8>)> = viewers.iter_mut().zip(&*flags).collect();
        sunrise_threads::par_chunks_mut(&mut clients, 4, |part| {
            for (v, flags) in part {
                for m in made {
                    let f = flags[m.index];
                    if f & TRACKS != 0 {
                        v.out.extend(m.changes.to(v).iter().cloned());
                    } else if v.sources.is_none()
                        && v.entity_id == probes[m.index].id
                        && !m.self_changes.all.is_empty()
                    {
                        v.out.extend(m.self_changes.to(v).iter().cloned());
                    } else if f & SEES != 0
                        && let Some(pairing) = &m.pairing
                        && m.state.kind.is_some_and(|kind| v.pairs_with(kind))
                    {
                        let attachment_sync_from = pairing.write_to(v);
                        // As `send_in_order`: the bundle ends before its changes.
                        let at = v.out.len();
                        if m.synced {
                            v.out.extend(m.changes.to(v).iter().cloned());
                        }
                        let id = probes[m.index].id;
                        if v.tracker
                            .seen
                            .insert(id, Arc::clone(&m.state.tracked))
                            .is_none()
                        {
                            v.tracker.events.push(TrackEvent {
                                start: true,
                                entity: id,
                                tracked: Arc::clone(&m.state.tracked),
                                at: Some(at),
                                attachment_sync_from,
                            });
                        }
                    }
                }
            }
        });
        laps.lap("lan_track_fanout");
    }
}

#[cfg(test)]
mod general_pair_tests;
#[cfg(test)]
mod late_pair_tests;

#[cfg(test)]
#[path = "entity/send_bench.rs"]
mod send_bench;

#[cfg(test)]
pub(super) fn with_synced_tags(names: &'static [&'static str], run: impl FnOnce()) {
    with_synced_tags_codec(
        names,
        mod_api::AttachmentSyncCodec {
            encode: |value, _, _| Ok(Some(value.clone())),
            decode: |value, _| Ok(value.clone()),
        },
        run,
    );
}

#[cfg(test)]
fn with_synced_tags_codec(
    names: &'static [&'static str],
    codec: mod_api::AttachmentSyncCodec<mod_api::Compound>,
    run: impl FnOnce(),
) {
    struct Declare(
        &'static [&'static str],
        mod_api::AttachmentSyncCodec<mod_api::Compound>,
    );
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Declare {
        fn register(
            &self,
            registrar: &mut dyn mod_api::Registrar,
            _: &mod_api::RegistrationContext,
        ) {
            for &name in self.0 {
                registrar
                    .register_attachment_type(
                        mod_api::AttachmentDescriptor::new(name, mod_api::Compound::default)
                            .sync(self.1),
                    )
                    .unwrap();
            }
        }
    }
    let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
        "test",
        Box::new(Declare(names, codec)),
    )]
    .into();
    mod_platform::testing::with_mods(mods.clone(), || {
        mod_platform::__private::part_tests::install_parts_fixture(&mods).unwrap();
        run();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_protocol::entity_data::{Value, serializer};

    #[test]
    fn encode_rounds_ties_toward_positive_infinity() {
        assert_eq!(encode(-2.5 / 4096.0), -2);
        assert_eq!(encode(2.5 / 4096.0), 3);
    }

    fn state(x: f64) -> EntityState {
        EntityState {
            id: 7,
            uuid: 1,
            kind: entity_types::ZOMBIE,
            position: [x, 64.0, 0.0],
            on_ground: true,
            ..EntityState::default()
        }
    }

    fn float_entry(index: u8, value: f32) -> DataEntry {
        DataEntry {
            index,
            serializer: serializer::FLOAT,
            value: Value::Float(value),
        }
    }

    fn int_entry(index: u8, value: i32) -> DataEntry {
        DataEntry {
            index,
            serializer: serializer::INT,
            value: Value::Int(value),
        }
    }

    #[test]
    fn states_are_written_over_last_ticks_in_place() {
        let mut states = States::default();
        let e = states.add(1, 1, entity_types::ZOMBIE);
        e.position = [1.0, 2.0, 3.0];
        e.dirty_meta.push(float_entry(9, 20.0));
        e.equipment.push((0, None));
        let dirty = e.dirty_meta.as_ptr();
        states.push(state(2.0));
        states.clear();
        let e = states.add(3, 3, entity_types::HUSK);
        let fresh = EntityState {
            id: 3,
            uuid: 3,
            kind: entity_types::HUSK,
            ..EntityState::default()
        };
        assert_eq!(*e, fresh);
        assert_eq!(e.dirty_meta.as_ptr(), dirty);
        assert_eq!(states.as_slice(), std::slice::from_ref(&fresh));
        let custom = states.add_custom(4, 4, entity_types::MARKER, "test:thing");
        assert_eq!(custom.custom_kind.as_deref(), Some("test:thing"));
    }

    fn added(e: &EntityState) -> ServerEntity {
        ServerEntity::new(e, &mut |_, _| Some(100), &Riding::default()).unwrap()
    }

    fn changes(s: &mut ServerEntity, e: &EntityState) -> Vec<play::Clientbound> {
        let mut out = Staged::default();
        s.send_changes(e, &Riding::default(), &mut out, None);
        out.packets
    }

    fn data_packets(out: &[play::Clientbound]) -> Vec<&SetEntityData> {
        out.iter()
            .filter_map(|p| match p {
                play::Clientbound::SetEntityData(d) => Some(d),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn moves_go_out_every_update_interval() {
        let mut s = added(&state(0.0));
        let mut spawn = Staged::default();
        assert!(s.pairing(&state(0.0), Kind::Type(100), &Riding::default(), &mut spawn));
        assert!(matches!(
            spawn.packets[..],
            [play::Clientbound::AddEntity(_)]
        ));
        assert!(matches!(
            changes(&mut s, &state(0.0))[..],
            [play::Clientbound::MoveEntityPos(_)]
        ));
        assert!(changes(&mut s, &state(0.5)).is_empty());
        assert!(changes(&mut s, &state(0.5)).is_empty());
        assert!(matches!(
            changes(&mut s, &state(0.5))[..],
            [play::Clientbound::MoveEntityPos(_)]
        ));
        for _ in 0..2 {
            changes(&mut s, &state(40.0));
        }
        let jump = changes(&mut s, &state(40.0));
        assert!(matches!(jump[0], play::Clientbound::EntityPositionSync(_)));
    }

    #[test]
    fn a_knocked_back_mob_is_sent_at_once() {
        let mut s = added(&state(0.0));
        changes(&mut s, &state(0.0));
        let mut knocked = state(0.3);
        knocked.velocity = [0.2, 0.3, 0.0];
        knocked.needs_sync = true;
        let out = changes(&mut s, &knocked);
        assert!(
            matches!(
                out[..],
                [
                    play::Clientbound::SetEntityMotion(_),
                    play::Clientbound::MoveEntityPos(_)
                ]
            ),
            "{out:?}"
        );
    }

    #[test]
    fn a_projectile_marked_hurt_sends_its_motion_after_its_update() {
        let mut e = state(0.0);
        e.kind = entity_types::SNOWBALL;
        let mut s = added(&e);
        changes(&mut s, &e);
        e.velocity = [0.0, -0.03, 0.0];
        e.sync_velocity = true;
        let out = changes(&mut s, &e);
        assert!(
            matches!(&out[..], [play::Clientbound::SetEntityMotion(m)] if m.velocity == [0.0, -0.03, 0.0]),
            "{out:?}"
        );
        e.sync_velocity = false;
        assert!(changes(&mut s, &e).is_empty());
    }

    #[test]
    fn fireballs_bundle_their_motion_with_their_power() {
        let mut e = state(0.0);
        e.kind = entity_types::FIREBALL;
        e.on_ground = false;
        e.acceleration = Some(0.1);
        let mut s = added(&e);
        e.acceleration = Some(0.05);
        e.velocity = [0.0, 0.0, 0.5];
        let out = changes(&mut s, &e);
        assert!(matches!(
            out[..],
            [
                play::Clientbound::BundleDelimiter(_),
                play::Clientbound::SetEntityMotion(_),
                play::Clientbound::ProjectilePower(play::ProjectilePower { power, .. }),
                play::Clientbound::BundleDelimiter(_),
                play::Clientbound::MoveEntityPos(_),
            ] if power == 0.05
        ));
    }

    #[test]
    fn a_still_timeout_syncs_the_position_at_once() {
        let mut e = state(0.0);
        e.sync_when_precise = true;
        let mut s = added(&e);
        changes(&mut s, &e);
        e.precise = true;
        assert!(matches!(
            changes(&mut s, &e)[..],
            [play::Clientbound::EntityPositionSync(_)]
        ));
        assert!(changes(&mut s, &e).is_empty());
    }

    #[test]
    fn a_changed_attribute_modifier_is_sent_without_dirt() {
        let speed = |modifiers| AttributeSnapshot {
            attribute: 26,
            base: 0.23,
            modifiers,
        };
        let drinking = play::AttributeModifier {
            id: "minecraft:drinking".into(),
            amount: -0.25,
            operation: 0,
        };
        let mut e = state(0.0);
        e.attributes = vec![speed(Vec::new())];
        let mut s = added(&e);
        changes(&mut s, &e);
        e.attributes = vec![speed(vec![drinking])];
        for _ in 0..2 {
            assert!(changes(&mut s, &e).is_empty());
        }
        let out = changes(&mut s, &e);
        assert!(matches!(
            &out[..],
            [play::Clientbound::UpdateAttributes(p)] if p.values == e.attributes
        ));
    }

    #[test]
    fn arrows_send_position_and_rotation_every_update() {
        let mut e = state(0.0);
        e.kind = entity_types::ARROW;
        let mut s = added(&e);
        assert!(matches!(
            changes(&mut s, &e)[..],
            [play::Clientbound::MoveEntityPosRot(_)]
        ));
    }

    #[test]
    fn an_item_stopped_by_a_block_needs_full_precision() {
        let mut item = state(0.0);
        item.kind = entity_types::ITEM;
        item.position = [0.3, 64.0, 0.3];
        assert!(!full_precision_required(&item, [1, 0, 0]));
        item.vertical_collision = true;
        assert!(full_precision_required(&item, [1, 0, 0]));
        item.vertical_collision = false;
        item.horizontal_collision = true;
        assert!(full_precision_required(&item, [1, 0, 0]));
        item.position[2] = 0.5;
        assert!(!full_precision_required(&item, [1, 0, 0]));
        item.position[2] = 0.3;
        assert!(!full_precision_required(&item, [0, 9, 0]));
        item.kind = entity_types::ZOMBIE;
        assert!(!full_precision_required(&item, [1, 0, 0]));
    }

    #[test]
    fn precise_entities_sync_their_position() {
        let mut e = state(0.0);
        e.kind = entity_types::TNT;
        e.precise = true;
        let mut s = added(&e);
        assert!(matches!(
            changes(&mut s, &e)[..],
            [play::Clientbound::EntityPositionSync(_)]
        ));
    }

    #[test]
    fn dirty_data_refreshes_the_pairing_snapshot_and_attributes_send_on_their_own() {
        let speed = |base| AttributeSnapshot {
            attribute: 26,
            base,
            modifiers: Vec::new(),
        };
        let mut e = state(0.0);
        e.attributes = vec![speed(0.23)];
        let mut s = added(&e);
        changes(&mut s, &e);
        e.dirty_attributes = vec![speed(0.3)];
        for _ in 0..2 {
            assert!(changes(&mut s, &e).is_empty());
        }
        let out = changes(&mut s, &e);
        assert!(data_packets(&out).is_empty());
        assert!(matches!(
            &out[..],
            [play::Clientbound::UpdateAttributes(p)] if p.values == vec![speed(0.3)]
        ));
        e.dirty_attributes.clear();
        let health = float_entry(9, 5.0);
        e.dirty_meta = vec![health.clone()];
        e.pairing_meta = Some(PairingSnapshot::new(vec![health.clone()]));
        let out = changes(&mut s, &e);
        assert!(matches!(
            &out[..],
            [play::Clientbound::SetEntityData(d)] if d.values == vec![health.to_wire()]
        ));
        let mut spawn = Staged::default();
        assert!(s.pairing(&e, Kind::Type(100), &Riding::default(), &mut spawn));
        assert_eq!(data_packets(&spawn.packets).len(), 1);
    }

    #[test]
    fn an_item_frame_sends_its_dirty_data_every_ten_ticks_once() {
        let mut e = state(0.0);
        e.kind = entity_types::ITEM_FRAME;
        let mut s = added(&e);
        e.dirty_meta = vec![int_entry(10, 3)];
        let out = changes(&mut s, &e);
        assert_eq!(data_packets(&out).len(), 1);
    }

    #[test]
    fn equipment_sends_only_the_changes() {
        let mut e = state(0.0);
        let mut s = added(&e);
        changes(&mut s, &e);
        e.equipment.push((0, Some(Stack::new(5, 1))));
        let out = changes(&mut s, &e);
        assert!(
            out.iter()
                .any(|p| matches!(p, play::Clientbound::SetEquipment(_)))
        );
        assert!(changes(&mut s, &e).is_empty());
        e.equipment.clear();
        let out = changes(&mut s, &e);
        let Some(play::Clientbound::SetEquipment(eq)) = out.first() else {
            panic!("expected equipment");
        };
        assert_eq!(eq.slots, vec![(0, None)]);
    }

    #[test]
    fn a_lead_tied_and_untied_reaches_the_clients() {
        let link = |out: &[play::Clientbound]| {
            out.iter().find_map(|p| match p {
                play::Clientbound::SetEntityLink(l) => Some((l.source, l.dest)),
                _ => None,
            })
        };
        let mut e = state(0.0);
        let mut s = added(&e);
        changes(&mut s, &e);
        e.leash = Some(7);
        assert_eq!(link(&changes(&mut s, &e)), Some((e.id, 7)));
        assert_eq!(link(&changes(&mut s, &e)), None);
        e.leash = None;
        assert_eq!(link(&changes(&mut s, &e)), Some((e.id, 0)));
    }

    struct Client {
        chunks: crate::fast_hash::FxHashSet<(i32, i32)>,
        tracker: Tracker,
        sent: Vec<super::super::Body>,
    }

    impl Client {
        fn new() -> Self {
            Self {
                chunks: (-4..4).flat_map(|x| (-4..4).map(move |z| (x, z))).collect(),
                tracker: Tracker::default(),
                sent: Vec::new(),
            }
        }

        fn tick(&mut self, level: &mut Entities, entities: &[EntityState]) {
            self.sent.clear();
            let mut viewers = [Viewer {
                entity_id: 1,
                spectator: false,
                permission: 0,
                sunrise: true,
                general_entity: true,
                attachment_sender: None,
                moved: false,
                position: [0.0, 64.0, 0.0],
                view_distance: 10,
                chunks: &self.chunks,
                sources: None,
                far: &[],
                tracker: &mut self.tracker,
                out: &mut self.sent,
            }];
            level.tick(entities, &Riding::default(), &mut viewers, None, |_, _| {
                Some(100)
            });
        }
    }

    #[test]
    fn a_client_loses_what_leaves_range_or_the_level() {
        let mut level = Entities::default();
        let mut c = Client::new();
        let mut e = state(0.0);
        c.tick(&mut level, std::slice::from_ref(&e));
        assert!(c.tracker.is_tracking(7));
        e.position[0] = 200.0;
        c.tick(&mut level, std::slice::from_ref(&e));
        assert!(!c.tracker.is_tracking(7));
        e.position[0] = 0.0;
        c.tick(&mut level, std::slice::from_ref(&e));
        c.tick(&mut level, &[]);
        assert!(!c.tracker.is_tracking(7));
        assert!(level.is_empty());
    }

    #[test]
    fn pairing_and_unpairing_are_kept_for_the_game() {
        let mut level = Entities::default();
        let mut c = Client::new();
        let zombie = state(0.0);
        c.tick(&mut level, std::slice::from_ref(&zombie));
        let events = c.tracker.take_events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].start && events[0].entity == 7);
        assert_eq!(&*events[0].tracked.kind, "minecraft:zombie");
        c.tick(&mut level, &[]);
        let events = c.tracker.take_events();
        assert!(
            matches!(&events[..], [e] if !e.start && e.entity == 7),
            "{events:?}"
        );
    }

    fn decode_body(body: &super::super::Body) -> play::Clientbound {
        let mut r = sunrise_protocol::buf::Reader::new(body);
        let id = r.varint().unwrap();
        play::Clientbound::decode(id, r.rest()).unwrap()
    }

    #[test]
    fn vanilla_projection_omits_empty_entity_data_packet() {
        let mod_particle = DataEntry {
            index: 10,
            serializer: serializer::PARTICLE,
            value: Value::Particle(sunrise_protocol::entity_data::Particle {
                id: sunrise_protocol::entity_data::MOD_PARTICLE_ID,
                data: Some(sunrise_protocol::entity_data::ParticleData::Mod {
                    name: "test:spark".into(),
                    options: Vec::new(),
                }),
            }),
        };
        let chunks = crate::fast_hash::FxHashSet::default();
        let mut tracker_s = Tracker::default();
        let mut tracker_v = Tracker::default();
        let mut out_s = Vec::new();
        let mut out_v = Vec::new();
        let sunrise_viewer = Viewer {
            entity_id: 1,
            spectator: false,
            permission: 0,
            sunrise: true,
            general_entity: true,
            attachment_sender: None,
            moved: false,
            position: [0.0, 64.0, 0.0],
            view_distance: 10,
            chunks: &chunks,
            sources: None,
            far: &[],
            tracker: &mut tracker_s,
            out: &mut out_s,
        };
        let vanilla_viewer = Viewer {
            entity_id: 2,
            spectator: false,
            permission: 0,
            sunrise: false,
            general_entity: false,
            attachment_sender: None,
            moved: false,
            position: [0.0, 64.0, 0.0],
            view_distance: 10,
            chunks: &chunks,
            sources: None,
            far: &[],
            tracker: &mut tracker_v,
            out: &mut out_v,
        };
        let mut only_mod = Staged::default();
        only_mod.push_data(7, std::slice::from_ref(&mod_particle));
        let bodies = Bodies::of(&only_mod);
        assert_eq!(bodies.to(&sunrise_viewer).len(), 1);
        assert!(bodies.to(&vanilla_viewer).is_empty());

        let health = float_entry(9, 12.0);
        let mut mixed = Staged::default();
        mixed.push_data(7, &[health.clone(), mod_particle]);
        let bodies = Bodies::of(&mixed);
        assert_eq!(bodies.to(&sunrise_viewer).len(), 1);
        assert_eq!(bodies.to(&vanilla_viewer).len(), 1);
        assert!(matches!(
            decode_body(&bodies.to(&vanilla_viewer)[0]),
            play::Clientbound::SetEntityData(d) if d.id == 7 && d.values == vec![health.to_wire()]
        ));
    }

    #[test]
    fn drained_dirty_tracks_only_entities_that_ran_send_dirty() {
        for parallel in [false, true] {
            let mut level = Entities {
                send_apart_always: Some(parallel),
                ..Entities::default()
            };
            let mut c = Client::new();
            let mut zombie = state(0.0);
            zombie.dirty_meta = vec![float_entry(9, 10.0)];
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert!(level.drained_dirty().is_empty());

            zombie.dirty_meta.clear();
            zombie.idle = true;
            zombie.leash = Some(1);
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert!(level.drained_dirty().is_empty());

            zombie.dirty_meta = vec![float_entry(9, 10.0)];
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert_eq!(level.drained_dirty(), &[7]);
            assert_eq!(level.take_drained_dirty(), vec![7]);
            assert!(level.drained_dirty().is_empty());

            zombie.idle = false;
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert_eq!(level.drained_dirty(), &[7]);
            assert_eq!(level.take_drained_dirty(), vec![7]);
            assert!(level.drained_dirty().is_empty());

            zombie.dirty_meta.clear();
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert!(level.drained_dirty().is_empty());
        }
    }

    #[test]
    fn bare_idle_entity_keeps_equipment_and_attributes_intact() {
        let speed = |base| AttributeSnapshot {
            attribute: 26,
            base,
            modifiers: Vec::new(),
        };
        let orig_equipment = vec![(0, Some(Stack::new(5, 1)))];
        let orig_attributes = vec![speed(0.23)];
        for parallel in [false, true] {
            let mut level = Entities {
                send_apart_always: Some(parallel),
                ..Entities::default()
            };
            let mut c = Client::new();
            let mut zombie = state(0.0);
            zombie.equipment = orig_equipment.clone();
            zombie.attributes = orig_attributes.clone();
            c.tick(&mut level, std::slice::from_ref(&zombie));
            assert!(c.tracker.is_tracking(7));

            zombie.idle = true;
            zombie.bare = true;
            zombie.equipment.clear();
            zombie.attributes.clear();
            zombie.dirty_meta.clear();
            zombie.dirty_attributes.clear();
            for _ in 0..4 {
                c.tick(&mut level, std::slice::from_ref(&zombie));
                assert!(level.drained_dirty().is_empty());
                let pkts: Vec<_> = c.sent.iter().map(decode_body).collect();
                assert!(
                    !pkts.iter().any(|p| matches!(
                        p,
                        play::Clientbound::SetEquipment(_) | play::Clientbound::UpdateAttributes(_)
                    )),
                    "bare idle tick emitted unexpected packets: {pkts:?}"
                );
            }

            let updated_speed = speed(0.35);
            zombie.dirty_attributes = vec![updated_speed.clone()];
            c.tick(&mut level, std::slice::from_ref(&zombie));
            let pkts: Vec<_> = c.sent.iter().map(decode_body).collect();
            assert!(
                pkts.iter().any(|p| matches!(
                    p,
                    play::Clientbound::UpdateAttributes(a)
                        if a.id == 7 && a.values == vec![updated_speed.clone()]
                )),
                "expected UpdateAttributes on bare idle dirty_attributes: {pkts:?}"
            );
            assert!(
                !pkts
                    .iter()
                    .any(|p| matches!(p, play::Clientbound::SetEquipment(_))),
                "bare idle tick must not emit SetEquipment: {pkts:?}"
            );

            zombie.idle = false;
            zombie.bare = false;
            zombie.dirty_attributes.clear();
            zombie.equipment = orig_equipment.clone();
            zombie.attributes = orig_attributes.clone();
            for _ in 0..4 {
                c.tick(&mut level, std::slice::from_ref(&zombie));
                let pkts: Vec<_> = c.sent.iter().map(decode_body).collect();
                assert!(
                    !pkts.iter().any(|p| matches!(
                        p,
                        play::Clientbound::SetEquipment(_) | play::Clientbound::UpdateAttributes(_)
                    )),
                    "restored non-bare tick emitted unexpected diff: {pkts:?}"
                );
            }
        }
    }

    #[test]
    fn player_receives_own_dirty_data_and_buffered_attributes() {
        let speed = |base| AttributeSnapshot {
            attribute: 26,
            base,
            modifiers: Vec::new(),
        };
        for parallel in [false, true] {
            let mut level = Entities {
                send_apart_always: Some(parallel),
                ..Entities::default()
            };
            let chunks: crate::fast_hash::FxHashSet<(i32, i32)> =
                (-4..4).flat_map(|x| (-4..4).map(move |z| (x, z))).collect();
            let mut own_tracker = Tracker::default();
            let mut other_tracker = Tracker::default();
            let mut remote_tracker = Tracker::default();
            let sources: &[((i32, i32), i32)] = &[((0, 0), 4)];
            let mut player = EntityState {
                id: 1,
                uuid: 1,
                kind: entity_types::PLAYER,
                position: [0.0, 64.0, 0.0],
                on_ground: true,
                ..EntityState::default()
            };
            let mut step = |level: &mut Entities,
                            p: &EntityState|
             -> (
                Vec<play::Clientbound>,
                Vec<play::Clientbound>,
                Vec<play::Clientbound>,
            ) {
                let mut own_out = Vec::new();
                let mut other_out = Vec::new();
                let mut remote_out = Vec::new();
                let mut viewers = [
                    Viewer {
                        entity_id: 1,
                        spectator: false,
                        permission: 0,
                        sunrise: true,
                        general_entity: true,
                        attachment_sender: None,
                        moved: false,
                        position: [0.0, 64.0, 0.0],
                        view_distance: 10,
                        chunks: &chunks,
                        sources: None,
                        far: &[],
                        tracker: &mut own_tracker,
                        out: &mut own_out,
                    },
                    Viewer {
                        entity_id: 2,
                        spectator: false,
                        permission: 0,
                        sunrise: true,
                        general_entity: true,
                        attachment_sender: None,
                        moved: false,
                        position: [0.0, 64.0, 0.0],
                        view_distance: 10,
                        chunks: &chunks,
                        sources: None,
                        far: &[],
                        tracker: &mut other_tracker,
                        out: &mut other_out,
                    },
                    Viewer {
                        entity_id: 1,
                        spectator: false,
                        permission: 0,
                        sunrise: true,
                        general_entity: true,
                        attachment_sender: None,
                        moved: false,
                        position: [0.0, 64.0, 0.0],
                        view_distance: 10,
                        chunks: &chunks,
                        sources: Some(sources),
                        far: &[],
                        tracker: &mut remote_tracker,
                        out: &mut remote_out,
                    },
                ];
                level.tick(
                    std::slice::from_ref(p),
                    &Riding::default(),
                    &mut viewers,
                    None,
                    |_, _| Some(100),
                );
                (
                    own_out.iter().map(decode_body).collect(),
                    other_out.iter().map(decode_body).collect(),
                    remote_out.iter().map(decode_body).collect(),
                )
            };

            let (own, _, remote) = step(&mut level, &player);
            assert!(own.is_empty());
            assert!(remote.is_empty());

            player.position[0] = 0.25;
            player.head_yaw = 45.0;
            let health = float_entry(9, 15.0);
            player.dirty_meta = vec![health.clone()];
            let (own, other, remote) = step(&mut level, &player);
            assert!(matches!(
                &own[..],
                [play::Clientbound::SetEntityData(d)] if d.id == 1 && d.values == vec![health.to_wire()]
            ));
            assert!(
                other
                    .iter()
                    .any(|p| matches!(p, play::Clientbound::SetEntityData(d) if d.id == 1))
            );
            assert!(
                other
                    .iter()
                    .any(|p| matches!(p, play::Clientbound::MoveEntityPos(_)))
            );
            assert!(remote.is_empty());
            assert_eq!(level.drained_dirty(), &[1]);

            player.dirty_meta.clear();
            player.dirty_attributes = vec![speed(0.15)];
            let (own, other, _) = step(&mut level, &player);
            assert!(own.is_empty());
            assert!(other.is_empty());

            player.dirty_attributes = vec![speed(0.2)];
            let (own, other, remote) = step(&mut level, &player);
            assert!(matches!(
                &own[..],
                [play::Clientbound::UpdateAttributes(p)] if p.id == 1 && p.values == vec![speed(0.2)]
            ));
            assert!(matches!(
                &other[..],
                [play::Clientbound::UpdateAttributes(p)] if p.id == 1 && p.values == vec![speed(0.2)]
            ));
            assert!(remote.is_empty());

            player.dirty_attributes = vec![speed(0.25)];
            let (own, other, _) = step(&mut level, &player);
            assert!(own.is_empty());
            assert!(other.is_empty());

            player.dirty_attributes.clear();
            let (own, other, _) = step(&mut level, &player);
            assert!(matches!(
                &own[..],
                [play::Clientbound::UpdateAttributes(p)] if p.id == 1 && p.values == vec![speed(0.25)]
            ));
            assert!(matches!(
                &other[..],
                [play::Clientbound::UpdateAttributes(p)] if p.id == 1 && p.values == vec![speed(0.25)]
            ));
        }
    }

    #[test]
    fn k9_admit_dirty_mixed_caps_and_retire_flow_through_track_order() {
        let mut level = Entities::default();
        let mut order: TrackOrder<PlayerBody> = TrackOrder::new();
        let mut stream: Vec<TrackOutput> = Vec::new();
        let rest = LevelAtRest::assert_at_rest(0).expect("at rest");
        let riding = Riding::default();
        let codec_context = sunrise_mod_runtime::attachments::SharedCodecContext::empty();
        let chunks: crate::fast_hash::FxHashSet<(i32, i32)> = [(0, 0)].into_iter().collect();
        let mut sunrise_tracker = Tracker::default();
        let mut vanilla_tracker = Tracker::default();
        let mut sunrise_out = Vec::new();
        let mut vanilla_out = Vec::new();
        let viewer_meta = [
            (ConnIncarnation::from_u64(10).unwrap(), ViewerCaps::SUNRISE),
            (ConnIncarnation::from_u64(20).unwrap(), ViewerCaps::VANILLA),
        ];
        let mut zombie = state(0.0);
        zombie.id = 42;
        zombie.uuid = 42;
        {
            let mut view = TrackingView::at_rest(&mut order, &rest, &mut stream);
            assert!(level.admit_k9(
                &mut view,
                TrackKey::Entity(TrackTag { id: 42 }),
                Delivery::Trackers,
                &zombie,
                &riding,
                Audience::new(),
                |_, _| Some(99),
                true,
            ));
        }
        assert!(order.contains(42));
        {
            let mut viewers = [
                Viewer {
                    entity_id: 1,
                    spectator: false,
                    permission: 0,
                    sunrise: true,
                    general_entity: true,
                    attachment_sender: None,
                    moved: true,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut sunrise_tracker,
                    out: &mut sunrise_out,
                },
                Viewer {
                    entity_id: 2,
                    spectator: false,
                    permission: 0,
                    sunrise: false,
                    general_entity: false,
                    attachment_sender: None,
                    moved: true,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut vanilla_tracker,
                    out: &mut vanilla_out,
                },
            ];
            level.run_k9_pass(
                &mut order,
                &mut stream,
                &rest,
                None,
                Rows {
                    guests: &[],
                    world: std::slice::from_ref(&zombie),
                },
                &riding,
                &[],
                &codec_context,
                &mut viewers,
                &viewer_meta,
                None,
            );
        }
        assert!(sunrise_tracker.is_tracking(42));
        assert!(vanilla_tracker.is_tracking(42));
        assert_eq!(order.get(42).unwrap().seen_by().len(), 2);
        sunrise_out.clear();
        vanilla_out.clear();
        let mod_particle = DataEntry {
            index: 12,
            serializer: serializer::PARTICLE,
            value: Value::Particle(sunrise_protocol::entity_data::Particle {
                id: sunrise_protocol::entity_data::MOD_PARTICLE_ID,
                data: Some(sunrise_protocol::entity_data::ParticleData::Mod {
                    name: "test:spark".into(),
                    options: Vec::new(),
                }),
            }),
        };
        let health = float_entry(9, 15.0);
        zombie.dirty_meta = vec![mod_particle.clone(), health.clone()];
        zombie.pairing_meta = Some(PairingSnapshot::new(vec![mod_particle, health.clone()]));
        {
            let mut viewers = [
                Viewer {
                    entity_id: 1,
                    spectator: false,
                    permission: 0,
                    sunrise: true,
                    general_entity: true,
                    attachment_sender: None,
                    moved: false,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut sunrise_tracker,
                    out: &mut sunrise_out,
                },
                Viewer {
                    entity_id: 2,
                    spectator: false,
                    permission: 0,
                    sunrise: false,
                    general_entity: false,
                    attachment_sender: None,
                    moved: false,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut vanilla_tracker,
                    out: &mut vanilla_out,
                },
            ];
            level.run_k9_pass(
                &mut order,
                &mut stream,
                &rest,
                None,
                Rows {
                    guests: &[],
                    world: std::slice::from_ref(&zombie),
                },
                &riding,
                &[],
                &codec_context,
                &mut viewers,
                &viewer_meta,
                None,
            );
        }
        let decode_all = |bodies: &[super::super::Body]| -> Vec<play::Clientbound> {
            bodies
                .iter()
                .map(|b| {
                    let mut r = sunrise_protocol::buf::Reader::new(b);
                    let id = r.varint().unwrap();
                    play::Clientbound::decode(id, r.rest()).unwrap()
                })
                .collect()
        };
        let sunrise_pkts = decode_all(&sunrise_out);
        let vanilla_pkts = decode_all(&vanilla_out);
        let sunrise_data = data_packets(&sunrise_pkts);
        let vanilla_data = data_packets(&vanilla_pkts);
        assert!(
            matches!(sunrise_data.as_slice(), [d] if d.id == 42 && d.values.len() == 2),
            "unexpected sunrise packets: {sunrise_pkts:?}"
        );
        assert!(
            matches!(vanilla_data.as_slice(), [d] if d.id == 42 && d.values == vec![health.to_wire()]),
            "unexpected vanilla packets: {vanilla_pkts:?}"
        );
        assert_eq!(level.drained_dirty(), &[42]);
        sunrise_out.clear();
        vanilla_out.clear();
        {
            let mut view = TrackingView::at_rest(&mut order, &rest, &mut stream);
            assert!(level.retire_k9(&mut view, 42));
        }
        assert!(!order.contains(42));
        {
            let mut viewers = [
                Viewer {
                    entity_id: 1,
                    spectator: false,
                    permission: 0,
                    sunrise: true,
                    general_entity: true,
                    attachment_sender: None,
                    moved: false,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut sunrise_tracker,
                    out: &mut sunrise_out,
                },
                Viewer {
                    entity_id: 2,
                    spectator: false,
                    permission: 0,
                    sunrise: false,
                    general_entity: false,
                    attachment_sender: None,
                    moved: false,
                    position: [0.0, 64.0, 0.0],
                    view_distance: 10,
                    chunks: &chunks,
                    sources: None,
                    far: &[],
                    tracker: &mut vanilla_tracker,
                    out: &mut vanilla_out,
                },
            ];
            level.deliver_outputs_to_viewers(
                &mut stream,
                Rows {
                    guests: &[],
                    world: &[],
                },
                &codec_context,
                &mut viewers,
                &viewer_meta,
                None,
            );
        }
        assert!(!sunrise_tracker.is_tracking(42));
        assert!(!vanilla_tracker.is_tracking(42));
        assert!(matches!(
            decode_all(&sunrise_out).as_slice(),
            [play::Clientbound::RemoveEntities(r)] if r.ids == [42]
        ));
        assert!(matches!(
            decode_all(&vanilla_out).as_slice(),
            [play::Clientbound::RemoveEntities(r)] if r.ids == [42]
        ));
    }
}
