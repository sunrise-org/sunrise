//! Mobs riding mobs: boarding and dismounting, keeping riders on their
//! vehicles, the jockeys that spawn mounted (chicken jockeys, spider
//! jockeys, strider jockeys, zombie horsemen) and the skeleton horse trap.
//! Saving riders under `Passengers` lives in `persist.rs`.
use crate::game::ServerGame;
use std::collections::HashMap;
use sunrise_core::{
    geometry::Vec3,
    random::{LegacyRandom, RandomSource},
};
use sunrise_gameplay_common::game::passengers_common::{Riders, player_box_top};
use sunrise_level::fast_hash::{FxHashMap, FxHashSet};
use sunrise_sim::mobs::{Species, riders};

/// Reusable lookup sets and maps for [`ServerGame::sync_riders`].
#[derive(Default)]
pub(in crate::game) struct SyncRidersScratch {
    boats: FxHashSet<u32>,
    carts: FxHashSet<u32>,
    cushions: FxHashSet<u32>,
    tnts: FxHashSet<u32>,
    index: FxHashMap<u32, usize>,
    riding: FxHashMap<u32, (i64, u32)>,
}

impl SyncRidersScratch {
    fn clear(&mut self) {
        self.boats.clear();
        self.carts.clear();
        self.cushions.clear();
        self.tnts.clear();
        self.index.clear();
        self.riding.clear();
    }
}

/// The seconds a skeleton horse trap waits for a player: 15 minutes.
pub(in crate::game) const TRAP_LIFETIME: i32 = 18000;
/// `SkeletonTrapGoal`: a player this close springs the trap.
pub(in crate::game) const TRAP_RANGE: f64 = 10.0;
/// Ticks of invulnerability the trap's riders and horses start with.
pub(in crate::game) const TRAP_INVULNERABLE: i32 = 60;

pub fn trap_horse_scatter(random: &mut LegacyRandom) -> (f64, f64) {
    (random.triangle(0.0, 1.1485), random.triangle(0.0, 1.1485))
}

