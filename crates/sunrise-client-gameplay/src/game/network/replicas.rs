use super::replica_facts::EndpointFactTable;
use mod_api::{EntityId, EntityTypeKey, PlayerRecord, ReplicaSerial};
use std::fmt;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::remote::minecarts::CartLerp;
use sunrise_protocol::packets::play::AttributeSnapshot;
use sunrise_sim::{
    fast_hash::FxHashMap,
    lan::view_transition::{InvalidTransition, RoleBinding, ViewEpoch, ViewRole, ViewTransition},
    pose::SizeAnswer,
    store::{
        barrier::{BarrierActive, StoreBarrier},
        base::{EntityBase, RemovalReason},
        classes_generated::{ClassId, EffectId, EqRule, SlotSpec, class_spec, kind_spec},
        column::SlotColumn,
        entity_store::{EntityStore, StoreView},
        key::{EntityKey, Occupant},
        occupant::ClientOccupant,
        sim_caps::{Retire, RetireReason},
        synced::{
            SyncedEffects,
            identity::IdentifiedSlotMut,
            receive::{SyncedReceiveTarget, SyncedWireValue, assign_wire_identified},
            write::SyncedHost,
        },
    },
};
use sunrise_world::{
    attributes::Instance, linear_interpolation::LinearInterpolation,
    stepped_interpolation::SteppedInterpolation,
};

/// An exact client replica: one wire id held by one replica, never a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplicaId {
    pub wire: EntityId,
    pub serial: ReplicaSerial,
}

/// The session counter of replica serials; it outlives every registry.
#[derive(Clone, Copy, Debug)]
pub struct ReplicaSerials {
    next: Option<ReplicaSerial>,
    next_player_record: u64,
}

impl Default for ReplicaSerials {
    fn default() -> Self {
        Self {
            next: Some(ReplicaSerial::FIRST),
            next_player_record: 1,
        }
    }
}

impl ReplicaSerials {
    /// The next `PlayerRecord`; panics only after `u64::MAX` records in one session.
    pub fn next_player_record(&mut self) -> PlayerRecord {
        let raw = self.next_player_record;
        self.next_player_record = raw
            .checked_add(1)
            .expect("a session mints fewer than u64::MAX player records");
        PlayerRecord::new(raw).expect("player record counter starts at 1")
    }

    /// The next serial; panics only after `u64::MAX` replicas in one session.
    pub fn mint(&mut self) -> ReplicaSerial {
        let serial = self
            .next
            .expect("a session mints fewer than u64::MAX replicas");
        self.next = serial.next();
        serial
    }
}

/// Why a registry refused a transition; a refusal leaves the registry untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionRefused {
    Invalid(InvalidTransition),
    /// The incoming binding of this registry's role is not later than the one it holds.
    Stale {
        role: ViewRole,
        held: ViewEpoch,
        incoming: ViewEpoch,
    },
}

impl fmt::Display for TransitionRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(invalid) => fmt::Display::fmt(invalid, f),
            Self::Stale {
                role,
                held,
                incoming,
            } => write!(
                f,
                "view role {role:?} holds epoch {} and cannot rebind to epoch {}",
                held.get(),
                incoming.get()
            ),
        }
    }
}

impl std::error::Error for TransitionRefused {}

/// Vanilla `LivingEntity` head-yaw easing (`lerpHeadTo` / `lerpHeadRotationStep`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HeadRotationStep {
    pub target: f32,
    pub steps: u16,
}

impl HeadRotationStep {
    pub fn set_target(&mut self, head_yaw: f32, steps: u16) {
        self.target = head_yaw;
        self.steps = steps;
    }

    pub fn cancel(&mut self) {
        self.steps = 0;
    }

    pub fn step(&mut self, cur_head_yaw: f32) -> f32 {
        if self.steps == 0 {
            return cur_head_yaw;
        }
        let from = f64::from(cur_head_yaw);
        let a = 1.0 / f64::from(self.steps);
        let next = from + a * sunrise_core::mth::wrap_degrees_f64(f64::from(self.target) - from);
        self.steps -= 1;
        next as f32
    }
}

