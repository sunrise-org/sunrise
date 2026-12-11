use crate::game::ClientGame;
use indexmap::IndexMap;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::minecarts::cart_seat;
use sunrise_gameplay_common::game::native_hooks::rider_position::GameHooks as _;
use sunrise_gameplay_common::game::passengers_common::{
    boat_seat_facing, player_box_top, seat_position_on_cushion, seat_position_on_tnt,
    vehicle_box_width,
};
use sunrise_gameplay_common::game::seats_common::Seat;
use sunrise_gameplay_common::minecart_seat::cart_seat_offset;
use sunrise_level::camera_math::wrap_degrees;
use sunrise_level::fast_hash::FxHashMap;
use sunrise_sim::mobs::MobRides as _;
use sunrise_sim::mobs::drops::is_animal;
use sunrise_sim::mobs::riders;
use sunrise_sim::store::base::EntityBase;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ClientOccupant;

/// The mobs riding each vehicle, vehicles in the mob store's order.
type Riding = IndexMap<EntityKey, Vec<EntityKey>>;

impl ClientGame<'_> {
    /// The replica's base, copied out of the client store.
    fn client_replica_base(&self, key: EntityKey) -> Option<EntityBase> {
        self.client.replica_store.view().base(key).copied()
    }

    /// Client-side seat for a remote general entity row, at its base (its old pose when `previous`).
    pub(in crate::game) fn client_general_seat(&self, id: u32, previous: bool) -> Option<Seat> {
        let key = self.client.replicas.key_by_wire_i32(id as i32)?;
        let type_slot = self
            .client
            .remote
            .as_ref()?
            .general
            .rows
            .get(&(id as i32))?
            .type_slot;
        let (at, yaw) = if previous {
            let pose = self.client.replicas.live_pose(key)?;
            (pose.old_pos, pose.old_yaw)
        } else {
            let base = self.client_replica_base(key)?;
            (base.position(), base.yaw)
        };
        Some(Seat::general(type_slot, at, yaw))
    }

    pub(in crate::game) fn remote_rider_position_override(
        &self,
        lp: &crate::game::ClientTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        let slot = self
            .client
            .remote
            .as_ref()?
            .general
            .rows
            .get(&(vehicle as i32))?
            .type_slot;
        self.rider_position_override(lp, slot, vehicle, rider)
    }

    /// Client-side non-steerable seat lookup (remote general row, armor stand, or kept entity).
    pub(in crate::game::client_side) fn client_seat(
        &self,
        lp: &crate::game::ClientTurn,
        id: u32,
    ) -> Option<Seat> {
        if let Some(seat) = self.client_general_seat(id, false) {
            return Some(seat);
        }
        let key = self.client.replicas.key_by_wire_i32(id as i32)?;
        let a = lp.common.lv.bodies.armor_stands.get(key)?;
        let (height, width) = if a.marker {
            (0.0, 0.0)
        } else if a.small {
            (f64::from(0.9875_f32), 0.25)
        } else {
            (f64::from(1.975_f32), 0.5)
        };
        let position = self.client_replica_base(key)?.position();
        Some(Seat {
            position,
            height,
            width,
            attachment: [0.0, height, 0.0],
            yaw: 0.0,
        })
    }

    /// Client-side passenger order: the riding graph's seat order.
    pub(in crate::game::client_side) fn client_passenger_order(&self, vehicle: u32) -> Vec<u32> {
        let Some(key) = self.client.replicas.key_by_wire_i32(vehicle as i32) else {
            return Vec::new();
        };
        self.client
            .replica_store
            .view()
            .riding()
            .passengers_of(ClientOccupant(key))
            .iter()
            .filter_map(|&rider| self.client.replicas.wire_of_key(rider.key()))
            .map(|id| id.get())
            .collect()
    }

    /// Client-side seat index and passenger count on `vehicle`.
    pub(in crate::game::client_side) fn client_passenger_place(
        &self,
        vehicle: u32,
        rider: u32,
    ) -> (usize, usize) {
        let order = self.client_passenger_order(vehicle);
        let index = order.iter().position(|&id| id == rider).unwrap_or(0);
        (index, order.len().max(1))
    }

    /// The mobs riding each vehicle in the riding graph, in the mobs' order.
    fn client_riding_mobs(&self, lp: &crate::game::ClientTurn) -> Riding {
        let mut riding = Riding::new();
        let graph = self.client.replica_store.view().riding();
        for (key, _) in lp.common.lv.bodies.mobs.iter() {
            if let Some(vehicle) = graph.vehicle_of(ClientOccupant(key)) {
                riding.entry(vehicle.key()).or_default().push(key);
            }
        }
        riding
    }

    /// Places the mob riders of a boat, minecart, primed TNT or cushion, which seat their own riders.
    fn client_seat_vehicle_mobs(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: EntityKey,
        riders: &[EntityKey],
    ) {
        let Some(base) = self.client_replica_base(vehicle) else {
            return;
        };
        let Some(width) = vehicle_box_width(base.kind) else {
            return;
        };
        let Some(pose) = self.client.replicas.live_pose(vehicle) else {
            return;
        };
        let (old, old_yaw) = (pose.old_pos, pose.old_yaw);
        let bodies = &lp.common.lv.bodies;
        if bodies.boats.contains(vehicle) {
            self.client_seat_boat_mobs(lp, vehicle, riders, (base, old, old_yaw), width);
        } else if bodies.carts.contains(vehicle) {
            self.client_seat_cart_mobs(lp, vehicle, riders, (base, old), width);
        } else if bodies.tnts.contains(vehicle) {
            self.client_seat_tnt_mobs(lp, vehicle, riders, (base, old), width);
        } else if bodies.cushions.contains(vehicle) {
            self.client_seat_cushion_mobs(lp, riders, base.position(), width);
        }
    }

    fn client_seat_boat_mobs(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: EntityKey,
        riders: &[EntityKey],
        (base, old, old_yaw): (EntityBase, Vec3, f32),
        width: f32,
    ) {
        let mobs: Vec<EntityKey> = riders
            .iter()
            .copied()
            .filter(|&key| {
                lp.common.lv.bodies.mobs.get(key).is_some_and(|m| {
                    !m.removed
                        && sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, key)
                            .is_some_and(|s| s.alive())
                })
            })
            .collect();
        if mobs.is_empty() {
            return;
        }
        let wire = base.id.get();
        let order = self.client_passenger_order(wire);
        let count = order.len().max(mobs.len());
        let Some(b) = lp.common.lv.bodies.boats.get_mut(vehicle) else {
            return;
        };
        b.previous = old;
        b.previous_yaw = old_yaw;
        let b = &*b;
        let full = count == b.max_passengers();
        let delta = b.delta_rotation;
        let boat_box = b.bounds_at(base.position());
        let ridden = sunrise_sim::motion::RiddenBoat {
            under_water: b.under_water(),
            max_y: boat_box.max_position().y,
        };
        let mut seats = Vec::with_capacity(mobs.len());
        for (n, &key) in mobs.iter().enumerate() {
            let Some(rider) = self.client.replicas.wire_of_key(key).map(|id| id.get()) else {
                continue;
            };
            let Some(m) = lp.common.lv.bodies.mobs.get(key) else {
                continue;
            };
            let animal = is_animal(m.species());
            let offset = riders::vehicle_attachment(m, width);
            let index = order.iter().position(|&id| id == rider).unwrap_or(n);
            let turns = !self.items().entity_type_tags.has_bit(
                m.kind.flags.entity_tag_slot,
                sunrise_items::items::EntityTypeTags::CAN_TURN_IN_BOATS,
            );
            seats.push((
                key,
                offset,
                b.seat(base.position(), index, count, animal, offset, false),
                b.seat(base.position(), index, count, animal, offset, true),
                turns.then(|| boat_seat_facing(b.yaw, b.previous_yaw, animal, full, rider)),
            ));
        }
        for (key, offset, at, previous, facing) in seats {
            let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                continue;
            };
            m.seated(wire, offset, boat_box);
            m.fluids.boat = Some((wire, ridden));
            m.extra.passenger = true;
            self.place_replica(key, at, previous);
            self.unground_replica(key);
            m.ai.nav.stop();
            let Some((body, previous_body)) = facing else {
                continue;
            };
            m.head_yaw += delta;
            m.body_yaw = body;
            m.previous_body_yaw = previous_body;
            m.yaw = body;
            m.previous_yaw = previous_body;
            self.turn_replica(key, body, previous_body);
            let limit = m.kind.max_head_y_rot;
            let d = wrap_degrees(body - m.head_yaw);
            m.head_yaw += d - d.clamp(-limit, limit);
        }
    }

    fn client_seat_cart_mobs(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: EntityKey,
        riders: &[EntityKey],
        (base, old): (EntityBase, Vec3),
        width: f32,
    ) {
        let Some(cart) = lp.common.lv.bodies.carts.get(vehicle) else {
            return;
        };
        let cart_box = cart.bounds_at(base.position());
        for &key in riders {
            let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                continue;
            };
            let attachment = riders::vehicle_attachment(m, width);
            let offset = cart_seat_offset(m.species(), attachment);
            m.seated(base.id.get(), attachment, cart_box);
            m.extra.passenger = true;
            self.place_replica(
                key,
                cart_seat(base.position(), offset),
                cart_seat(old, offset),
            );
            self.unground_replica(key);
            m.ai.nav.stop();
        }
    }

    fn client_seat_tnt_mobs(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        vehicle: EntityKey,
        riders: &[EntityKey],
        (base, old): (EntityBase, Vec3),
        width: f32,
    ) {
        let Some(tnt) = lp.common.lv.bodies.tnts.get(vehicle) else {
            return;
        };
        let tnt_box = tnt.bounds_at(base.position());
        for &key in riders {
            let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                continue;
            };
            let offset = riders::vehicle_attachment(m, width);
            m.seated(base.id.get(), offset, tnt_box);
            m.extra.passenger = true;
            self.place_replica(
                key,
                seat_position_on_tnt(base.position(), offset),
                seat_position_on_tnt(old, offset),
            );
            self.unground_replica(key);
            m.ai.nav.stop();
        }
    }

    fn client_seat_cushion_mobs(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        riders: &[EntityKey],
        cushion: Vec3,
        width: f32,
    ) {
        for &key in riders {
            let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                continue;
            };
            let at = seat_position_on_cushion(cushion, riders::vehicle_attachment(m, width));
            m.extra.passenger = true;
            self.place_replica(key, at, at);
            self.unground_replica(key);
            m.ai.nav.stop();
        }
    }

    /// Whether the vehicle's own seating pass places its mob riders.
    fn client_seats_own_riders(lp: &crate::game::ClientTurn, vehicle: EntityKey) -> bool {
        let bodies = &lp.common.lv.bodies;
        bodies.boats.contains(vehicle)
            || bodies.carts.contains(vehicle)
            || bodies.cushions.contains(vehicle)
            || bodies.tnts.contains(vehicle)
    }

    fn client_seat_static_mobs(&mut self, lp: &mut crate::game::ClientTurn, riding: &Riding) {
        for (&vehicle_key, keys) in riding {
            let Some(vehicle) = self
                .client
                .replicas
                .wire_of_key(vehicle_key)
                .map(|id| id.get())
            else {
                continue;
            };
            let Some(seat) = self.client_seat(lp, vehicle) else {
                continue;
            };
            for &key in keys {
                let Some(rider) = self.client.replicas.wire_of_key(key) else {
                    continue;
                };
                let position = self.remote_rider_position_override(lp, vehicle, rider.get());
                let Some(mob) = lp.common.lv.bodies.mobs.get_mut(key) else {
                    continue;
                };
                let at = match position {
                    Some(at) => at,
                    None => seat.passenger_position(riders::vehicle_attachment(mob, seat.width)),
                };
                mob.extra.passenger = true;
                self.place_replica(key, at, at);
                self.unground_replica(key);
                mob.ai.nav.stop();
            }
        }
    }

    /// Client-side `Entity.positionRider` for a general passenger, whose own vehicle attachment is zero.
    pub(in crate::game) fn client_general_passenger_position(
        &self,
        lp: &crate::game::ClientTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        if let Some(seat) = self.client_seat(lp, vehicle) {
            return Some(
                self.remote_rider_position_override(lp, vehicle, rider)
                    .unwrap_or_else(|| seat.passenger_position(0.0)),
            );
        }
        let key = self.client.replicas.key_by_wire_i32(vehicle as i32);
        if let Some(k) = key
            && let Some(b) = lp.common.lv.bodies.boats.get(k)
        {
            let position = self.client_replica_base(k)?.position();
            let (index, count) = self.client_passenger_place(vehicle, rider);
            return Some(b.seat(position, index, count, false, 0.0, false));
        }
        if let Some(k) = key
            && lp.common.lv.bodies.carts.contains(k)
        {
            let position = self.client_replica_base(k)?.position();
            return Some(super::minecarts::cart_general_seat(position));
        }
        if let Some(k) = key
            && vehicle != 0
            && lp.common.lv.bodies.tnts.contains(k)
        {
            let position = self.client_replica_base(k)?.position();
            return Some(sunrise_gameplay_common::game::tnt_common::tnt_general_seat(
                position,
            ));
        }
        if let Some(k) = key
            && let Some(v) = lp.common.lv.bodies.mobs.get(k)
            && let Some(base) = self.client_replica_base(k).filter(|b| !b.is_removed())
        {
            let (index, count) = self.client_passenger_place(vehicle, rider);
            let attachment = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                v, false, index, count,
            );
            return Some(riders::seat(attachment, 0.0, base.position(), base.yaw));
        }
        let at =
            self.client_passenger_riding_position(lp, vehicle, None, None, &FxHashMap::default())?;
        Some(Vec3::new(at.x, at.y, at.z))
    }

    /// `EntityAttachment.PASSENGER`'s fallback for a type that declares none: the top of its box.
    fn box_top_attachment(&self, lp: &crate::game::ClientTurn, key: EntityKey) -> Option<f64> {
        let bodies = &lp.common.lv.bodies;
        let height = if bodies.falling.contains(key) || bodies.tnts.contains(key) {
            0.98_f32
        } else if bodies.items.contains(key) {
            0.25
        } else if bodies.crystals.contains(key) {
            2.0
        } else if bodies.dragons.contains(key) {
            3.0
        } else {
            return None;
        };
        Some(f64::from(height))
    }

    /// Client-side `Entity.getPassengerRidingPosition`.
    pub(in crate::game) fn client_passenger_riding_position(
        &self,
        lp: &crate::game::ClientTurn,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &FxHashMap<u32, EntityKey>, // LOOKUP
    ) -> Option<glam::DVec3> {
        self.client_passenger_riding_position_inner(
            lp,
            vehicle,
            me,
            own_seat,
            index,
            &mut Vec::new(),
        )
    }

    pub(in crate::game::client_side) fn client_passenger_riding_position_inner(
        &self,
        lp: &crate::game::ClientTurn,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &FxHashMap<u32, EntityKey>, // LOOKUP
        path: &mut Vec<u32>,
    ) -> Option<glam::DVec3> {
        if path.len() >= 64 || path.contains(&vehicle) {
            return None;
        }
        path.push(vehicle);
        if Some(vehicle) == me {
            let at = own_seat?;
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        let wire_key = self.client.replicas.key_by_wire_i32(vehicle as i32);
        if let Some(k) = index.get(&vehicle).copied().or(wire_key)
            && let Some(v) = lp.common.lv.bodies.mobs.get(k)
        {
            let base = self.client_replica_base(k)?;
            // Another player: the top of its box for the pose its server synced.
            let attachment = if &*v.kind.id == "minecraft:player" {
                [
                    0.0,
                    player_box_top(v.extra.synced_pose, riders::scale(v)),
                    0.0,
                ]
            } else {
                riders::passenger_attachment(v)
            };
            let at = riders::seat(attachment, 0.0, base.position(), base.yaw);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(d) = self.display(vehicle as i32) {
            return if let Some(parent) = self.client_entity_vehicle(vehicle) {
                self.client_passenger_riding_position_inner(lp, parent, me, own_seat, index, path)
            } else {
                Some(d.position())
            };
        }
        if let Some(i) = self.client.interactions.get(&(vehicle as i32)) {
            if let Some(parent) = i.vehicle {
                return self
                    .client_passenger_riding_position_inner(lp, parent, me, own_seat, index, path);
            }
            let at = i.position;
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(k) = wire_key
            && let Some(b) = lp.common.lv.bodies.boats.get(k)
        {
            let position = self.client_replica_base(k)?.position();
            let count = self.client_passenger_order(vehicle).len().max(1);
            let at = b.seat(position, 0, count, false, 0.0, false);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(k) = wire_key
            && lp.common.lv.bodies.carts.contains(k)
        {
            let position = self.client_replica_base(k)?.position();
            let at = sunrise_gameplay_common::game::minecarts::player_cart_seat(position);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(k) = wire_key
            && let Some(a) = lp.common.lv.bodies.armor_stands.get(k)
        {
            let height = if a.marker {
                0.0
            } else if a.small {
                f64::from(0.9875_f32)
            } else {
                f64::from(1.975_f32)
            };
            let at = if let Some(parent) = a.vehicle {
                self.client_passenger_riding_position_inner(lp, parent, me, own_seat, index, path)?
            } else {
                let p = self.client_replica_base(k)?.position();
                glam::DVec3::new(p.x, p.y, p.z)
            };
            return Some(at + glam::DVec3::Y * height);
        }
        if let Some(seat) = self.client_general_seat(vehicle, false) {
            let at = seat.passenger_position(0.0);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        // Any other tracked entity sits on its feet; an area effect cloud is
        // 0.5 tall, and ModelEngine parks a model's pivot half a block below
        // its feet for exactly that.
        let key = wire_key?;
        let base = self.client_replica_base(key)?;
        let kind = sunrise_sim::store::classes_generated::kind_spec(base.kind)?.id;
        let position = if let Some(parent) = self
            .client
            .replica_store
            .view()
            .riding()
            .vehicle_of(ClientOccupant(key))
            .map(ClientOccupant::key)
        {
            let parent_wire = self.client.replicas.wire_of_key(parent)?.get();
            let at = self.client_passenger_riding_position_inner(
                lp,
                parent_wire,
                me,
                own_seat,
                index,
                path,
            )?;
            [at.x, at.y, at.z]
        } else {
            let p = base.position();
            [p.x, p.y, p.z]
        };
        let lift = if kind == "minecraft:area_effect_cloud" {
            0.5
        } else if kind == "minecraft:player" {
            // A player this client has no copy of yet, so no synced pose: standing.
            player_box_top(0, 1.0)
        } else {
            self.box_top_attachment(lp, key).unwrap_or(0.0)
        };
        Some(glam::DVec3::new(
            position[0],
            position[1] + lift,
            position[2],
        ))
    }

    /// Client-side `Entity.positionRider` for mobs, displays, interactions, and stands.
    pub fn client_position_riders(&mut self, lp: &mut crate::game::ClientTurn) {
        let riding = self.client_riding_mobs(lp);
        for (&vehicle, riders) in &riding {
            self.client_seat_vehicle_mobs(lp, vehicle, riders);
        }
        // LOOKUP: a mob by wire id
        let index: FxHashMap<u32, EntityKey> = lp
            .common
            .lv
            .bodies
            .mobs
            .iter()
            .filter_map(|(key, _)| Some((self.client.replicas.wire_of_key(key)?.get(), key)))
            .collect();
        let mounted: Vec<(EntityKey, EntityKey, u32)> = riding
            .iter()
            .flat_map(|(&vehicle, riders)| {
                let wire = self.client.replicas.wire_of_key(vehicle).map(|id| id.get());
                riders
                    .iter()
                    .filter_map(move |&key| Some((key, vehicle, wire?)))
            })
            .collect();
        // Seat non-mob-backed rows before mobs use them as vehicles.
        self.position_remote_general_passengers(lp, false);
        self.client_seat_static_mobs(lp, &riding);
        // Riders of riders settle over a few passes.
        for _ in 0..3 {
            for &(key, vehicle_key, v) in &mounted {
                let Some(&j) = index.get(&v) else {
                    if Self::client_seats_own_riders(lp, vehicle_key)
                        || self.client_general_seat(v, false).is_some()
                    {
                        continue;
                    }
                    let me = self.client.replicas.local_id().map(|id| id.wire.get());
                    let own_seat = lp.common.pl.player.as_ref().map(|p| {
                        p.position
                            .add_vector(Vec3::new(0.0, f64::from(p.dimensions.height), 0.0))
                    });
                    let Some(at) =
                        self.client_passenger_riding_position(lp, v, me, own_seat, &index)
                    else {
                        continue;
                    };
                    let Some(old) = self.client.replicas.live_pose(key).map(|p| p.old_pos) else {
                        continue;
                    };
                    let Some(rider) = lp.common.lv.bodies.mobs.get(key) else {
                        continue;
                    };
                    let offset = riders::vehicle_attachment(rider, 0.0);
                    let before = self
                        .display(v as i32)
                        .map(|d| d.previous_position())
                        .unwrap_or_else(|| glam::DVec3::new(old.x, old.y + offset, old.z));
                    let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                        continue;
                    };
                    let seat = Vec3::new(at.x, at.y, at.z);
                    m.seated(v, offset, Aabb::new(seat, seat));
                    m.extra.passenger = true;
                    self.place_replica(
                        key,
                        Vec3::new(at.x, at.y - offset, at.z),
                        Vec3::new(before.x, before.y - offset, before.z),
                    );
                    self.unground_replica(key);
                    m.ai.nav.stop();
                    continue;
                };
                let Some(vehicle) = lp.common.lv.bodies.mobs.get(j) else {
                    continue;
                };
                let Some(rider) = lp.common.lv.bodies.mobs.get(key) else {
                    continue;
                };
                let Some(rider_wire) = self.client.replicas.wire_of_key(key) else {
                    continue;
                };
                let place = if sunrise_sim::mobs::camel::is_camel(vehicle.species())
                    || vehicle.species() == sunrise_sim::mobs::Species::HappyGhast
                    || vehicle.kind.passenger_attachments.len() > 1
                {
                    self.client_passenger_place(v, rider_wire.get())
                } else {
                    (0, 1)
                };
                let attach = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                    vehicle,
                    sunrise_sim::mobs::drops::is_animal(rider.species()),
                    place.0,
                    place.1,
                );
                let Some(vehicle_base) = self.client_replica_base(j) else {
                    continue;
                };
                let Some(vehicle_pose) = self.client.replicas.live_pose(j) else {
                    continue;
                };
                let (pos, prev) = (vehicle_base.position(), vehicle_pose.old_pos);
                let (yaw, prev_yaw) = (vehicle_base.yaw, vehicle_pose.old_yaw);
                let (body, prev_body) = (vehicle.body_yaw, vehicle.previous_body_yaw);
                let Some(rider_base) = self.client_replica_base(key) else {
                    continue;
                };
                let Some(vehicle_synced) =
                    sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, j)
                else {
                    continue;
                };
                let controlling = riders::controls_vehicle(
                    vehicle_synced,
                    &rider_base,
                    vehicle.rider.is_some() || self.local_vehicle() == Some(v),
                    self.items().entity_type_tags.has_bit(
                        rider.kind.flags.entity_tag_slot,
                        sunrise_items::items::EntityTypeTags::NON_CONTROLLING_RIDER,
                    ),
                    self.mob_rides().first_passenger(v),
                );
                let takes_body = riders::takes_vehicle_body(vehicle, rider, controlling);
                let vehicle_width = vehicle.width();
                let vehicle_box = vehicle.bounds(&vehicle_base);
                let offset = riders::vehicle_attachment(rider, vehicle_width);
                let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
                    continue;
                };
                m.seated(v, offset, vehicle_box);
                m.extra.passenger = true;
                self.place_replica(
                    key,
                    riders::seat(attach, offset, pos, yaw),
                    riders::seat(attach, offset, prev, prev_yaw),
                );
                self.unground_replica(key);
                if takes_body {
                    m.body_yaw = body;
                    m.previous_body_yaw = prev_body;
                }
                m.extra.vehicle_body = Some((v, prev_body, body));
                m.ai.nav.stop();
            }
        }
        // Seat mob-backed rows only after the mobs have reached their seats.
        self.position_remote_general_passengers(lp, true);
        let me = self.client.replicas.local_id().map(|id| id.wire.get());
        let own_seat = lp.common.pl.player.as_ref().map(|p| {
            p.position
                .add_vector(Vec3::new(0.0, f64::from(p.dimensions.height), 0.0))
        });
        for _ in 0..3 {
            let mut vehicles: Vec<u32> = self
                .displays()
                .filter_map(|d| self.client_entity_vehicle(d.wire as u32))
                .chain(self.client.interactions.values().filter_map(|i| i.vehicle))
                .collect();
            vehicles.sort_unstable();
            vehicles.dedup();
            // LOOKUP: a vehicle's seat by wire id
            let seat_at: FxHashMap<u32, glam::DVec3> = vehicles
                .into_iter()
                .filter_map(|v| {
                    self.client_passenger_riding_position(lp, v, me, own_seat, &index)
                        .map(|at| (v, at))
                })
                .collect();
            let seated: Vec<(EntityKey, i32, glam::DVec3)> = self
                .displays()
                .filter_map(|d| {
                    let vehicle = self.client_entity_vehicle(d.wire as u32)?;
                    Some((d.key, d.wire, *seat_at.get(&vehicle)?))
                })
                .collect();
            for (key, id, at) in seated {
                self.ride_display(key, at);
                self.client
                    .client_pick
                    .sections
                    .get_mut()
                    .move_id(id as u32, at.to_array());
            }
            for interaction in self.client.interactions.values_mut() {
                if let Some(at) = interaction.vehicle.and_then(|v| seat_at.get(&v)) {
                    crate::game::client_side::interactions::ride_to(interaction, *at);
                }
            }
        }
        for (key, stand) in lp.common.lv.bodies.armor_stands.iter() {
            let Some(vehicle) = stand.vehicle else {
                continue;
            };
            let Some(at) = self.client_passenger_riding_position(lp, vehicle, me, own_seat, &index)
            else {
                continue;
            };
            let Some(old) = self.client.replicas.live_pose(key).map(|p| p.old_pos) else {
                continue;
            };
            let before = index
                .get(&vehicle)
                .and_then(|&j| {
                    let v = lp.common.lv.bodies.mobs.get(j)?;
                    let pose = self.client.replicas.live_pose(j)?;
                    Some(riders::seat(
                        riders::passenger_attachment(v),
                        0.0,
                        pose.old_pos,
                        pose.old_yaw,
                    ))
                })
                .unwrap_or(old);
            let at = Vec3::new(at.x, at.y, at.z);
            self.place_replica(key, at, before);
        }
        self.sync_seated_pick_sections(lp);
    }

    /// Armor stands riding the local player, on the top of its box.
    pub(in crate::game::client_side) fn seat_own_stands(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        let (Some(me), Some(p)) = (
            self.client.replicas.local_id().map(|id| id.wire.get()),
            lp.common.pl.player.as_ref(),
        ) else {
            return;
        };
        let up = Vec3::new(0.0, f64::from(p.dimensions.height), 0.0);
        let (at, before) = (
            p.position.add_vector(up),
            self.common.previous_position.add_vector(up),
        );
        for (key, _) in lp
            .common
            .lv
            .bodies
            .armor_stands
            .iter()
            .filter(|(_, a)| a.vehicle == Some(me))
        {
            self.place_replica(key, at, before);
        }
    }

    /// Places a replica at `at` with its old pose at `old` and its velocity stopped.
    fn place_replica(&mut self, key: EntityKey, at: Vec3, old: Vec3) {
        if let Some(pose) = self.client.replicas.live_pose_mut(key) {
            pose.old_pos = old;
        }
        let mut edit = self.client.replica_store.edit();
        edit.set_position(ClientOccupant(key), at);
        if let Some((mut live, _)) = edit.turn_view(key) {
            live.set_velocity(Vec3::ZERO);
        }
        edit.commit();
    }

    /// Turns a replica to `yaw`, its old pose at `old_yaw`, keeping its pitch.
    fn turn_replica(&mut self, key: EntityKey, yaw: f32, old_yaw: f32) {
        if let Some(pose) = self.client.replicas.live_pose_mut(key) {
            pose.old_yaw = old_yaw;
        }
        let mut edit = self.client.replica_store.edit();
        if let Some((mut live, _)) = edit.turn_view(key) {
            let pitch = live.base().pitch;
            live.set_rotation(yaw, pitch);
        }
        edit.commit();
    }

    /// Clears a seated mob's fall distance and grounding in the replica store.
    fn unground_replica(&mut self, key: EntityKey) {
        let mut edit = self.client.replica_store.edit();
        if let Some((mut live, _)) = edit.turn_view(key) {
            live.set_fall_distance(0.0);
            live.set_on_ground(false);
        }
        edit.commit();
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;
