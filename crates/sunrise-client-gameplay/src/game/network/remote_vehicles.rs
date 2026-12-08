//! Riding on a server's client: the passenger graph, vehicle ingress and the authority over vehicles this client moves.
#[cfg(feature = "client")]
use super::replicas::ReplicaRegistry;
#[cfg(feature = "client")]
use super::{Keys, lan_vehicles_client::is_mob_or_projectile, replica_facts::ReplicaFacts};
#[cfg(feature = "client")]
use mod_api::{__private::entity_types as vt, EntityId};
#[cfg(feature = "client")]
use sunrise_client::keybinds;
use sunrise_core::geometry::Vec3;
#[cfg(feature = "client")]
use sunrise_game_data::text::Text;
#[cfg(feature = "client")]
use sunrise_gameplay_common::game::{
    boats_common::{BoatStatusGameExt as _, BoatsCommonGameExt1 as _},
    minecarts::MinecartRailGameExt as _,
    mounts_common::charge_mount_jump_state,
    native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _,
    native_hooks::can_start_swimming::SprintGameExt as _,
    passengers_common::is_minecart_kind,
};
use sunrise_protocol::packets::play::{self, Serverbound as S};
use sunrise_sim::store::base::{BaseFlags, EntityBase};
#[cfg(feature = "client")]
use sunrise_sim::store::{
    key::EntityKey,
    occupant::ClientOccupant,
    riding::{RideRules, RidingGraph},
    riding_authority::{
        ControlFacts, Side, accepts_passenger_kind, client_jump_vehicle, client_move_vehicle_root,
        is_boat_kind, is_local_instance_authoritative,
    },
};

/// An object under the crosshair: its entity id, how far along the view it was hit, and where (the interact packet's location).
pub(in crate::game) struct ObjectHit {
    pub id: i32,
    pub distance: f64,
    pub location: [f64; 3],
}

/// `startRiding(vehicle, true)` of `handleSetEntityPassengersPacket`: always forced, still asking `couldAcceptPassenger`.
#[cfg(feature = "client")]
struct ClientRideRules<'f, 'r> {
    facts: &'f ReplicaFacts<'r>,
}

#[cfg(feature = "client")]
impl RideRules<EntityKey> for ClientRideRules<'_, '_> {
    fn side(&self) -> Side {
        Side::Client
    }

    fn is_player(&self, o: EntityKey) -> bool {
        self.facts.is_player(o)
    }

    fn same_level(&self, rider: EntityKey, vehicle: EntityKey) -> bool {
        self.facts.is_admitted(rider) && self.facts.is_admitted(vehicle)
    }

    fn accepts_passengers(&self, vehicle: EntityKey) -> bool {
        self.facts.is_admitted(vehicle) && accepts_passenger_kind(self.facts.kind(vehicle))
    }

    fn can_ride(&self, _rider: EntityKey, _vehicle: EntityKey) -> bool {
        true
    }

    fn can_add_passenger(
        &self,
        _graph: &RidingGraph<EntityKey>,
        _vehicle: EntityKey,
        _rider: EntityKey,
    ) -> bool {
        true
    }
}