impl ServerGame<'_> {
    /// Keep the actual removed object only while a passenger still refers to it.
    pub(in crate::game::server_side) fn retain_removed_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        vehicle: sunrise_gameplay_common::game::entity_memory::RemovedVehicle,
    ) {
        if lp.common.pl.riding == Some(id)
            || self.ridden_by_guest(lp, id)
            || self
                .mob_objects(lp)
                .any(|mob| !mob.removed && mob.extra.mount == Some(id))
            || self
                .common
                .general_passengers(&lp.common, id)
                .next()
                .is_some()
        {
            vehicle.retire_attachment_registration();
            use sunrise_gameplay_common::game::entity_memory::{OffLevel, RemovedVehicle};
            let mob = if matches!(vehicle, RemovedVehicle::Mob { .. }) {
                lp.common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|mob| mob.core.id == id)
                    .or_else(|| {
                        let OffLevel::Mob(mob) = lp.common.lv.persist.off_level.get(&id)? else {
                            return None;
                        };
                        Some(mob)
                    })
            } else {
                None
            };
            let identity = vehicle.membership_identity(mob);
            lp.common.lv.persist.insert_removed_vehicle(
                lp.common.lv.dim().key(),
                id,
                vehicle,
                identity,
            );
            self.score_destroyed_entities(lp);
        }
    }

    pub fn release_removed_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        if lp.common.lv.persist.removed_vehicles.contains_key(&id)
            && lp.common.pl.riding != Some(id)
            && !self.ridden_by_guest(lp, id)
            && !self
                .mob_objects(lp)
                .any(|mob| !mob.removed && mob.extra.mount == Some(id))
            && self
                .common
                .general_passengers(&lp.common, id)
                .next()
                .is_none()
        {
            self.retire_unreferenced_vehicle(lp, id);
        }
    }

    /// Resident passengers below an object that never joined cannot be reached
    /// by ServerLevel's recursive passenger tick. Empty on the normal path.
    pub fn mobs_below_off_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> std::collections::HashSet<u32> {
        if lp.common.lv.persist.off_level.is_empty() {
            return Default::default();
        }
        let mounts: HashMap<_, _> = self
            .mob_objects(lp)
            .filter(|m| !m.removed)
            .map(|m| (m.core.id, m.extra.mount))
            .collect();
        lp.common
            .lv
            .entities
            .mobs
            .iter()
            .filter_map(|m| {
                let mut mount = m.extra.mount;
                for _ in 0..mounts.len() {
                    let id = mount?;
                    if lp.common.lv.persist.off_level.contains_key(&id) {
                        return Some(m.core.id);
                    }
                    mount = mounts.get(&id).copied().flatten();
                }
                None
            })
            .collect()
    }

    /// `Entity.startRiding` for two mobs.
    pub(in crate::game::server_side) fn mount_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: u32,
        vehicle: u32,
    ) {
        self.try_mount_mob(lp, rider, vehicle);
    }
    /// `Entity.startRiding` for two mobs: false when a mod canceled it.
    pub fn try_mount_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: u32,
        vehicle: u32,
    ) -> bool {
        let vehicle = if lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .any(|b| b.core.id == vehicle)
        {
            super::commands::Target::Boat(vehicle)
        } else if lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .any(|c| c.core.id == vehicle)
        {
            super::commands::Target::Cart(vehicle)
        } else {
            super::commands::Target::Mob(vehicle)
        };
        self.start_riding_target(lp, super::commands::Target::Mob(rider), vehicle, true)
    }
    /// Riders sit on their vehicles (`Entity.positionRider`), mobs or boats,
    /// and let go when the vehicle dies or is gone.
    pub fn sync_riders(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if !lp.common.lv.persist.off_level.is_empty()
            || !lp.common.lv.persist.removed_vehicles.is_empty()
        {
            self.sync_retained_riders(lp);
            self.position_riders(lp);
            if !lp.common.lv.persist.removed_vehicles.is_empty()
                || lp
                    .common
                    .lv
                    .persist
                    .off_level
                    .values()
                    .any(sunrise_gameplay_common::game::entity_memory::OffLevel::is_removed)
            {
                // Keep a removed vehicle only while cancellation leaves actual
                // references to it; completed dismounts release its ownership.
                self.prune_entity_memory(lp);
            }
            return;
        }
        // Entity.baseTick.
        for m in &mut lp.common.lv.entities.mobs {
            if m.extra.boarding_cooldown > 0 {
                m.extra.boarding_cooldown -= 1;
            }
        }
        let any_mob_riding = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| m.extra.mount.is_some() || m.extra.rider.is_some());
        if !any_mob_riding {
            self.position_riders(lp);
            return;
        }
        let mut scratch = std::mem::take(&mut self.server.sync_riders_scratch);
        scratch.clear();
        scratch
            .boats
            .extend(lp.common.lv.entities.boats.iter().map(|b| b.core.id));
        scratch
            .carts
            .extend(lp.common.lv.entities.carts.iter().map(|c| c.core.id));
        scratch
            .cushions
            .extend(lp.common.lv.entities.cushions.iter().map(|c| c.id));
        scratch.tnts.extend(
            lp.common
                .lv
                .entities
                .tnts
                .iter()
                .map(|t| t.core.id)
                .filter(|&id| id != 0),
        );
        scratch.index.extend(
            lp.common
                .lv
                .entities
                .mobs
                .iter()
                .enumerate()
                .map(|(i, m)| (m.core.id, i)),
        );
        for i in 0..lp.common.lv.entities.mobs.len() {
            let Some(v) = lp.common.lv.entities.mobs[i].extra.mount else {
                continue;
            };
            // Not a text display: a server's display mounts come through
            // `remote_set_passengers`, which seats them in `position_riders`.
            let valid = !lp.common.lv.entities.mobs[i].removed
                && (scratch.boats.contains(&v)
                    || scratch.carts.contains(&v)
                    || scratch.tnts.contains(&v)
                    || scratch.cushions.contains(&v)
                    || self.seat(lp, v).is_some()
                    || scratch
                        .index
                        .get(&v)
                        .is_some_and(|&j| !lp.common.lv.entities.mobs[j].removed)
                    || self.player_vehicle(lp, v).is_some());
            if valid {
                let place = (
                    lp.common.lv.entities.mobs[i].extra.vehicle_order,
                    lp.common.lv.entities.mobs[i].core.id,
                );
                scratch
                    .riding
                    .entry(v)
                    .and_modify(|first| *first = (*first).min(place))
                    .or_insert(place);
            } else {
                let m = &mut lp.common.lv.entities.mobs[i];
                m.extra.mount = None;
                m.extra.passenger = false;
            }
        }
        for m in &mut lp.common.lv.entities.mobs {
            m.extra.rider = scratch.riding.get(&m.core.id).map(|&(_, id)| id);
        }
        scratch.clear();
        self.server.sync_riders_scratch = scratch;
        self.position_riders(lp);
    }
    pub(in crate::game::server_side) fn sync_retained_riders(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let invalid: Vec<_> = self
            .mob_objects(lp)
            .filter_map(|m| {
                if m.removed {
                    return None;
                }
                let v = m.extra.mount?;
                // Removed vehicles are retried only in the passenger's own
                // eligible entity tick, after its cancellable Pre event.
                if lp.common.lv.persist.removed_vehicles.contains_key(&v) {
                    return None;
                }
                let valid = self
                    .common
                    .mob_object(&lp.common, v)
                    .is_some_and(|m| !m.removed)
                    || self.boat_object(lp, v).is_some()
                    || self.cart_object(lp, v).is_some()
                    || lp.common.lv.entities.cushions.iter().any(|c| c.id == v)
                    || lp
                        .common
                        .lv
                        .entities
                        .tnts
                        .iter()
                        .any(|t| t.core.id == v && v != 0)
                    || self.seat(lp, v).is_some()
                    || self.player_vehicle(lp, v).is_some();
                (!valid).then_some((m.core.id, v))
            })
            .collect();
        for (id, vehicle) in invalid {
            if self
                .common
                .mob_object(&lp.common, id)
                .and_then(|m| m.extra.mount)
                != Some(vehicle)
            {
                continue;
            }
            // Dismount supplies positioning, descendant snapping and the
            // cancellable mount hook. Never overwrite its post-callback edge.
            self.dismount_mob(lp, id);
        }
        let mut first: HashMap<u32, (i64, u32)> = HashMap::new();
        for m in self.mob_objects(lp) {
            if let Some(v) = m.extra.mount {
                let place = (m.extra.vehicle_order, m.core.id);
                first
                    .entry(v)
                    .and_modify(|p| *p = (*p).min(place))
                    .or_insert(place);
            }
        }
        let ids: Vec<_> = self.mob_objects(lp).map(|m| m.core.id).collect();
        for id in ids {
            self.mob_object_mut(lp, id).unwrap().extra.rider = first.get(&id).map(|&(_, id)| id);
        }
        let blocked = self.mobs_below_off_level(lp);
        for m in &mut lp.common.lv.entities.mobs {
            if !blocked.contains(&m.core.id) && m.extra.boarding_cooldown > 0 {
                m.extra.boarding_cooldown -= 1;
            }
        }
    }

    /// The passengers of `vehicle` in `getPassengers` order on the server.
    pub(in crate::game::server_side) fn passenger_order(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<u32> {
        self.seated_passengers(lp, vehicle)
            .into_iter()
            .map(|(_, id, _)| id)
            .collect()
    }

    /// `rider`'s seat index and the passenger count on `vehicle`.
    pub(in crate::game) fn passenger_place(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> (usize, usize) {
        let order = self.passenger_order(lp, vehicle);
        let index = order.iter().position(|&id| id == rider).unwrap_or(0);
        (index, order.len().max(1))
    }

    /// Server-side `Entity.positionRider` for a general passenger, whose own vehicle attachment is zero.
    pub(in crate::game) fn server_general_passenger_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        if let Some(seat) = self.seat(lp, vehicle) {
            use sunrise_gameplay_common::game::native_hooks::rider_position::GameHooks as _;
            return Some(
                self.common
                    .general_row(&lp.common, vehicle)
                    .and_then(|row| self.rider_position_override(lp, row.type_slot, vehicle, rider))
                    .unwrap_or_else(|| seat.passenger_position(0.0)),
            );
        }
        if let Some(b) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .find(|b| b.core.id == vehicle)
        {
            let (index, count) = self.passenger_place(lp, vehicle, rider);
            return Some(b.seat(index, count, false, 0.0, false));
        }
        if let Some(c) = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .find(|c| c.core.id == vehicle)
        {
            return Some(super::minecarts::cart_general_seat(c.core.position));
        }
        if let Some(t) = lp
            .common
            .lv
            .entities
            .tnts
            .iter()
            .find(|t| t.core.id == vehicle && t.core.id != 0)
        {
            return Some(sunrise_gameplay_common::game::tnt_common::tnt_general_seat(
                t.core.position,
            ));
        }
        if let Some(v) = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .find(|m| m.core.id == vehicle && !m.removed)
        {
            let (index, count) = self.passenger_place(lp, vehicle, rider);
            let attachment = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                v, false, index, count,
            );
            return Some(riders::seat(attachment, 0.0, v.core.position, v.yaw));
        }
        let at = self.server_passenger_riding_position(lp, vehicle, None, None, &HashMap::new())?;
        Some(Vec3::new(at.x, at.y, at.z))
    }

    /// Server-side `Entity.getPassengerRidingPosition`.
    pub(in crate::game) fn server_passenger_riding_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &HashMap<u32, usize>,
    ) -> Option<glam::DVec3> {
        self.server_passenger_riding_position_inner(
            lp,
            vehicle,
            me,
            own_seat,
            index,
            &mut Vec::new(),
        )
    }

    pub(in crate::game::server_side) fn server_passenger_riding_position_inner(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &HashMap<u32, usize>,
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
        if let Some(v) = index
            .get(&vehicle)
            .map(|&j| &lp.common.lv.entities.mobs[j])
            .or_else(|| {
                lp.common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == vehicle)
            })
        {
            let attachment = if &*v.kind.id == "minecraft:player" {
                [
                    0.0,
                    player_box_top(v.extra.synced_pose, riders::scale(v)),
                    0.0,
                ]
            } else {
                riders::passenger_attachment(v)
            };
            let at = riders::seat(attachment, 0.0, v.core.position, v.yaw);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(b) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .find(|b| b.core.id == vehicle)
        {
            let count = self.boat_players(lp, vehicle).max(1) + self.boat_mobs(lp, vehicle).len();
            let at = b.seat(0, count, false, 0.0, false);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(c) = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .find(|c| c.core.id == vehicle)
        {
            let at = sunrise_gameplay_common::game::minecarts::player_cart_seat(c.core.position);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        if let Some(a) = lp
            .common
            .lv
            .entities
            .armor_stands
            .iter()
            .find(|a| a.core.id == vehicle)
        {
            let height = if a.marker {
                0.0
            } else if a.small {
                f64::from(0.9875_f32)
            } else {
                f64::from(1.975_f32)
            };
            let at = if let Some(parent) = a.vehicle {
                self.server_passenger_riding_position_inner(lp, parent, me, own_seat, index, path)?
            } else {
                glam::DVec3::new(a.core.position.x, a.core.position.y, a.core.position.z)
            };
            return Some(at + glam::DVec3::Y * height);
        }
        if let Some(seat) = self.general_seat(lp, vehicle, false) {
            let at = seat.passenger_position(0.0);
            return Some(glam::DVec3::new(at.x, at.y, at.z));
        }
        None
    }

    /// Server-side `Entity.positionRider` for every mob and stand passenger.
    pub(in crate::game) fn server_position_riders(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let blocked = self.mobs_below_off_level(lp);
        let mut riders = Riders::default();
        for (j, m) in lp.common.lv.entities.mobs.iter().enumerate() {
            if blocked.contains(&m.core.id) {
                continue;
            }
            if let Some(v) = m.extra.mount {
                riders.entry(v).or_default().push(j);
            }
        }
        let mut general_vehicles =
            std::mem::take(&mut lp.common.lv.entities.general.riders.mob_vehicles);
        general_vehicles.clear();
        if !lp.common.lv.entities.general.rows.is_empty() {
            general_vehicles.extend(
                riders
                    .keys()
                    .copied()
                    .filter(|&vehicle| self.common.general_object(&lp.common, vehicle).is_some()),
            );
        }
        lp.common.lv.entities.general.riders.mob_vehicles = general_vehicles;
        self.seat_boat_mobs(lp, &riders);
        self.common.seat_cart_mobs(&mut lp.common, &riders);
        self.common.seat_tnt_mobs(&mut lp.common, &riders);
        self.common.seat_cushion_mobs(&mut lp.common, &riders);
        self.seat_static_mobs(lp, &riders);
        let index: HashMap<u32, usize> = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .enumerate()
            .map(|(i, m)| (m.core.id, i))
            .collect();
        for _ in 0..3 {
            for i in 0..lp.common.lv.entities.mobs.len() {
                if blocked.contains(&lp.common.lv.entities.mobs[i].core.id) {
                    continue;
                }
                let Some(v) = lp.common.lv.entities.mobs[i].extra.mount else {
                    continue;
                };
                let Some(&j) = index.get(&v) else {
                    if self.common.seats_own_riders(&lp.common, v)
                        || self.general_seat(lp, v, false).is_some()
                    {
                        continue;
                    }
                    let _ = self.seat_player_passenger(lp, i, v);
                    continue;
                };
                let vehicle = &lp.common.lv.entities.mobs[j];
                let place = if sunrise_sim::mobs::camel::is_camel(vehicle.species())
                    || vehicle.species() == sunrise_sim::mobs::Species::HappyGhast
                    || vehicle.kind.passenger_attachments.len() > 1
                {
                    self.passenger_place(lp, v, lp.common.lv.entities.mobs[i].core.id)
                } else {
                    (0, 1)
                };
                let attach = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                    vehicle,
                    sunrise_sim::mobs::drops::is_animal(lp.common.lv.entities.mobs[i].species()),
                    place.0,
                    place.1,
                );
                let (pos, prev) = (vehicle.core.position, vehicle.previous);
                let (yaw, prev_yaw) = (vehicle.yaw, vehicle.previous_yaw);
                let (body, prev_body) = (vehicle.body_yaw, vehicle.previous_body_yaw);
                let rider = &lp.common.lv.entities.mobs[i];
                let controlling = riders::controls_vehicle(
                    vehicle,
                    rider,
                    vehicle.rider.is_some() || lp.common.pl.riding == Some(v),
                    self.items().entity_type_tags.has_bit(
                        rider.kind.flags.entity_tag_slot,
                        sunrise_items::items::EntityTypeTags::NON_CONTROLLING_RIDER,
                    ),
                );
                let takes_body = riders::takes_vehicle_body(vehicle, rider, controlling);
                let vehicle_width = vehicle.width();
                let vehicle_box = vehicle.bounds();
                let m = &mut lp.common.lv.entities.mobs[i];
                let offset = riders::vehicle_attachment(m, vehicle_width);
                m.seated(v, offset, vehicle_box);
                m.extra.passenger = true;
                sunrise_sim::mobs::living::teleports::set_pos(
                    m,
                    riders::seat(attach, offset, pos, yaw),
                );
                m.previous = riders::seat(attach, offset, prev, prev_yaw);
                m.core.velocity = Vec3::ZERO;
                m.fall_distance = 0.0;
                m.ground.on_ground = false;
                if takes_body {
                    m.body_yaw = body;
                    m.previous_body_yaw = prev_body;
                }
                m.extra.vehicle_body = Some((v, prev_body, body));
                m.ai.nav.stop();
            }
        }
        for i in 0..lp.common.lv.entities.armor_stands.len() {
            let Some(vehicle) = lp.common.lv.entities.armor_stands[i].vehicle else {
                continue;
            };
            let Some(at) = self.server_passenger_riding_position(lp, vehicle, None, None, &index)
            else {
                continue;
            };
            let before = index
                .get(&vehicle)
                .map(|&j| {
                    let v = &lp.common.lv.entities.mobs[j];
                    riders::seat(
                        riders::passenger_attachment(v),
                        0.0,
                        v.previous,
                        v.previous_yaw,
                    )
                })
                .unwrap_or(lp.common.lv.entities.armor_stands[i].previous);
            let at = Vec3::new(at.x, at.y, at.z);
            let stand = &mut lp.common.lv.entities.armor_stands[i];
            stand.core.position = at;
            stand.previous = before;
            stand.core.velocity = Vec3::ZERO;
        }
    }

    /// `SkeletonHorse.customServerAiStep` and `SkeletonTrapGoal`: a trap
    /// horse is a trap for fifteen minutes; a player within ten blocks springs
    /// it.
    pub(in crate::game::server_side) fn tick_skeleton_traps(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        // `Level.hasNearbyAlivePlayer`: alive, not a spectator, in the level.
        let mut players = self.server.level_players_scratch.take();
        self.fill_level_players(lp, &mut players);
        players.retain(|p| p.alive && !p.spectator);
        let mut sprung = Vec::new();
        let blocked = self.mobs_below_off_level(lp);
        for m in &mut lp.common.lv.entities.mobs {
            if blocked.contains(&m.core.id) {
                continue;
            }
            if m.species() != Species::SkeletonHorse || !m.extra.trap || !m.alive() {
                continue;
            }
            if !m.persistent {
                m.extra.trap_time += 1;
                if m.extra.trap_time > TRAP_LIFETIME {
                    m.removed = true;
                    continue;
                }
            }
            if players
                .iter()
                .any(|p| m.distance_sqr(p.position) < TRAP_RANGE * TRAP_RANGE)
            {
                sprung.push(m.core.id);
            }
        }
        players.clear();
        self.server.level_players_scratch.set(players);
        for id in sprung {
            self.spring_skeleton_trap(lp, id);
        }
    }
    pub fn spring_skeleton_trap(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        let Some(horse) = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|m| m.core.id == id)
        else {
            return;
        };
        horse.extra.trap = false;
        horse.extra.tame = true;
        horse.extra.age = 0;
        let at = [
            horse.core.position.x,
            horse.core.position.y,
            horse.core.position.z,
        ];
        self.spawn_bolt(lp, at, true);
        let Some(skeleton) = self.trap_skeleton(lp, at) else {
            return;
        };
        self.mount_mob(lp, skeleton, id);
        for _ in 0..3 {
            let Some(other) = self.spawn_mob(
                lp,
                "minecraft:skeleton_horse",
                at,
                true,
                sunrise_gameplay_common::game::creatures::SpawnSite::Finalizing(
                    sunrise_sim::mobs::spawn_rules::Reason::Triggered,
                ),
            ) else {
                continue;
            };
            if let Some(h) = lp
                .common
                .lv
                .entities
                .mobs
                .iter_mut()
                .find(|m| m.core.id == other)
            {
                h.invulnerable_time = TRAP_INVULNERABLE;
                h.extra.tame = true;
                h.extra.age = 0;
            }
            if let Some(rider) = self.trap_skeleton(lp, at) {
                self.mount_mob(lp, rider, other);
                let Some(horse) = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter_mut()
                    .find(|m| m.core.id == id)
                else {
                    continue;
                };
                let (dx, dz) = trap_horse_scatter(&mut horse.random);
                if let Some(h) = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter_mut()
                    .find(|m| m.core.id == other)
                {
                    h.core.velocity = Vec3::new(
                        h.core.velocity.x + dx,
                        h.core.velocity.y,
                        h.core.velocity.z + dz,
                    );
                }
            }
        }
    }
    /// `SkeletonTrapGoal.createSkeleton`: an iron helmet unless it already
    /// has a helm.
    pub(in crate::game::server_side) fn trap_skeleton(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
    ) -> Option<u32> {
        let id = self.spawn_mob(
            lp,
            "minecraft:skeleton",
            at,
            true,
            sunrise_gameplay_common::game::creatures::SpawnSite::Finalizing(
                sunrise_sim::mobs::spawn_rules::Reason::Triggered,
            ),
        )?;
        let m = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|m| m.core.id == id)?;
        m.invulnerable = TRAP_INVULNERABLE;
        if m.extra.head_id().is_none() {
            m.extra.set_slot_id(
                sunrise_items::equipment::HEAD,
                Some("minecraft:iron_helmet".into()),
            );
        }
        let special = self.common.local_difficulty(&lp.common, at).special();
        // `SkeletonTrapGoal.enchant`: clear existing enchantments on the weapon
        // and the helmet, then apply `mob_spawn_equipment`, always.
        for slot in [
            sunrise_sim::mobs::finalize::MAINHAND,
            sunrise_sim::mobs::finalize::HEAD,
        ] {
            if let Some(m) = lp
                .common
                .lv
                .entities
                .mobs
                .iter_mut()
                .find(|m| m.core.id == id)
            {
                sunrise_sim::mobs::finalize::set_slot_enchantments(m, slot, Vec::new());
            }
            self.enchant_item(lp, id, slot, special);
        }
        Some(id)
    }
}

