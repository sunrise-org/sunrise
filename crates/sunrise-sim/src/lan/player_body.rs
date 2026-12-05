//! A guest's body state beside its record: the body cell, what a body-less record holds, and the groups the rows no longer carry.
use super::{
    GuestView, ModePartsRef, PlayerKey, PlayerParts, PlayerPartsRef, PlayerProgress, PlayerRecords,
    ProgressPartsRef, guest::Guest,
};
use crate::{
    motion::PlayerMotion,
    pose::{Dimensions, Pose},
    store::{base::EntityBase, classes_generated::PlayerSyncedSlots, cold::ColdBase},
};
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_world::{collision_exclusions::CollisionExclusions, native_load_context::LoopContext};

const NO_BODY: &str = "a guest record has a body or a Bodyless";

/// What a record keeps of its body's values while it has no body, or while a new body waits for them.
#[derive(Clone, Debug, PartialEq)]
pub struct Bodyless {
    pub position: [f64; 3],
    pub on_ground: bool,
    pub sprinting: bool,
    pub fall_flying: bool,
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
    /// `Level.player_impulse_grace`: the body's `impulse.reset_grace_time` as of its last settle.
    pub impulse_grace: Option<i32>,
    /// `Level.player_fall_particles`: the body's `spawn_extra_particles_on_fall` as of its last settle.
    pub fall_particles: Option<bool>,
    /// A mod's boxes in which the level's blocks don't stop it (#3717); a removed body leaves none. Not saved.
    pub collision_exclusions: CollisionExclusions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthApply {
    /// `apply_loaded_motion`: `set_loaded_health` always.
    Always,
    /// Turn entry: `set_loaded_health` only when the bits differ.
    IfChanged,
}

impl Bodyless {
    /// Health 20, food 20, saturation 5, flags false.
    pub fn at(position: [f64; 3]) -> Self {
        Self {
            position,
            on_ground: false,
            sprinting: false,
            fall_flying: false,
            health: 20.0,
            food: 20,
            saturation: 5.0,
            impulse_grace: None,
            fall_particles: None,
            collision_exclusions: CollisionExclusions::default(),
        }
    }

    /// The values a body holds now.
    pub fn of(body: &PlayerMotion) -> Self {
        let p = body.position;
        Self {
            position: [p.x, p.y, p.z],
            on_ground: body.ground.on_ground,
            sprinting: body.sprinting,
            fall_flying: body.fall_flying,
            health: body.health.health(),
            food: body.health.food.food,
            saturation: body.health.food.saturation,
            impulse_grace: Some(body.impulse.reset_grace_time),
            fall_particles: Some(body.spawn_extra_particles_on_fall),
            collision_exclusions: body.collision_exclusions.clone(),
        }
    }

    /// What a removed body leaves on its record: its values, without the collision exclusions a new body starts without.
    fn left_by(body: &PlayerMotion) -> Self {
        let mut left = Self::of(body);
        left.collision_exclusions.clear();
        left
    }