/// The client-only pose state of one replica: the previous tick's values and what interpolates it.
#[derive(Clone, Debug)]
pub struct LivePose {
    pub old_pos: Vec3,
    pub old_yaw: f32,
    pub old_pitch: f32,
    pub head_yaw: f32,
    pub old_head_yaw: f32,
    pub codec_base: Vec3,
    pub tick_count: i32,
    pub size_answer: Option<SizeAnswer>,
    pub linear: Option<LinearInterpolation>,
    pub head_step: Option<HeadRotationStep>,
    pub stepped: Option<SteppedInterpolation>,
    pub mod_fire_immune: bool,
}

impl LivePose {
    pub fn new(pos: Vec3, yaw: f32, pitch: f32) -> Self {
        Self {
            old_pos: pos,
            old_yaw: yaw,
            old_pitch: pitch,
            head_yaw: yaw,
            old_head_yaw: yaw,
            codec_base: pos,
            tick_count: 0,
            size_answer: None,
            linear: None,
            head_step: None,
            stepped: None,
            mod_fire_immune: false,
        }
    }

    /// `Entity.getViewYRot`: a living entity looks along its head, any other along its body.
    pub fn view_y_rot(&self, base: &EntityBase, is_living: bool) -> f32 {
        if is_living { self.head_yaw } else { base.yaw }
    }

    /// `Entity.baseTick` and `LivingEntity.tick`: the current values become the previous tick's.
    pub fn advance_old(&mut self, base: &EntityBase) {
        self.old_pos = base.position();
        self.old_yaw = base.yaw;
        self.old_pitch = base.pitch;
        self.old_head_yaw = self.head_yaw;
    }
}

/// The three `DisplayEntity` latches a synced-data update raises for the next client tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayLatches {
    pub update_start_tick: bool,
    pub update_interpolation_duration: bool,
    pub update_render_state: bool,
}

impl DisplayLatches {
    pub const fn any(&self) -> bool {
        self.update_start_tick || self.update_interpolation_duration || self.update_render_state
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// What the renderer must rebuild for one replica.
#[derive(Clone, Debug, Default)]
pub struct Presentation {
    pub latches: DisplayLatches,
    pub render_version: u64,
}

/// An owned copy of a replica's pose, kept after the replica itself is gone.
#[derive(Clone, Debug)]
pub struct OwnedPose {
    pub pos: Vec3,
    pub old_pos: Vec3,
    pub yaw: f32,
    pub old_yaw: f32,
    pub pitch: f32,
    pub old_pitch: f32,
    pub head_yaw: f32,
    pub old_head_yaw: f32,
    pub eye_height: f32,
    pub kind: EntityTypeKey,
}

/// The camera left on its last subject when that replica was retired.
#[derive(Clone, Debug)]
pub struct DetachedCamera {
    pub subject: Option<ReplicaId>,
    pub snapshot: OwnedPose,
}

/// The old player's attributes a respawn carries to the new player (`handleRespawn`).
#[derive(Clone, Debug, Default)]
pub struct PendingLocalAttributes {
    pub keep_modifiers: bool,
    pub modifiers_lost: bool,
    pub instances: Vec<(String, Instance)>,
    pub early: Vec<Vec<AttributeSnapshot>>,
}

/// Ownership metadata for a remote fishing hook replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteHookOwner {
    pub owner: u32,
    pub owner_fishing: bool,
}

/// One view role's replica registry: wire id to exact replica, plus the per-replica client columns.
pub struct ReplicaRegistry {
    binding: RoleBinding,
    by_wire: FxHashMap<EntityId, (EntityKey, ReplicaSerial)>,
    by_key: FxHashMap<EntityKey, EntityId>, // LOOKUP
    local: Option<(EntityId, EntityKey, ReplicaSerial)>,
    live_poses: SlotColumn<LivePose>,
    present: SlotColumn<Presentation>,
    cart_lerps: SlotColumn<CartLerp>,
    hook_owners: SlotColumn<RemoteHookOwner>,
    pending_local_attributes: Option<(ReplicaId, PendingLocalAttributes)>,
    player_records_by_uuid: FxHashMap<u128, PlayerRecord>, // LOOKUP
    player_uuids_by_record: FxHashMap<PlayerRecord, u128>, // LOOKUP
}

impl fmt::Debug for ReplicaRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicaRegistry")
            .field("binding", &self.binding)
            .field("by_wire", &self.by_wire)
            .field("by_key", &self.by_key)
            .field("local", &self.local)
            .field("live_poses", &self.live_poses)
            .field("present", &self.present)
            .field("cart_lerps_len", &self.cart_lerps.len())
            .field("hook_owners", &self.hook_owners)
            .field("pending_local_attributes", &self.pending_local_attributes)
            .field("player_records_by_uuid", &self.player_records_by_uuid)
            .field("player_uuids_by_record", &self.player_uuids_by_record)
            .finish()
    }
}