#[cfg(test)]
pub(in crate::game) mod player_seat_tests {
    #[test]
    fn another_players_passengers_sit_on_its_box_for_its_pose() {
        // Player.POSES heights as floats widened to doubles: standing 1.8, crouching 1.5,
        // swimming 0.6.
        assert_eq!(super::player_box_top(0, 1.0), 1.7999999523162842);
        assert_eq!(super::player_box_top(5, 1.0), 1.5);
        assert_eq!(super::player_box_top(3, 1.0), 0.6000000238418579);
        assert_eq!(super::player_box_top(1, 1.0), 0.6000000238418579, "gliding");
        assert_eq!(super::player_box_top(4, 1.0), 0.6000000238418579, "riptide");
        assert_eq!(
            super::player_box_top(2, 1.0),
            0.20000000298023224,
            "sleeping"
        );
        assert_eq!(
            super::player_box_top(12, 1.0),
            1.7999999523162842,
            "a pose with no box stands"
        );
        assert_eq!(super::player_box_top(5, 2.0), 3.0, "scaled with the player");
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod nested_vehicle_discard_tests {
    pub fn set_vehicle_test_attachment(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        key: &mod_api::AttachmentKey<i32>,
    ) {
        use sunrise_gameplay_common::game::SideGame as _;
        // The real store path binds the resident owner's registration. Rebinding
        // it manually would replace that lifetime before removal is exercised.
        key.set(&mut game.at(lp), mod_api::Holder::Entity(71), 37)
            .unwrap();
    }
}

#[cfg(test)]
pub(in crate::game) mod trap_scatter_tests {
    use super::*;
    #[test]
    fn trap_horse_scatter_draws_two_triangles_from_original_horse_random() {
        let mut horse_random = LegacyRandom::new(0x5DEECE66D);
        let mut expected = horse_random.clone();
        for _ in 0..3 {
            let (dx, dz) = trap_horse_scatter(&mut horse_random);
            assert_eq!(dx, expected.triangle(0.0, 1.1485));
            assert_eq!(dz, expected.triangle(0.0, 1.1485));
        }
        assert_eq!(horse_random.next_long(), expected.next_long());
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::passengers_common::PassengersCommonGameExt1 as _;