    /// In this order: health (per `HealthApply`), then food, saturation, position, `ground.on_ground`, `fall_flying`, `sprinting`, then the collision exclusions.
    pub fn apply_to(&self, body: &mut PlayerMotion, health: HealthApply) {
        if health == HealthApply::Always || body.health.health().to_bits() != self.health.to_bits()
        {
            body.set_loaded_health(self.health);
        }
        body.health.food.food = self.food;
        body.health.food.saturation = self.saturation;
        let [x, y, z] = self.position;
        body.position = Vec3::new(x, y, z);
        body.ground.on_ground = self.on_ground;
        body.fall_flying = self.fall_flying;
        body.sprinting = self.sprinting;
        if let Some(grace) = self.impulse_grace {
            body.impulse.reset_grace_time = grace;
        }
        if let Some(fall_particles) = self.fall_particles {
            body.spawn_extra_particles_on_fall = fall_particles;
        }
        body.collision_exclusions
            .clone_from(&self.collision_exclusions);
    }
}

/// What the entity data and the tickets read of a guest, apart from its body.
#[derive(Clone, Debug, Default)]
pub struct PlayerPresence {
    pub previous_position: [f64; 3],
    pub head_yaw: f32,
    pub sneaking: bool,
    /// `LivingEntity.DATA_LIVING_ENTITY_FLAGS`: 1 while using an item, 2 if it is in the off hand.
    pub living_flags: i8,
    /// `LivingEntity.DATA_ARROW_COUNT_ID` and `DATA_STINGER_COUNT_ID`.
    pub stuck: (i32, i32),
    /// `Player.DATA_SHOULDER_PARROT_LEFT` and `_RIGHT`: the parrots' variants.
    pub shoulders: [Option<i32>; 2],
    /// `ServerPlayer.getCamera() != this`.
    pub watching: bool,
    /// The player's place in its vehicle's `getPassengers`: the lowest goes first.
    pub vehicle_order: i64,
}

/// What a body hands to the next one, and what its file says of the first.
#[derive(Clone, Default)]
pub struct BodyCarry {
    /// What the player's file says of the body, for the first body it gets.
    pub loaded_body: Option<super::guest::SavedBody>,
    /// The player's own random as loading its saved data left it, for its first body.
    pub loaded_random: Option<sunrise_core::random::EntityRandom>,
    /// The attribute list the last body hands to its next one (`ServerPlayer.restoreFrom`).
    pub carried_attributes: Option<sunrise_core::nbt::Tag>,
    /// `Entity.tickCount` carried while the same player is between bodies.
    pub carried_tick_count: Option<i32>,
    /// The same player keeps its body yaw across level travel.
    pub carried_body_yaw: Option<f32>,
    /// The accepted hit follows the same living body through a full teleport restore.
    pub carried_hit: Option<std::sync::Arc<crate::health::AcceptedHit>>,
    pub carried_last_hurt_mob: Option<(u32, i32)>,
    /// The vehicle the player's file names (`ServerPlayer.saveParentVehicle`'s "RootVehicle").
    pub saved_vehicle: Option<[i32; 4]>,
    /// The hurt and attack logs of the body it had before it respawned.
    pub logs_kept: Option<(
        Vec<crate::health::HurtRecord>,
        Vec<crate::health::AttackRecord>,
    )>,
    /// The saved `AbsorptionAmount`, until the player's first body takes it.
    pub saved_absorption: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeathState {
    pub dead: bool,
    /// A cancelled die at non-positive health belongs to this body, across full restores.
    pub death_canceled: bool,
    /// `LivingEntity.deathTime`: ticks since the guest died.
    pub death_time: u32,
}

/// One player body: its motion and the K4 entity state it carries inline (base, synced slots, cold state).
pub struct PlayerEntity {
    pub motion: PlayerMotion,
    pub base: EntityBase,
    pub synced: PlayerSyncedSlots,
    pub cold: ColdBase,
}

/// A record's one body state; in `Staging` every read and write goes to `pending` until `settle` publishes it.
pub enum BodyState {
    Bodyless(Bodyless),
    Staging {
        body: Box<PlayerEntity>,
        pending: Bodyless,
    },
    Live(Box<PlayerEntity>),
}

/// The body of one record and the values it holds while it has none or a new one is not settled.
pub struct BodyCell<'a> {
    body: &'a mut Option<Box<PlayerMotion>>,
    bodyless: &'a mut Option<Bodyless>,
    food_heard: &'a mut (i32, f32),
}

#[derive(Clone, Copy)]
pub struct BodyRef<'a> {
    body: Option<&'a PlayerMotion>,
    bodyless: Option<&'a Bodyless>,
}

impl<'a> BodyCell<'a> {
    pub fn new(
        body: &'a mut Option<Box<PlayerMotion>>,
        bodyless: &'a mut Option<Bodyless>,
        food_heard: &'a mut (i32, f32),
    ) -> Self {
        Self {
            body,
            bodyless,
            food_heard,
        }
    }