impl ReplicaRegistry {
    pub fn new(binding: RoleBinding) -> Self {
        Self {
            binding,
            by_wire: FxHashMap::default(),
            by_key: FxHashMap::default(),
            local: None,
            live_poses: SlotColumn::new(),
            present: SlotColumn::new(),
            cart_lerps: SlotColumn::new(),
            hook_owners: SlotColumn::new(),
            pending_local_attributes: None,
            player_records_by_uuid: FxHashMap::default(),
            player_uuids_by_record: FxHashMap::default(),
        }
    }

    pub const fn binding(&self) -> RoleBinding {
        self.binding
    }

    pub const fn role(&self) -> ViewRole {
        self.binding.role
    }

    /// The exact handle of whatever replica holds `wire` now.
    pub fn mint_by_wire(&self, wire: EntityId) -> Option<ReplicaId> {
        let &(_, serial) = self.by_wire.get(&wire)?;
        Some(ReplicaId { wire, serial })
    }

    /// The storage key only while the same replica still holds the wire id.
    pub fn resolve_exact(&self, replica: ReplicaId) -> Option<EntityKey> {
        match self.by_wire.get(&replica.wire) {
            Some(&(key, serial)) if serial == replica.serial => Some(key),
            _ => None,
        }
    }

    /// The storage key of whatever replica holds `wire` now.
    pub fn key_by_wire(&self, wire: EntityId) -> Option<EntityKey> {
        self.by_wire.get(&wire).map(|&(key, _)| key)
    }

    /// `key_by_wire` for a packet's signed entity id; zero holds no replica.
    pub fn key_by_wire_i32(&self, wire: i32) -> Option<EntityKey> {
        self.key_by_wire(EntityId::from_wire(wire)?)
    }

    /// Mints or returns the session-scoped `PlayerRecord` for `uuid`, stable across respawn and tracking re-entry.
    pub fn ensure_player_record(
        &mut self,
        serials: &mut ReplicaSerials,
        uuid: u128,
    ) -> PlayerRecord {
        if let Some(&record) = self.player_records_by_uuid.get(&uuid) {
            return record;
        }
        let record = serials.next_player_record();
        self.player_records_by_uuid.insert(uuid, record);
        self.player_uuids_by_record.insert(record, uuid);
        record
    }

    /// Retires `uuid`'s `PlayerRecord` (`PlayerInfoRemove`); a later sighting mints a fresh one.
    pub fn retire_player_record(&mut self, uuid: u128) -> Option<PlayerRecord> {
        let record = self.player_records_by_uuid.remove(&uuid)?;
        self.player_uuids_by_record.remove(&record);
        Some(record)
    }

    /// The session-scoped `PlayerRecord` for `uuid`, if sighted in this session.
    pub fn player_record_of(&self, uuid: u128) -> Option<PlayerRecord> {
        self.player_records_by_uuid.get(&uuid).copied()
    }

    /// The profile UUID bound to `record` in this session, if live.
    pub fn uuid_of_player_record(&self, record: PlayerRecord) -> Option<u128> {
        self.player_uuids_by_record.get(&record).copied()
    }

    /// Drops the session's `PlayerRecord` map on disconnect.
    pub fn clear_player_records(&mut self) {
        self.player_records_by_uuid.clear();
        self.player_uuids_by_record.clear();
    }

    /// The wire id a storage key is bound under now.
    pub fn wire_of_key(&self, key: EntityKey) -> Option<EntityId> {
        self.by_key.get(&key).copied()
    }