#[cfg(feature = "client")]
fn resolve_wire(replicas: &ReplicaRegistry, wire: i32) -> Option<EntityKey> {
    let replica = replicas.mint_by_wire(EntityId::from_wire(wire)?)?;
    replicas.resolve_exact(replica)
}

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    fn local_key(&self) -> Option<EntityKey> {
        self.client.replicas.local().map(|(key, _)| key)
    }

    fn replica_key(&self, wire: i32) -> Option<EntityKey> {
        resolve_wire(&self.client.replicas, wire)
    }

    /// Whether the client's own player rides `vehicle` directly or through any number of vehicles.
    pub fn has_indirect_passenger(&self, vehicle: EntityKey, candidate: EntityKey) -> bool {
        self.client
            .riding
            .has_indirect_passenger(vehicle, candidate)
    }

    /// Whether the local player rides anything.
    pub fn remote_riding(&self) -> bool {
        self.local_key()
            .is_some_and(|local| self.client.riding.vehicle_of(local).is_some())
    }

    /// Whether a use starts on an entity (`Minecraft.hitResult` is an `EntityHitResult`).
    pub fn remote_use_targets_entity(&self, lp: &mut crate::game::ClientTurn) -> bool {
        self.entity_targeted(lp)
    }

    fn pick_object_origin(&self, lp: &crate::game::ClientTurn, id: u32) -> Option<[f64; 3]> {
        if let Some((_, _, origin)) = self.client_object_target(id as i32) {
            return Some(origin);
        }
        if let Some(row) = self
            .client
            .remote
            .as_ref()
            .and_then(|r| r.general.rows.get(&(id as i32)))
        {
            return Some(row.position);
        }
        if let Some(&block) = self.client.remote_knots.get(&id) {
            let p = sunrise_sim::mobs::leash::knot_state(block).position;
            return Some([p.x, p.y, p.z]);
        }
        let replica = self.replica_key(id as i32);
        if let Some(k) = replica.and_then(|key| lp.common.lv.bodies.knots.get(key)) {
            let p = sunrise_sim::mobs::leash::knot_state(k.fence).position;
            return Some([p.x, p.y, p.z]);
        }
        if let Some(crystal) = replica.and_then(|key| lp.common.lv.bodies.crystals.get(key)) {
            let p = crystal.position;
            return Some([p.x, p.y, p.z]);
        }
        for (_, d) in lp.common.lv.bodies.dragons.iter() {
            if d.id == 0 && self.client.remote.is_none() {
                continue;
            }
            if let Some(part) =
                sunrise_gameplay_common::game::dragon_common::dragon_part_index(d.id, id)
            {
                let p = d.parts[part].0;
                return Some([p.x, p.y, p.z]);
            }
        }
        None
    }

    fn is_mob_or_projectile_replica(&self, id: u32) -> bool {
        self.replica_key(id as i32)
            .and_then(|key| self.client.replica_store.view().base(key))
            .is_some_and(|base| is_mob_or_projectile(base.kind))
    }

    /// The nearest pickable non-mob object the view hits within reach.
    pub(in crate::game::client_side) fn remote_object_hit(
        &self,
        lp: &mut crate::game::ClientTurn,
    ) -> Option<ObjectHit> {
        if let Some(hit) = self.cached_entity_pick(lp) {
            let (entity, distance, point) = hit?;
            let id = entity.id().get();
            if self.is_mob_or_projectile_replica(id) {
                return None;
            }
            let origin = self
                .pick_object_origin(lp, id)
                .or_else(|| self.entity_position(lp, entity))?;
            return Some(ObjectHit {
                id: id as i32,
                distance,
                location: std::array::from_fn(|i| point[i] - origin[i]),
            });
        }
        let hit = self.pick_entity_hit_unified(lp)?;
        if self.is_mob_or_projectile_replica(hit.id) {
            return None;
        }
        let origin = self.pick_object_origin(lp, hit.id)?;
        Some(ObjectHit {
            id: hit.id as i32,
            distance: hit.distance_sq.sqrt(),
            location: std::array::from_fn(|i| hit.point[i] - origin[i]),
        })
    }

    /// `ClientPacketListener.handleSetEntityPassengersPacket`: who rides `vehicle` now, in packet order.
    pub fn remote_set_passengers(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: i32,
        passengers: Vec<i32>,
    ) {
        let Some(vehicle_key) = self.replica_key(vehicle) else {
            log::warn!("Sunrise: ignoring passenger list for unknown vehicle {vehicle}");
            return;
        };
        let local = self.local_key();
        let kind = {
            let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
            if !facts.is_admitted(vehicle_key) {
                log::warn!("Sunrise: ignoring passenger list for unadmitted vehicle {vehicle}");
                return;
            }
            let kind = facts.kind(vehicle_key);
            if !accepts_passenger_kind(kind) {
                return;
            }
            kind
        };
        let was_aboard = local.is_some_and(|me| self.has_indirect_passenger(vehicle_key, me));
        self.client.riding.eject_passengers(vehicle_key);
        let mut seated = Vec::with_capacity(passengers.len());
        {
            let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
            let rules = ClientRideRules { facts: &facts };
            for passenger in passengers {
                let Some(rider) = resolve_wire(&self.client.replicas, passenger) else {
                    continue;
                };
                self.client.riding.stop_riding(rider);
                if self
                    .client
                    .riding
                    .start_riding(rider, vehicle_key, true, &rules)
                    .is_ok()
                {
                    seated.push(passenger);
                }
            }
        }
        self.sync_passenger_caches(vehicle as u32, &seated);
        if !was_aboard && local.is_some_and(|me| self.has_indirect_passenger(vehicle_key, me)) {
            self.board_local_player(lp, kind);
        }
    }

    /// Boarding says how to get off, on the overlay and to the narrator, and the player stops where it sat.
    fn board_local_player(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle_kind: mod_api::EntityTypeKey,
    ) {
        let key = if vehicle_kind == vt::CUSHION {
            "mount.sit"
        } else {
            "mount.onboard"
        };
        let message = Text::translate(
            key,
            &[keybinds::display_name(
                self.client.settings.keys.get("key.sneak"),
            )],
        );
        self.say_system_now(&message);
        self.client.titles.set_overlay(message, false);
        if let Some(p) = lp.common.pl.player.as_mut() {
            p.velocity = Vec3::ZERO;
            p.fall_distance = 0.0;
        }
    }

    fn sync_passenger_caches(&mut self, vehicle: u32, passengers: &[i32]) {
        for (id, display) in &mut self.client.text_displays.0 {
            if passengers.contains(id) {
                display.vehicle = Some(vehicle);
            } else if display.vehicle == Some(vehicle) {
                display.vehicle = None;
            }
        }
        for (&id, i) in &mut self.client.interactions {
            if passengers.contains(&id) {
                i.vehicle = Some(vehicle);
            } else if i.vehicle == Some(vehicle) {
                i.vehicle = None;
            }
        }
    }

    /// Removing a vehicle ejects its passengers even without a final packet.
    pub(in crate::game::client_side) fn remote_clear_passengers(&mut self, vehicle: i32) {
        if let Some(vehicle_key) = self.replica_key(vehicle) {
            self.client.riding.eject_passengers(vehicle_key);
        }
        self.sync_passenger_caches(vehicle as u32, &[]);
    }

    /// A death respawn replaces the local entity even if its level and wire id stay; the old body is gone, not dismounting.
    pub(in crate::game::client_side) fn reset_remote_player_riding(&mut self) {
        if let Some(old) = self.local_key() {
            self.client.riding.detach_all(old);
        }
        if let Some(player) = self.client.remote.as_ref().map(|r| r.entity_id) {
            self.sync_passenger_caches(player as u32, &[]);
        }
    }

    /// `Camera.alignWithEntity`'s `NewMinecartBehavior` branch: the vehicle's curved path at `partial` plus the seat offset.
    pub(in crate::game::client_side) fn remote_minecart_camera_position(
        &self,
        subject: &super::remote_camera::ResolvedCameraEntity,
        partial: f32,
    ) -> Option<[f64; 3]> {
        if !self.minecart_improvements() {
            return None;
        }
        let rider = if subject.is_local_player {
            self.local_key()?
        } else if self
            .client
            .remote
            .as_ref()
            .is_some_and(|r| r.detached_camera.is_none())
        {
            self.replica_key(subject.entity_id as i32)?
        } else {
            return None;
        };
        let cart = self.client.riding.vehicle_of(rider)?;
        let view = self.client.replica_store.view();
        let base = view.base(cart)?;
        if !is_minecart_kind(base.kind) {
            return None;
        }
        let (mut position, _, _) = self.remote_minecart_lerp(base.id.get(), partial)?;
        let seat_offset = if subject.is_local_player {
            let scale = f64::from(subject.camera.living.map_or(1.0, |l| l.scale));
            sunrise_gameplay_common::minecart_seat::PASSENGER_Y - 0.6 * scale
        } else {
            sunrise_gameplay_common::minecart_seat::PASSENGER_Y
        };
        position[1] += seat_offset;
        Some(position)
    }

    /// Whether this client moves `vehicle` (`isLocalInstanceAuthoritative` on the client side).
    pub fn controls_vehicle(&self, vehicle: EntityKey) -> bool {
        let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
        facts.is_admitted(vehicle)
            && is_local_instance_authoritative(&self.client.riding, vehicle, Side::Client, &facts)
    }

    /// `AbstractBoat.getControllingPassenger`: `vehicle` is a boat whose first passenger is this client's player.
    pub fn controls_boat(&self, vehicle: EntityKey) -> bool {
        self.controls_vehicle(vehicle)
            && self
                .client
                .replica_store
                .view()
                .base(vehicle)
                .is_some_and(|base| is_boat_kind(base.kind))
    }

    /// The root vehicle the local player sends `MoveVehicle` for (`LocalPlayer.tick`).
    fn driven_root(&self) -> Option<EntityKey> {
        let local = self.local_key()?;
        let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
        if !facts.is_admitted(self.client.riding.root_of(local)) {
            return None;
        }
        client_move_vehicle_root(&self.client.riding, local, &facts)
    }

    /// `LocalPlayer.aiStep`'s jump bar on the directly controlled jumpable mount, never the root: charges, latches and sends `START_RIDING_JUMP`.
    pub fn remote_charge_jump(&mut self, lp: &mut crate::game::ClientTurn, keys: Keys) {
        let Some(local) = self.local_key() else {
            return;
        };
        let jump_vehicle = {
            let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
            self.client
                .riding
                .vehicle_of(local)
                .filter(|&vehicle| facts.is_admitted(vehicle))
                .and_then(|_| client_jump_vehicle(&self.client.riding, local, &facts))
        };
        let jump = charge_mount_jump_state(&mut lp.common.pl.mount, jump_vehicle.is_some(), keys);
        if jump <= 0.0 {
            return;
        }
        let scale = lp.common.pl.mount.jump_scale;
        if let Some(vehicle) = jump_vehicle {
            self.client
                .riding
                .latch_jump(vehicle, (scale * 100.0).floor() as u8);
        }
        if let Some(id) = self.client.remote.as_ref().map(|r| r.entity_id) {
            self.send(lp, riding_jump(id, scale));
        }
    }

    /// `LocalPlayer.tick` for a passenger: its look, then the root vehicle it moves, which is present only when `MoveVehicle` follows (then its sprint).
    pub fn remote_vehicle_packets(&self, lp: &crate::game::ClientTurn) -> Vec<S> {
        let Some(local) = self.local_key() else {
            return Vec::new();
        };
        let Some(p) = lp.common.pl.player.as_ref() else {
            return Vec::new();
        };
        if self.client.riding.vehicle_of(local).is_none() {
            return Vec::new();
        }
        let mut out = vec![S::MovePlayerRot(play::MovePlayerRot {
            yaw: lp.common.pl.yaw,
            pitch: lp.common.pl.pitch,
            flags: play::pack_move_player_flags(p.ground.on_ground, p.collision.horizontal),
        })];
        if let Some(root) = self.driven_root()
            && let Some(base) = self.client.replica_store.view().base(root)
        {
            out.push(mount_move(base));
        }
        out
    }

    /// The vehicle this client moves, as `PositionMoveRotation.of` sees it: its pose and its known movement, which is the local player's.
    pub(in crate::game::client_side) fn driven_vehicle(
        &self,
        lp: &crate::game::ClientTurn,
        vehicle: EntityKey,
    ) -> Option<(Vec3, f32, f32, Vec3)> {
        if self.local_key() == Some(vehicle) || !self.controls_vehicle(vehicle) {
            return None;
        }
        let base = self.client.replica_store.view().base(vehicle)?;
        let known = lp
            .common
            .pl
            .player
            .as_ref()
            .map_or(Vec3::ZERO, |p| p.velocity);
        Some((base.position(), base.yaw, base.pitch, known))
    }

    /// `Entity.getClientPosition` of the root vehicle this client moves.
    pub(in crate::game::client_side) fn driven_client_position(&self) -> Option<Vec3> {
        let root = self.driven_root()?;
        self.client
            .replica_store
            .view()
            .base(root)
            .map(EntityBase::position)
    }

    fn write_vehicle_state(
        &mut self,
        vehicle: EntityKey,
        pose: Option<(Vec3, (f32, f32))>,
        velocity: Option<Vec3>,
        on_ground: Option<bool>,
    ) {
        let mut edit = self.client.replica_store.edit();
        if let Some((at, _)) = pose {
            edit.set_position(ClientOccupant(vehicle), at);
        }
        if let Some((mut actor, _)) = edit.turn_view(vehicle) {
            if let Some((_, (yaw, pitch))) = pose {
                actor.set_rotation(yaw, pitch);
            }
            if let Some(velocity) = velocity {
                actor.set_velocity(velocity);
            }
            if let Some(on_ground) = on_ground {
                actor.set_on_ground(on_ground);
            }
        }
        edit.commit();
    }

    /// `handleTeleportEntity` of the vehicle this client moves: true when it was put there and reported (over 64 blocks), false when it eases there.
    pub(in crate::game::client_side) fn teleport_driven_vehicle(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: EntityKey,
        to: [f64; 3],
        rotation: (f32, f32),
        velocity: Vec3,
        on_ground: bool,
    ) -> bool {
        let at = Vec3::new(to[0], to[1], to[2]);
        let Some(base) = self.client.replica_store.view().base(vehicle) else {
            return false;
        };
        let far = base.position().distance_squared(at) > 4096.0;
        self.write_vehicle_state(
            vehicle,
            far.then_some((at, rotation)),
            Some(velocity),
            Some(on_ground),
        );
        if far
            && let Some(report) = self
                .remote_vehicle_packets(lp)
                .into_iter()
                .find(|packet| matches!(packet, S::MoveVehicle(_)))
        {
            self.send(lp, report);
        }
        far
    }

    /// `ClientPacketListener.handleMoveVehicle`: the server put the root vehicle the player moves back (`absSnapTo`); returns it so its interpolation can be cancelled.
    pub(in crate::game::client_side) fn remote_move_vehicle(
        &mut self,
        position: [f64; 3],
        (yaw, pitch): (f32, f32),
    ) -> Option<EntityKey> {
        let root = self.driven_root()?;
        let at = Vec3::new(position[0], position[1], position[2]);
        let rotation = (yaw % 360.0, pitch.clamp(-90.0, 90.0) % 360.0);
        self.write_vehicle_state(root, Some((at, rotation)), None, None);
        Some(root)
    }

    /// Writes `vel` as the motion of the boat `key` through one store edit.
    fn write_boat_velocity(&mut self, key: EntityKey, vel: Vec3) {
        let mut edit = self.client.replica_store.edit();
        if let Some((mut actor, _)) = edit.turn_view(key) {
            actor.set_velocity(vel);
        }
        edit.commit();
    }

    /// `AbstractBoat.handleEntityEvent`: 71 and 72, a bubble column dragging the boat down or throwing it up.
    pub(in crate::game::client_side) fn remote_boat_event(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        event: i8,
    ) {
        let drag_down = event == sunrise_gameplay_common::game::boats_common::BUBBLE_DOWN_EVENT;
        if !drag_down && event != sunrise_gameplay_common::game::boats_common::BUBBLE_UP_EVENT {
            return;
        }
        let Some(key) = self
            .replica_key(id)
            .filter(|&key| lp.common.lv.bodies.boats.contains(key))
        else {
            return;
        };
        let Some(base) = self.client.replica_store.view().base(key) else {
            return;
        };
        let mut vel = base.velocity;
        self.handle_bubble_column_effect(lp, key, drag_down, &mut vel);
        self.write_boat_velocity(key, vel);
    }

    /// `AbstractBoat.tick`: bubble columns, wobble and oars for every boat on this client.
    pub(in crate::game) fn tick_remote_boat_bubbles(&mut self, lp: &mut crate::game::ClientTurn) {
        let keys: Vec<EntityKey> = lp
            .common
            .lv
            .bodies
            .boats
            .iter()
            .map(|(key, _)| key)
            .collect();
        for key in keys {
            let driven = self.controls_vehicle(key);
            if !driven {
                // The non-authoritative copy keeps no motion for the next time this player drives it.
                self.write_boat_velocity(key, Vec3::ZERO);
                if let Some(b) = lp.common.lv.bodies.boats.get_mut(key) {
                    b.delta_rotation = 0.0;
                }
                self.refresh_boat_status(lp, key);
            }
            let Some(base) = self.client.replica_store.view().base(key) else {
                continue;
            };
            let (pos, mut vel) = (base.position(), base.velocity);
            let Some(boat) = lp.common.lv.bodies.boats.get(key) else {
                continue;
            };
            let touches = self.common.boat_bubble_columns(&lp.common, boat, pos);
            for pass in 0..2 {
                if pass == 1 && driven {
                    self.boat_second_step(lp, key, &mut vel);
                }
                for &column in &touches {
                    if column.surface {
                        if self.common.boat_splash_roll(&mut lp.common, key) {
                            self.boat_bubble_splash(lp, key);
                        }
                    } else if driven {
                        self.boat_inside_bubble_column(lp, key, column, &mut vel);
                    }
                }
            }
            self.write_boat_velocity(key, vel);
            if let Some(b) = lp.common.lv.bodies.boats.get_mut(key) {
                b.tick_bubble_wobble();
            }
            if !driven && let Some(b) = lp.common.lv.bodies.boats.get_mut(key) {
                let random = self
                    .client
                    .replica_store
                    .random_mut(key)
                    .expect("boat key is a live replica");
                Self::tick_boat_paddles(b, pos, random, &mut self.client.audio.0);
            }
        }
    }

    /// `LocalPlayer.aiStep` decides sprint after the rider's base tick sampled fluids.
    pub(in crate::game::client_side) fn remote_rider_sprint(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        keys: Keys,
        window: i32,
    ) -> sunrise_game_data::Result<()> {
        let mount = self.local_key().and_then(|local| {
            let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
            self.client
                .riding
                .vehicle_of(local)
                .filter(|&vehicle| facts.is_admitted(vehicle))
                .and_then(|_| self.client.riding.direct_controlled_vehicle(local, &facts))
                .filter(|&vehicle| facts.is_mob(vehicle))
                .map(|vehicle| facts.kind(vehicle))
        });
        let can_sprint = mount.is_some_and(|kind| matches!(kind, vt::CAMEL | vt::CAMEL_HUSK));
        self.player_sprint_tick(lp, keys, window, Some((can_sprint, mount.is_some())))
    }

    /// The level a mount this client predicts is hurt in, with the client's hooks and the tags its server sent.
    pub fn predicting_damage_level<'a>(
        &'a self,
        lp: &'a crate::game::ClientTurn,
        lent: &'a mut sunrise_sim::health::LentLevel,
        hooks: &'a sunrise_sim::health::DamageHooks,
    ) -> sunrise_sim::health::DamageLevel<'a> {
        sunrise_sim::health::DamageLevel::lent(
            &lp.common.lv.world,
            self.common.level_data.game_time,
            self.common.pack.assets.registry,
            lent,
            self.client.remote.as_ref().and_then(|r| r.tags.as_ref()),
            None,
            hooks,
        )
        .on_client(true)
    }
}

/// `LocalPlayer.sendRidingJump`: START_RIDING_JUMP with `floor(getJumpRidingScale() * 100)`.
pub fn riding_jump(player: i32, scale: f32) -> S {
    S::PlayerCommand(play::PlayerCommand {
        id: player,
        action: 3,
        data: (scale * 100.0).floor() as i32,
    })
}

/// `ServerboundMoveVehiclePacket.fromEntity`: where the vehicle this client moves is and how it is turned.
pub fn mount_move(base: &EntityBase) -> S {
    let at = base.position();
    S::MoveVehicle(play::MoveVehicleRequest {
        position: [at.x, at.y, at.z],
        yaw: base.yaw,
        pitch: base.pitch,
        on_ground: base.flags.contains(BaseFlags::ON_GROUND),
    })
}

/// Avatar's VEHICLE attachment scales independently of the vehicle's seat.
pub fn generic_player_seat(at: glam::DVec3, before: glam::DVec3, scale: f32) -> (Vec3, Vec3) {
    let offset = 0.6 * f64::from(scale);
    (
        Vec3::new(at.x, at.y - offset, at.z),
        Vec3::new(before.x, before.y - offset, before.z),
    )
}