    pub fn reborrow(&mut self) -> BodyCell<'_> {
        BodyCell {
            body: &mut *self.body,
            bodyless: &mut *self.bodyless,
            food_heard: &mut *self.food_heard,
        }
    }

    pub fn view(&self) -> BodyRef<'_> {
        BodyRef {
            body: self.body.as_deref(),
            bodyless: self.bodyless.as_ref(),
        }
    }

    pub fn motion(&self) -> Option<&PlayerMotion> {
        self.body.as_deref()
    }

    pub fn motion_mut(&mut self) -> Option<&mut PlayerMotion> {
        self.body.as_deref_mut()
    }

    /// The body for as long as the borrow of the record lasts.
    pub fn into_motion_mut(self) -> Option<&'a mut PlayerMotion> {
        self.body.as_deref_mut()
    }

    /// A body is installed and its Bodyless values are not applied yet.
    pub fn pending(&self) -> bool {
        self.view().pending()
    }

    pub fn set_position(&mut self, at: [f64; 3]) {
        if let Some(held) = self.bodyless.as_mut() {
            held.position = at;
        } else {
            let [x, y, z] = at;
            self.body.as_mut().expect(NO_BODY).position = Vec3::new(x, y, z);
        }
    }

    pub fn set_on_ground(&mut self, on_ground: bool) {
        if let Some(held) = self.bodyless.as_mut() {
            held.on_ground = on_ground;
        } else {
            self.body.as_mut().expect(NO_BODY).ground.on_ground = on_ground;
        }
    }

    pub fn set_sprinting(&mut self, sprinting: bool) {
        if let Some(held) = self.bodyless.as_mut() {
            held.sprinting = sprinting;
        } else {
            self.body.as_mut().expect(NO_BODY).sprinting = sprinting;
        }
    }

    pub fn set_fall_flying(&mut self, fall_flying: bool) {
        if let Some(held) = self.bodyless.as_mut() {
            held.fall_flying = fall_flying;
        } else {
            self.body.as_mut().expect(NO_BODY).fall_flying = fall_flying;
        }
    }

    /// Writes `bodyless` if Some; on a settled body, `set_loaded_health` only when the bits differ.
    pub fn set_health(&mut self, health: f32) {
        if let Some(held) = self.bodyless.as_mut() {
            held.health = health;
        } else {
            let body = self.body.as_mut().expect(NO_BODY);
            if body.health.health().to_bits() != health.to_bits() {
                body.set_loaded_health(health);
            }
        }
    }

    /// Also sets `food_heard = (food, saturation)`: a setter's change is not heard by the mods.
    pub fn set_food(&mut self, food: i32, saturation: f32) {
        *self.food_heard = (food, saturation);
        if let Some(held) = self.bodyless.as_mut() {
            (held.food, held.saturation) = (food, saturation);
        } else {
            let eaten = &mut self.body.as_mut().expect(NO_BODY).health.food;
            (eaten.food, eaten.saturation) = (food, saturation);
        }
    }

    pub fn set_impulse_grace(&mut self, grace: Option<i32>) {
        if let Some(held) = self.bodyless.as_mut() {
            held.impulse_grace = grace;
        } else if let Some(grace) = grace {
            self.body.as_mut().expect(NO_BODY).impulse.reset_grace_time = grace;
        }
    }

    pub fn set_fall_particles(&mut self, fall_particles: Option<bool>) {
        if let Some(held) = self.bodyless.as_mut() {
            held.fall_particles = fall_particles;
        } else if let Some(fall_particles) = fall_particles {
            self.body
                .as_mut()
                .expect(NO_BODY)
                .spawn_extra_particles_on_fall = fall_particles;
        }
    }

    pub fn collision_exclusions(&self) -> &CollisionExclusions {
        self.view().collision_exclusions()
    }

    /// The set a pending or body-less record holds, else the body's: the one value movement and the mods read.
    pub fn collision_exclusions_mut(&mut self) -> &mut CollisionExclusions {
        match self.bodyless.as_mut() {
            Some(held) => &mut held.collision_exclusions,
            None => &mut self.body.as_mut().expect(NO_BODY).collision_exclusions,
        }
    }

    /// The loader and import: values written next stay pending until `settle` (keeps attributes-before-health).
    pub fn stage(&mut self) {
        if self.bodyless.is_none()
            && let Some(body) = self.body.as_deref()
        {
            *self.bodyless = Some(Bodyless::of(body));
        }
    }

    /// Panics if a body exists. Keeps the Bodyless as pending; the caller settles.
    pub fn install(
        &mut self,
        make: impl FnOnce(&Bodyless) -> Box<PlayerMotion>,
    ) -> &mut PlayerMotion {
        assert!(
            self.body.is_none(),
            "a guest record gets one body at a time"
        );
        let held = self.bodyless.as_ref().expect(NO_BODY);
        let made = make(held);
        self.body.insert(made)
    }

    /// Applies a pending Bodyless with `apply_to`, drops it, sets `food_heard`. A no-op if nothing is pending.
    pub fn settle(&mut self, health: HealthApply) {
        if !self.pending() {
            return;
        }
        let held = self.bodyless.take().expect("pending has a Bodyless");
        let body = self.body.as_mut().expect("pending has a body");
        held.apply_to(body, health);
        *self.food_heard = (body.health.food.food, body.health.food.saturation);
    }

    /// Removes the body and leaves `Bodyless::left_by(&old)` unless one is pending.
    pub fn take(&mut self) -> Option<Box<PlayerMotion>> {
        let old = self.body.take()?;
        if self.bodyless.is_none() {
            *self.bodyless = Some(Bodyless::left_by(&old));
        }
        Some(old)
    }

    /// Raw exchange of both cells (fakes' `ScopedPlayerState`, tests). No values are copied.
    pub fn swap_raw(
        &mut self,
        body: &mut Option<Box<PlayerMotion>>,
        bodyless: &mut Option<Bodyless>,
    ) {
        std::mem::swap(self.body, body);
        std::mem::swap(self.bodyless, bodyless);
    }
}