    /// Every bound `(wire, key, serial)`, in no particular order.
    pub fn iter_wire(&self) -> impl Iterator<Item = (EntityId, EntityKey, ReplicaSerial)> + '_ {
        self.by_wire
            .iter()
            .map(|(&wire, &(key, serial))| (wire, key, serial))
    }

    /// `AddEntity`: binds a new replica under a new serial and returns the one it retired, if any.
    pub fn attach(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        let serial = serials.mint();
        let retired = self
            .by_wire
            .insert(wire, (key, serial))
            .map(|(old_key, old)| {
                self.forget_key(old_key);
                ReplicaId { wire, serial: old }
            });
        self.by_key.insert(key, wire);
        (ReplicaId { wire, serial }, retired)
    }

    /// Retires the replica holding `wire`, if any; retiring the local replica drops its carry.
    pub fn detach(&mut self, wire: EntityId) -> Option<ReplicaId> {
        let (key, serial) = self.by_wire.remove(&wire)?;
        self.forget_key(key);
        if self
            .local
            .is_some_and(|(local_wire, ..)| local_wire == wire)
        {
            self.local = None;
            self.pending_local_attributes = None;
        }
        Some(ReplicaId { wire, serial })
    }

    fn forget_key(&mut self, key: EntityKey) {
        self.by_key.remove(&key);
        self.live_poses.remove(key);
        self.present.remove(key);
        self.cart_lerps.remove(key);
        self.clear_remote_hook_owner(key);
    }

    /// `Login`: admits the local player as an endpoint with an empty carry that queues its early attributes.
    pub fn login_endpoint(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        self.pending_local_attributes = None;
        let (fresh, retired) = self.bind_local(serials, wire, key);
        self.pending_local_attributes = Some((fresh, PendingLocalAttributes::default()));
        (fresh, retired)
    }

    /// Respawn: the previous local replica retires and the new one mints a new serial, taking over the carry.
    pub fn respawn_local(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        self.bind_local(serials, wire, key)
    }

    fn bind_local(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        let prior = self.local_id();
        let carry = self.pending_local_attributes.take();
        let (fresh, mut retired) = self.attach(serials, wire, key);
        if let Some(prior) = prior.filter(|prior| prior.wire != wire) {
            retired = retired.or(self.detach(prior.wire));
        }
        self.local = Some((wire, key, fresh.serial));
        self.pending_local_attributes = carry
            .filter(|&(bound, _)| Some(bound) == prior)
            .map(|(_, pending)| (fresh, pending));
        (fresh, retired)
    }

    /// Moves the replica `replica` onto the body at `key`, keeping its serial; `false` when it is no longer held.
    pub fn rebind_body(&mut self, replica: ReplicaId, key: EntityKey) -> bool {
        let Some(old_key) = self.resolve_exact(replica) else {
            return false;
        };
        if old_key == key {
            return true;
        }
        self.by_wire.insert(replica.wire, (key, replica.serial));
        self.by_key.remove(&old_key);
        self.by_key.insert(key, replica.wire);
        if let Some(pose) = self.live_poses.remove(old_key) {
            self.live_poses.insert(key, pose);
        }
        if let Some(present) = self.present.remove(old_key) {
            self.present.insert(key, present);
        }
        if let Some(cart_lerp) = self.cart_lerps.remove(old_key) {
            self.cart_lerps.insert(key, cart_lerp);
        }
        if let Some(hook_owner) = self.hook_owners.remove(old_key) {
            self.hook_owners.insert(key, hook_owner);
        }
        if let Some((wire, local_key, _)) = self.local.as_mut()
            && *wire == replica.wire
        {
            *local_key = key;
        }
        true
    }

    pub fn local(&self) -> Option<(EntityKey, ReplicaSerial)> {
        self.local.map(|(_, key, serial)| (key, serial))
    }

    pub fn is_local_key(&self, key: EntityKey) -> bool {
        self.local.is_some_and(|(_, local_key, _)| local_key == key)
    }

    /// The exact handle of the local player's replica.
    pub fn local_id(&self) -> Option<ReplicaId> {
        self.local
            .map(|(wire, _, serial)| ReplicaId { wire, serial })
    }

    /// Retires every replica of this registry; the registry stays bound to its role.
    pub fn retire_all(&mut self) {
        self.by_wire.clear();
        self.by_key.clear();
        self.local = None;
        self.live_poses = SlotColumn::new();
        self.present = SlotColumn::new();
        self.cart_lerps = SlotColumn::new();
        self.hook_owners = SlotColumn::new();
        self.pending_local_attributes = None;
    }

    /// Retires the replica holding `wire` from the registry, endpoint facts and store, detaching its riding there.
    pub fn retire_local(
        &mut self,
        store: &mut EntityStore<ClientOccupant>,
        facts: &mut EndpointFactTable,
        wire: EntityId,
        reason: RemovalReason,
    ) -> Option<(EntityKey, ReplicaId)> {
        let key = self.key_by_wire(wire)?;
        let replica = self.detach(wire)?;
        facts.remove(key);
        let mut edit = store.edit();
        edit.stop_riding(ClientOccupant(key));
        edit.eject_passengers(ClientOccupant(key));
        edit.remove(key, reason);
        Some((key, replica))
    }

    pub fn live_pose(&self, key: EntityKey) -> Option<&LivePose> {
        self.live_poses.get(key)
    }

    pub fn live_pose_mut(&mut self, key: EntityKey) -> Option<&mut LivePose> {
        self.live_poses.get_mut(key)
    }

    pub fn set_live_pose(&mut self, key: EntityKey, pose: LivePose) {
        self.live_poses.insert(key, pose);
    }

    pub fn iter_live_poses(&self) -> impl Iterator<Item = (EntityKey, &LivePose)> {
        self.live_poses.iter()
    }

    pub fn iter_live_poses_mut(&mut self) -> impl Iterator<Item = (EntityKey, &mut LivePose)> {
        self.live_poses.iter_mut()
    }

    pub fn cart_lerp(&self, key: EntityKey) -> Option<&CartLerp> {
        self.cart_lerps.get(key)
    }

    pub fn cart_lerp_mut(&mut self, key: EntityKey) -> Option<&mut CartLerp> {
        self.cart_lerps.get_mut(key)
    }

    pub fn set_cart_lerp(&mut self, key: EntityKey, lerp: CartLerp) {
        self.cart_lerps.insert(key, lerp);
    }

    pub fn remove_cart_lerp(&mut self, key: EntityKey) -> Option<CartLerp> {
        self.cart_lerps.remove(key)
    }

    pub fn has_cart_lerp(&self, key: EntityKey) -> bool {
        self.cart_lerps.contains(key)
    }

    pub fn hook_owner(&self, key: EntityKey) -> Option<RemoteHookOwner> {
        self.hook_owners.get(key).copied()
    }

    pub fn set_hook_owner(&mut self, key: EntityKey, meta: RemoteHookOwner) {
        self.hook_owners.insert(key, meta);
    }

    pub fn register_remote_hook_owner(&mut self, key: EntityKey, owner: u32) {
        for (_, meta) in self.hook_owners.iter_mut() {
            if meta.owner == owner {
                meta.owner_fishing = false;
            }
        }
        self.hook_owners.insert(
            key,
            RemoteHookOwner {
                owner,
                owner_fishing: true,
            },
        );
    }

    pub fn clear_remote_hook_owner(&mut self, key: EntityKey) -> Option<RemoteHookOwner> {
        let removed = self.hook_owners.remove(key)?;
        for (_, meta) in self.hook_owners.iter_mut() {
            if meta.owner == removed.owner {
                meta.owner_fishing = false;
            }
        }
        Some(removed)
    }

    pub fn iter_hook_owners(&self) -> impl Iterator<Item = (EntityKey, &RemoteHookOwner)> {
        self.hook_owners.iter()
    }

    pub fn has_remote_hook(&self, key: EntityKey) -> bool {
        self.hook_owners.contains(key)
    }

    pub fn presentation(&self, key: EntityKey) -> Option<&Presentation> {
        self.present.get(key)
    }

    pub fn presentation_mut(&mut self, key: EntityKey) -> Option<&mut Presentation> {
        self.present.get_mut(key)
    }

    pub fn ensure_presentation_mut(&mut self, key: EntityKey) -> &mut Presentation {
        if !self.present.contains(key) {
            self.present.insert(key, Presentation::default());
        }
        self.present
            .get_mut(key)
            .expect("the presentation row was just ensured")
    }

    /// Start of a client tick: every pose its own tick does not step takes its current values as the previous ones.
    pub fn advance_old_poses(
        &mut self,
        store: &StoreView<'_, ClientOccupant>,
        ticks_itself: impl Fn(EntityKey) -> bool,
    ) {
        for (key, pose) in self.live_poses.iter_mut() {
            if !ticks_itself(key)
                && let Some(base) = store.base(key)
            {
                pose.advance_old(base);
            }
        }
    }

    /// Frees vacated slots in every per-replica column once the store's barrier allows it.
    pub fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        let mut freed = 0;
        freed += self.live_poses.compact(barrier)?;
        freed += self.present.compact(barrier)?;
        freed += self.cart_lerps.compact(barrier)?;
        freed += self.hook_owners.compact(barrier)?;
        Ok(freed)
    }

    pub fn pending_local_attributes(&self) -> Option<(ReplicaId, &PendingLocalAttributes)> {
        self.pending_local_attributes
            .as_ref()
            .map(|(replica, pending)| (*replica, pending))
    }

    pub fn pending_local_attributes_mut(
        &mut self,
    ) -> Option<(ReplicaId, &mut PendingLocalAttributes)> {
        self.pending_local_attributes
            .as_mut()
            .map(|(replica, pending)| (*replica, pending))
    }

    /// Binds `pending` to `replica`, retiring any carry a prior replica left.
    pub fn set_pending_local_attributes(
        &mut self,
        replica: ReplicaId,
        pending: PendingLocalAttributes,
    ) {
        self.pending_local_attributes = Some((replica, pending));
    }

    /// The carry only for `expected`; a carry bound to any other replica is stale and dropped.
    pub fn take_pending_local_attributes(
        &mut self,
        expected: ReplicaId,
    ) -> Option<PendingLocalAttributes> {
        let (replica, pending) = self.pending_local_attributes.take()?;
        (replica == expected).then_some(pending)
    }

    pub fn clear_pending_local_attributes(&mut self) {
        self.pending_local_attributes = None;
    }

    /// Retires and rebinds when `transition` rebuilds this registry's role; any other registry is untouched.
    pub fn apply(&mut self, transition: &ViewTransition) -> Result<bool, TransitionRefused> {
        transition.validate().map_err(TransitionRefused::Invalid)?;
        if !transition.retires(self.binding.role) {
            return Ok(false);
        }
        if let Some(incoming) = transition.binding_for(self.binding.role) {
            if incoming.epoch <= self.binding.epoch {
                return Err(TransitionRefused::Stale {
                    role: self.binding.role,
                    held: self.binding.epoch,
                    incoming: incoming.epoch,
                });
            }
            self.binding = incoming;
        }
        self.retire_all();
        Ok(true)
    }

    pub fn len(&self) -> usize {
        self.by_wire.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_wire.is_empty()
    }
}

