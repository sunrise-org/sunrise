//! Mobs riding mobs: the seat positions read off the level's riding graph, and the skeleton horse trap.
use super::ride_transitions::RideCause;
use crate::game::ServerGame;
use sunrise_core::{
    geometry::Vec3,
    random::{LegacyRandom, RandomSource},
};
use sunrise_gameplay_common::game::passengers_common::player_box_top;
use sunrise_gameplay_common::game::seats_common::Seat;
use sunrise_sim::mobs::Species;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ServerOccupant;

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
        self.mount_with_cause(lp, rider, vehicle, RideCause::MobGoal)
    }

    /// A forced ride between two entities of this level, raised for `cause`.
    pub(in crate::game) fn mount_with_cause(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: u32,
        vehicle: u32,
        cause: RideCause,
    ) -> bool {
        let (Some(rider), Some(vehicle)) = (
            self.mint_wire_actor(lp, rider),
            self.mint_wire_actor(lp, vehicle),
        ) else {
            return false;
        };
        self.start_riding_actor(lp, rider, vehicle, true, cause)
            .is_ok()
    }

    /// The passengers of `vehicle` in `getPassengers` order on the server.
    pub(in crate::game::server_side) fn passenger_order(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<u32> {
        let Some(v) = self.level_occupant(lp, vehicle) else {
            return Vec::new();
        };
        lp.common
            .lv
            .store
            .riding()
            .passengers_of(v)
            .iter()
            .filter_map(|&rider| self.occupant_wire(lp, rider))
            .collect()
    }

    /// `rider`'s seat index and the passenger count on `vehicle`.
    #[allow(dead_code)]
    pub(in crate::game) fn passenger_place(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> (usize, usize) {
        let (Some(v), Some(r)) = (
            self.level_occupant(lp, vehicle),
            self.level_occupant(lp, rider),
        ) else {
            return (0, 1);
        };
        let riding = lp.common.lv.store.riding();
        let index = riding.seat_of(r).map_or(0, usize::from);
        (index, riding.seat_count(v).max(1))
    }

    /// Server-side `Entity.positionRider` for a general passenger, with the vehicle type's mod override first.
    pub(in crate::game) fn server_general_passenger_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        use sunrise_gameplay_common::game::native_hooks::rider_position::GameHooks as _;
        let vehicle_at = self.level_occupant(lp, vehicle)?;
        let rider_at = self.level_occupant(lp, rider)?;
        if let ServerOccupant::Entity(key) = vehicle_at
            && let Some(base) = lp.common.lv.store.view().base(key)
            && let Some(at) =
                self.rider_position_override(lp, u32::from(&base.kind) as usize, vehicle, rider)
        {
            return Some(at);
        }
        let at = self.server_passenger_riding_position(lp, vehicle_at, rider_at)?;
        Some(Vec3::new(at.x, at.y, at.z))
    }

    /// Server-side `Entity.getPassengerRidingPosition` of `rider` on `vehicle`, read from the admitted store.
    pub(in crate::game) fn server_passenger_riding_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: ServerOccupant,
        rider: ServerOccupant,
    ) -> Option<glam::DVec3> {
        let view = lp.common.lv.store.view();
        if view.riding().vehicle_of(rider) != Some(vehicle) {
            return None;
        }
        let seat = match vehicle {
            ServerOccupant::Entity(key) => {
                let base = view.base(key).filter(|b| !b.is_removed())?;
                Seat::general(u32::from(&base.kind) as usize, base.position(), base.yaw)
            }
            ServerOccupant::Player(body) => {
                let player = view.player_body(body)?;
                let top = player_box_top(0, 1.0);
                Seat {
                    position: player.position(),
                    height: top,
                    width: 0.6,
                    attachment: [0.0, top, 0.0],
                    yaw: player.yaw(),
                }
            }
        };
        let at = if rider.player().is_some() {
            seat.player_seat()
        } else {
            seat.passenger_position(0.0)
        };
        Some(glam::DVec3::new(at.x, at.y, at.z))
    }

    /// Server-side `Entity.positionRider` for the entities riding `vehicle`, in seat order; run in the vehicle's own turn.
    pub fn server_position_riders(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: ServerOccupant,
    ) {
        if !lp.common.lv.store.riding().has_passengers(vehicle) {
            return;
        }
        let placements: Vec<(ServerOccupant, Vec3)> = lp
            .common
            .lv
            .store
            .riding()
            .passengers_of(vehicle)
            .iter()
            .copied()
            .filter(|rider| rider.player().is_none())
            .filter_map(|rider| {
                let at = self.server_passenger_riding_position(lp, vehicle, rider)?;
                Some((rider, Vec3::new(at.x, at.y, at.z)))
            })
            .collect();
        self.place_riders(lp, &placements);
    }

    /// Writes each seated entity's position and clears its motion through one store edit.
    pub(in crate::game) fn place_riders(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        placements: &[(ServerOccupant, Vec3)],
    ) {
        if placements.is_empty() {
            return;
        }
        let Some(pin) = self.pin_level(lp.common.lv.store.instance()) else {
            return;
        };
        let mut edit = lp
            .common
            .lv
            .store
            .edit_server_direct(self.server.levels.0.directory_mut(), pin);
        for &(rider, at) in placements {
            let _ = edit.set_position(rider, at);
            if let ServerOccupant::Entity(key) = rider
                && let Some((mut actor, _)) = edit.turn_view(key)
            {
                actor.set_velocity(Vec3::ZERO);
                actor.set_fall_distance(0.0);
                actor.set_on_ground(false);
            }
        }
    }

    /// `SkeletonHorse.customServerAiStep` and `SkeletonTrapGoal`: a trap horse lasts fifteen minutes and a player within ten blocks springs it.
    pub(in crate::game::server_side) fn tick_skeleton_traps(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        // `Level.hasNearbyAlivePlayer`: alive, not a spectator, in the level.
        let mut players = self.server.level_players_scratch.take();
        self.fill_level_players(lp, &mut players);
        players.retain(|p| p.alive && !p.spectator);
        let mut sprung = Vec::new();
        for (key, m) in lp.common.lv.bodies.mobs.iter_mut() {
            let Some(base) = lp.common.lv.store.base(key) else {
                continue;
            };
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
                .any(|p| m.distance_sqr(base, p.position) < TRAP_RANGE * TRAP_RANGE)
            {
                sprung.push(base.id.get());
            }
        }
        players.clear();
        self.server.level_players_scratch.set(players);
        for id in sprung {
            self.spring_skeleton_trap(lp, id);
        }
    }

    /// The entity key of the mob with wire id `id` in this turn's level.
    fn mob_entity_key(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<EntityKey> {
        self.level_occupant(lp, id)?.entity_key()
    }

    pub fn spring_skeleton_trap(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        let Some(key) = self.mob_entity_key(lp, id) else {
            return;
        };
        let Some(horse) = lp.common.lv.bodies.mobs.get_mut(key) else {
            return;
        };
        horse.extra.trap = false;
        horse.extra.tame = true;
        horse.extra.age = 0;
        let Some(base) = lp.common.lv.store.base(key) else {
            return;
        };
        let position = base.position();
        let at = [position.x, position.y, position.z];
        self.spawn_bolt(lp, at, true);
        let Some(skeleton) = self.trap_skeleton(lp, at) else {
            return;
        };
        self.mount_with_cause(lp, skeleton, id, RideCause::Trap);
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
            if let Some(other_key) = self.mob_entity_key(lp, other)
                && let Some(h) = lp.common.lv.bodies.mobs.get_mut(other_key)
            {
                h.invulnerable_time = TRAP_INVULNERABLE;
                h.extra.tame = true;
                h.extra.age = 0;
            }
            if let Some(rider) = self.trap_skeleton(lp, at) {
                self.mount_with_cause(lp, rider, other, RideCause::Trap);
                let Some(horse_key) = self.mob_entity_key(lp, id) else {
                    continue;
                };
                let Some(horse) = lp.common.lv.bodies.mobs.get_mut(horse_key) else {
                    continue;
                };
                let (dx, dz) = trap_horse_scatter(&mut horse.random);
                if let Some(other_key) = self.mob_entity_key(lp, other)
                    && let Some(v) = lp.common.lv.store.base(other_key).map(|b| b.velocity)
                    && let Some(pin) = self.pin_level(lp.common.lv.store.instance())
                {
                    let mut edit = lp
                        .common
                        .lv
                        .store
                        .edit_server_direct(self.server.levels.0.directory_mut(), pin);
                    if let Some((mut actor, _)) = edit.turn_view(other_key) {
                        actor.set_velocity(Vec3::new(v.x + dx, v.y, v.z + dz));
                    }
                }
            }
        }
    }

    /// `SkeletonTrapGoal.createSkeleton`: an iron helmet unless it already has a helm.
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
        let key = self.mob_entity_key(lp, id)?;
        let m = lp.common.lv.bodies.mobs.get_mut(key)?;
        m.invulnerable = TRAP_INVULNERABLE;
        if m.extra.head_id().is_none() {
            m.extra.set_slot_id(
                sunrise_items::equipment::HEAD,
                Some("minecraft:iron_helmet".into()),
            );
        }
        let special = self.common.local_difficulty(&lp.common, at).special();
        // `SkeletonTrapGoal.enchant`: clear existing enchantments on the weapon and the helmet, then apply `mob_spawn_equipment`, always.
        for slot in [
            sunrise_sim::mobs::finalize::MAINHAND,
            sunrise_sim::mobs::finalize::HEAD,
        ] {
            if let Some(key) = self.mob_entity_key(lp, id)
                && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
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
    // Player.POSES heights as floats widened to doubles: standing 1.8, crouching 1.5, swimming 0.6.
    #[test]
    fn another_players_passengers_sit_on_its_box_for_its_pose() {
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
        // The real store path binds the resident owner's registration; rebinding it manually would replace that lifetime before removal is exercised.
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