impl<'a> BodyRef<'a> {
    pub fn new(body: Option<&'a PlayerMotion>, bodyless: Option<&'a Bodyless>) -> Self {
        Self { body, bodyless }
    }

    pub fn motion(&self) -> Option<&'a PlayerMotion> {
        self.body
    }

    pub fn pending(&self) -> bool {
        self.body.is_some() && self.bodyless.is_some()
    }

    pub fn position(&self) -> [f64; 3] {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.position,
            (None, Some(body)) => [body.position.x, body.position.y, body.position.z],
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn on_ground(&self) -> bool {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.on_ground,
            (None, Some(body)) => body.ground.on_ground,
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn sprinting(&self) -> bool {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.sprinting,
            (None, Some(body)) => body.sprinting,
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn fall_flying(&self) -> bool {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.fall_flying,
            (None, Some(body)) => body.fall_flying,
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn health(&self) -> f32 {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.health,
            (None, Some(body)) => body.health.health(),
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn food(&self) -> i32 {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.food,
            (None, Some(body)) => body.health.food.food,
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    pub fn saturation(&self) -> f32 {
        match (self.bodyless, self.body) {
            (Some(held), _) => held.saturation,
            (None, Some(body)) => body.health.food.saturation,
            (None, None) => panic!("{NO_BODY}"),
        }
    }

    /// What the record holds for `impulse.reset_grace_time` (a pending value wins at settle), else the body's.
    pub fn impulse_grace(&self) -> Option<i32> {
        let body = self.body.map(|body| body.impulse.reset_grace_time);
        match self.bodyless {
            Some(held) => held.impulse_grace.or(body),
            None => body,
        }
    }

    /// What the record holds for `spawn_extra_particles_on_fall` (a pending value wins at settle), else the body's.
    pub fn fall_particles(&self) -> Option<bool> {
        let body = self.body.map(|body| body.spawn_extra_particles_on_fall);
        match self.bodyless {
            Some(held) => held.fall_particles.or(body),
            None => body,
        }
    }

    pub fn collision_exclusions(&self) -> &'a CollisionExclusions {
        match (self.bodyless, self.body) {
            (Some(held), _) => &held.collision_exclusions,
            (None, Some(body)) => &body.collision_exclusions,
            (None, None) => panic!("{NO_BODY}"),
        }
    }
}

/// One guest's body state, wherever its record lives (slot or turn boxes).
pub struct BodyParts<'a> {
    pub body: BodyCell<'a>,
    pub yaw: &'a mut f32,
    pub pitch: &'a mut f32,
    pub vehicle: &'a mut Option<u32>,
    pub known_movement: &'a mut Vec3,
    pub presence: &'a mut PlayerPresence,
    pub carry: &'a mut BodyCarry,
    pub death: &'a mut DeathState,
}

#[derive(Clone, Copy)]
pub struct BodyPartsRef<'a> {
    pub body: BodyRef<'a>,
    pub yaw: f32,
    pub pitch: f32,
    pub vehicle: Option<u32>,
    pub known_movement: Vec3,
    pub presence: &'a PlayerPresence,
    pub carry: &'a BodyCarry,
    pub death: DeathState,
}

impl<'a> BodyParts<'a> {
    pub fn reborrow(&mut self) -> BodyParts<'_> {
        BodyParts {
            body: self.body.reborrow(),
            yaw: &mut *self.yaw,
            pitch: &mut *self.pitch,
            vehicle: &mut *self.vehicle,
            known_movement: &mut *self.known_movement,
            presence: &mut *self.presence,
            carry: &mut *self.carry,
            death: &mut *self.death,
        }
    }

    pub fn view(&self) -> BodyPartsRef<'_> {
        BodyPartsRef {
            body: self.body.view(),
            yaw: *self.yaw,
            pitch: *self.pitch,
            vehicle: *self.vehicle,
            known_movement: *self.known_movement,
            presence: &*self.presence,
            carry: &*self.carry,
            death: *self.death,
        }
    }

    /// `ServerPlayer.restoreFrom`: the next body starts from the old one's attributes (all with `restore_all`, else base values).
    pub fn take_body(&mut self, restore_all: bool) -> Option<Box<PlayerMotion>> {
        if !restore_all {
            self.carry.carried_tick_count = None;
            self.carry.carried_body_yaw = Some(0.0);
            self.carry.carried_hit = None;
            self.carry.carried_last_hurt_mob = None;
            self.death.death_canceled = false;
            self.death.death_time = 0;
        }
        let mut m = self.body.take()?;
        self.carry.carried_attributes = Some(m.carried_attributes(restore_all));
        if restore_all {
            self.carry.carried_tick_count = Some(m.health.tick_count);
            self.carry.carried_body_yaw = Some(m.body_yaw);
            self.carry.carried_hit = m.health.accepted_hit.take();
            self.carry.carried_last_hurt_mob = m.health.last_hurt_mob.take();
        } else {
            self.carry.carried_tick_count = None;
        }
        Some(m)
    }

    /// A fresh record's place: `set_position(at)`, `presence.previous_position = at`.
    pub fn seed(&mut self, at: [f64; 3]) {
        self.body.set_position(at);
        self.presence.previous_position = at;
    }
}