/// Canonical entity type name for a replica kind, covering vanilla and mod-registered types.
pub fn replica_kind_name(kind: EntityTypeKey) -> Option<&'static str> {
    kind_spec(kind)
        .map(|spec| spec.id)
        .or_else(|| mod_api::__private::entity_type_name(kind))
}

/// Side marker for the dispatcher that runs `on_assign` effects after a client packet wrote a slot.
pub enum Client {}

/// The client bodies of every `onSyncedDataUpdated` override the generator places in an `on_assign` list.
pub trait ClientEffectBodies<O: Occupant> {
    fn refresh_dimensions(&mut self, at: O);
    fn living_set_pos_to_bed(&mut self, at: O);
    fn living_sync_use_item(&mut self, at: O);
    fn local_player_sync_use_item(&mut self, at: O);
    fn local_player_elytra_sound(&mut self, at: O);
    fn mannequin_update_skin(&mut self, at: O);
    fn display_update_culling(&mut self, at: O);
    fn display_set_pos_rot_interp_length(&mut self, at: O);
    fn display_latch_start_tick(&mut self, at: O);
    fn display_latch_interpolation_duration(&mut self, at: O);
    fn display_latch_render_state(&mut self, at: O);
    fn armadillo_reset_state_ticks(&mut self, at: O);
    fn camel_sync_dash_cooldown(&mut self, at: O);
    fn nautilus_sync_dash_cooldown(&mut self, at: O);
    fn frog_pose_animations(&mut self, at: O);
    fn steering_on_synced(&mut self, at: O);
    fn sniffer_sync_state_and_dimensions(&mut self, at: O);
    fn ender_dragon_sync_phase(&mut self, at: O);
    fn armor_stand_sync_client_flags(&mut self, at: O);
    fn hanging_set_direction(&mut self, at: O);
    fn item_frame_on_item_changed(&mut self, at: O);
    fn hanging_recalculate_bounding_box(&mut self, at: O);
    fn enderman_play_stare_sound(&mut self, at: O);
    fn guardian_reset_attack_target(&mut self, at: O);
    fn phantom_update_size_info(&mut self, at: O);
    fn shulker_rebuild_bounding_box(&mut self, at: O);
    fn breeze_pose_animations(&mut self, at: O);
    fn cube_mob_sync_size(&mut self, at: O);
    fn sulfur_cube_sync_fuse(&mut self, at: O);
    fn warden_pose_animations(&mut self, at: O);
    fn fishing_hook_sync_hooked_entity(&mut self, at: O);
    fn fishing_hook_sync_biting(&mut self, at: O);
    fn arrow_sync_in_ground_shake(&mut self, at: O);
    fn command_cart_sync_last_output(&mut self, at: O);
    fn command_cart_sync_command(&mut self, at: O);
}

/// Runs `SyncedEffects<Client, O>` over any `ClientEffectBodies`; the orphan rule bars a blanket impl on the bodies themselves.
pub struct ClientEffects<'a, H: ?Sized>(pub &'a mut H);

impl<O: Occupant, H: ClientEffectBodies<O> + ?Sized> SyncedEffects<Client, O>
    for ClientEffects<'_, H>
{
    fn run_effect(&mut self, at: O, effect: EffectId) {
        let host = &mut *self.0;
        match effect {
            EffectId::RefreshDimensions => host.refresh_dimensions(at),
            EffectId::LivingSetPosToBed => host.living_set_pos_to_bed(at),
            EffectId::LivingSyncUseItem => host.living_sync_use_item(at),
            EffectId::LocalPlayerSyncUseItem => host.local_player_sync_use_item(at),
            EffectId::LocalPlayerElytraSound => host.local_player_elytra_sound(at),
            EffectId::MannequinUpdateSkin => host.mannequin_update_skin(at),
            EffectId::DisplayUpdateCulling => host.display_update_culling(at),
            EffectId::DisplaySetPosRotInterpLength => host.display_set_pos_rot_interp_length(at),
            EffectId::DisplayLatchStartTick => host.display_latch_start_tick(at),
            EffectId::DisplayLatchInterpolationDuration => {
                host.display_latch_interpolation_duration(at)
            }
            EffectId::DisplayLatchRenderState => host.display_latch_render_state(at),
            EffectId::ArmadilloResetStateTicks => host.armadillo_reset_state_ticks(at),
            EffectId::CamelSyncDashCooldown => host.camel_sync_dash_cooldown(at),
            EffectId::NautilusSyncDashCooldown => host.nautilus_sync_dash_cooldown(at),
            EffectId::FrogPoseAnimations => host.frog_pose_animations(at),
            EffectId::SteeringOnSynced => host.steering_on_synced(at),
            EffectId::SnifferSyncStateAndDimensions => host.sniffer_sync_state_and_dimensions(at),
            EffectId::EnderDragonSyncPhase => host.ender_dragon_sync_phase(at),
            EffectId::ArmorStandSyncClientFlags => host.armor_stand_sync_client_flags(at),
            EffectId::HangingSetDirection => host.hanging_set_direction(at),
            EffectId::ItemFrameOnItemChanged => host.item_frame_on_item_changed(at),
            EffectId::HangingRecalculateBoundingBox => host.hanging_recalculate_bounding_box(at),
            EffectId::EndermanPlayStareSound => host.enderman_play_stare_sound(at),
            EffectId::GuardianResetAttackTarget => host.guardian_reset_attack_target(at),
            EffectId::PhantomUpdateSizeInfo => host.phantom_update_size_info(at),
            EffectId::ShulkerRebuildBoundingBox => host.shulker_rebuild_bounding_box(at),
            EffectId::BreezePoseAnimations => host.breeze_pose_animations(at),
            EffectId::CubeMobSyncSize => host.cube_mob_sync_size(at),
            EffectId::SulfurCubeSyncFuse => host.sulfur_cube_sync_fuse(at),
            EffectId::WardenPoseAnimations => host.warden_pose_animations(at),
            EffectId::FishingHookSyncHookedEntity => host.fishing_hook_sync_hooked_entity(at),
            EffectId::FishingHookSyncBiting => host.fishing_hook_sync_biting(at),
            EffectId::ArrowSyncInGroundShake => host.arrow_sync_in_ground_shake(at),
            EffectId::CommandCartSyncLastOutput => host.command_cart_sync_last_output(at),
            EffectId::CommandCartSyncCommand => host.command_cart_sync_command(at),
        }
    }
}