/// Lends player bodies by key; `None` = stale key, or a record this store cannot reach (as `PlayerRecords`).
pub trait PlayerBodies: PlayerRecords {
    fn body_parts(&mut self, key: PlayerKey) -> Option<BodyParts<'_>>;
    fn body_view(&self, key: PlayerKey) -> Option<BodyPartsRef<'_>>;
    /// Items and body of one record at once (disjoint borrows).
    fn both(&mut self, key: PlayerKey) -> Option<(PlayerParts<'_>, BodyParts<'_>)>;
}

/// A guest row, its record's items, body, progression and mode: the read shape for reach, projection, hits and mod reads.
#[derive(Clone, Copy)]
pub struct GuestRead<'a> {
    pub row: &'a Guest,
    pub player: PlayerPartsRef<'a>,
    pub body: BodyPartsRef<'a>,
    pub progress: ProgressPartsRef<'a>,
    pub mode: ModePartsRef<'a>,
}

impl std::ops::Deref for GuestRead<'_> {
    type Target = Guest;

    fn deref(&self) -> &Guest {
        self.row
    }
}

impl<'a> GuestRead<'a> {
    pub fn of(row: &'a Guest, players: &'a impl PlayerProgress) -> Option<Self> {
        let (player, body, progress, mode) = players.all_view(row.player)?;
        Some(Self {
            row,
            player,
            body,
            progress,
            mode,
        })
    }

    pub fn spectator(&self) -> bool {
        self.mode.spectator()
    }

    pub fn creative(&self) -> bool {
        self.mode.creative()
    }

    pub fn game_mode(&self) -> i32 {
        self.mode.game_mode()
    }

    pub fn view(&self) -> GuestView<'a> {
        GuestView {
            row: self.row,
            player: self.player,
        }
    }

    pub fn position(&self) -> [f64; 3] {
        self.body.body.position()
    }

    pub fn eye(&self) -> [f64; 3] {
        self.row.eye(self.body, self.mode)
    }

    pub fn eye_height(&self) -> f64 {
        self.row.eye_height(self.body, self.mode)
    }

    pub fn bounds(&self) -> Aabb {
        self.row.bounds(self.body, self.mode)
    }

    pub fn pose(&self) -> Pose {
        self.row.pose(self.body, self.mode)
    }

    pub fn dimensions(&self) -> Dimensions {
        self.row.dimensions(self.body, self.mode)
    }

    pub fn chunk(&self) -> (i32, i32) {
        self.row.chunk(self.body)
    }

    pub fn ticket_chunk(&self) -> (i32, i32) {
        self.row.ticket_chunk(self.body)
    }

    pub fn client_loaded(&self) -> bool {
        self.row.client_loaded(self.body)
    }

    pub fn body_present(&self) -> bool {
        self.row.body_present(self.body)
    }

    pub fn blocks_building(&self) -> bool {
        self.row.blocks_building(self.body, self.mode)
    }

    pub fn within_block_range(&self, pos: [i32; 3], buffer: f64) -> bool {
        self.row
            .within_block_range(self.body, self.mode, pos, buffer)
    }

    pub fn within_interaction_range(
        &self,
        context: &LoopContext,
        pos: [i32; 3],
        buffer: f64,
    ) -> bool {
        self.row
            .within_interaction_range(context, self.body, self.mode, pos, buffer)
    }
}