/// Vanilla `SynchedEntityData.assignValues` step: runs the slot's `on_assign` effects in generated order.
pub fn run_on_assign<O: Occupant, H: SyncedEffects<Client, O> + ?Sized>(
    host: &mut H,
    at: O,
    slot: &SlotSpec,
) {
    for &effect in slot.on_assign {
        host.run_effect(at, effect);
    }
}

/// The replica a client packet writes into, through the store's synced slots and the kind's layout.
pub struct ReplicaReceiveTarget<'a> {
    store: &'a mut EntityStore<ClientOccupant>,
    key: EntityKey,
    kind: EntityTypeKey,
}

impl<'a> ReplicaReceiveTarget<'a> {
    pub fn new(
        store: &'a mut EntityStore<ClientOccupant>,
        key: EntityKey,
        kind: EntityTypeKey,
    ) -> Self {
        Self { store, key, kind }
    }

    /// The generated spec of slot `index` in this kind's layout.
    pub fn slot(&self, index: u8) -> Option<&'static SlotSpec> {
        let slots = kind_spec(self.kind)
            .map_or(class_spec(ClassId::Entity).slots, |spec| spec.layout.slots);
        slots.iter().find(|slot| slot.index == index)
    }
}

impl SyncedReceiveTarget for ReplicaReceiveTarget<'_> {
    fn serializer_of(&self, index: u8) -> Option<i32> {
        self.slot(index).map(|slot| slot.serializer)
    }

    fn assign_wire(&mut self, index: u8, value: SyncedWireValue) -> bool {
        let Some(spec) = self.slot(index) else {
            return false;
        };
        let at = ClientOccupant(self.key);
        match spec.eq {
            EqRule::Equals => SyncedHost::write_plain(&mut *self.store, at, index, value).is_some(),
            EqRule::Identity => {
                match SyncedHost::identified_slot_mut(&mut *self.store, at, index) {
                    Some(IdentifiedSlotMut::ItemStack(slot)) => assign_wire_identified(slot, value),
                    Some(IdentifiedSlotMut::Particle(slot)) => assign_wire_identified(slot, value),
                    Some(IdentifiedSlotMut::Particles(slot)) => assign_wire_identified(slot, value),
                    None => false,
                }
            }
        }
    }
}

/// The retirement a shared-sim turn asks of a client replica, read back by the caller afterwards.
#[derive(Debug, Default)]
pub struct ClientRetire {
    retired: Option<RetireReason>,
}

impl ClientRetire {
    pub fn reason(&self) -> Option<RetireReason> {
        self.retired
    }
}

impl Retire for ClientRetire {
    fn retire(&mut self, reason: RetireReason) {
        self.retired = Some(reason);
    }

    fn is_retired(&self) -> bool {
        self.retired.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{ReplicaRegistry, ReplicaSerials};
    use sunrise_core::LevelKey;
    use sunrise_sim::lan::view_transition::{RoleBinding, ViewEpoch, ViewRole};

    const UUID: u128 = 0x1234;

    fn registry() -> ReplicaRegistry {
        ReplicaRegistry::new(RoleBinding {
            role: ViewRole::Active,
            epoch: ViewEpoch::new(1),
            level: LevelKey::OVERWORLD,
        })
    }

    #[test]
    fn retired_player_record_is_replaced_by_a_greater_one() {
        let mut serials = ReplicaSerials::default();
        let mut registry = registry();
        let first = registry.ensure_player_record(&mut serials, UUID);
        assert_eq!(registry.retire_player_record(UUID), Some(first));
        assert_eq!(registry.uuid_of_player_record(first), None);
        assert_eq!(registry.player_record_of(UUID), None);
        let second = registry.ensure_player_record(&mut serials, UUID);
        assert!(second.get() > first.get());
        assert_eq!(registry.uuid_of_player_record(second), Some(UUID));
        assert_eq!(registry.retire_player_record(0xdead), None);
    }

    #[test]
    fn player_records_never_repeat_across_clears_and_registries() {
        let mut serials = ReplicaSerials::default();
        let mut registry = registry();
        let first = registry.ensure_player_record(&mut serials, UUID);
        registry.clear_player_records();
        let second = registry.ensure_player_record(&mut serials, UUID);
        let mut fresh = self::registry();
        let third = fresh.ensure_player_record(&mut serials, UUID);
        assert!(first.get() < second.get());
        assert!(second.get() < third.get());
    }
}
