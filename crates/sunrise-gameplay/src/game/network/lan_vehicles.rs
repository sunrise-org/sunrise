//! Boats and minecarts for a server's players: LAN guests, players on a
//! dedicated server, and single player's window on its server thread.
//!
//! A player aims at a vehicle, item frame, armor stand or painting as at a
//! mob (`ServerGamePacketListenerImpl.handleInteract`), and the game's own
//! code for it runs as that player (`AbstractBoat.interact` seats it,
//! `VehicleEntity.hurtServer` breaks the vehicle). A boat is driven by its
//! rider's client (`handleMoveVehicle`, `handlePaddleBoat`); a minecart moves
//! here with the rider's input (`ServerPlayer.getLastClientMoveIntent`).
//! Sneaking gets out (`Player.rideTick`: `wantsToStopRiding`), and the client
//! is teleported where the player lands (`ServerPlayer.dismountTo`).
use super::lan_crafting::NO_RECORD;
use super::{Dim, Keys, lan::LanHost};
use crate::game::server_side::players::{ServerPlayers, ServerPlayersRef};
use sunrise_core::geometry::{Axis, Vec3};
use sunrise_gameplay_common::game::minecarts::player_cart_seat;
use sunrise_level::collisions::SceneCollisions;
use sunrise_protocol::{
    packets::play::{self, Clientbound as C},
    text::translatable,
};
use sunrise_sim::lan::PlayerBodies;
use sunrise_sim::lan::hub::no_blocks_in;
use sunrise_sim::mobs::equine;
use sunrise_world::entity_move::MoverType;

/// `PlayerInput` flags, as the server player's client last sent them.
pub fn input_keys(flags: u8) -> Keys {
    Keys {
        forward: flags & 1 != 0,
        backward: flags & 2 != 0,
        left: flags & 4 != 0,
        right: flags & 8 != 0,
        jump: flags & 16 != 0,
        shift: flags & 32 != 0,
        sprint: flags & 64 != 0,
        ..Keys::default()
    }
}

/// A boat or minecart a server player rode, followed for
/// `native_vehicle_moved`.
pub(in crate::game) struct WatchedVehicle {
    pub(in crate::game) id: u32,
    pub(in crate::game) dim: Dim,
    /// The server player it carries now.
    pub(in crate::game) rider: Option<u128>,
    /// Where the hook last heard of it.
    pub(in crate::game) at: [f64; 3],
    /// Ticks it has stood still.
    pub(in crate::game) still: u32,
}

impl crate::game::ServerGame<'_> {
    /// Where the boat or minecart `id` of this level is.
    pub(in crate::game::server_side) fn watched_vehicle_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<[f64; 3]> {
        let at = |v: Vec3| [v.x, v.y, v.z];
        lp.common
            .lv
            .entities
            .boats
            .iter()
            .find(|b| b.core.id == id)
            .map(|b| at(b.core.position))
            .or_else(|| {
                lp.common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .find(|c| c.core.id == id)
                    .map(|c| at(c.core.position))
            })
    }

    /// `VehicleMoveEvent` for the boats and minecarts server players ride
    /// (and left less than ten seconds ago): once a tick, after they moved.
    pub(in crate::game::server_side) fn tick_vehicle_watch(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let riders: Vec<(u32, u32, u128)> = self.server.lan.as_ref().map_or_else(Vec::new, |h| {
            h.hub
                .guests
                .iter()
                .filter_map(|g| Some((players.body_view(g.player)?.vehicle?, g.conn, g.uuid)))
                .collect()
        });
        if riders.is_empty() && self.server.watched_vehicles.is_empty() {
            return;
        }
        let dim = lp.common.lv.dim();
        for &(id, _, uuid) in &riders {
            let Some(at) = self.watched_vehicle_position(lp, id) else {
                continue;
            };
            match self.server.watched_vehicles.iter_mut().find(|w| w.id == id) {
                Some(w) => (w.dim, w.rider) = (dim, Some(uuid)),
                None => self.server.watched_vehicles.push(WatchedVehicle {
                    id,
                    dim,
                    rider: Some(uuid),
                    at,
                    still: 0,
                }),
            }
        }
        let mut kept = Vec::new();
        // (rider's connection and UUID, vehicle type, from, to)
        let mut moved = Vec::new();
        for mut w in std::mem::take(&mut self.server.watched_vehicles) {
            // Another level's vehicle is told of on that level's tick.
            if w.dim != dim {
                kept.push(w);
                continue;
            }
            // Broken, or gone from this level.
            let Some(now) = self.watched_vehicle_position(lp, w.id) else {
                continue;
            };
            let rider = riders.iter().find(|r| r.0 == w.id);
            w.rider = rider.map(|r| r.2);
            if now != w.at {
                let from = std::mem::replace(&mut w.at, now);
                w.still = 0;
                let kind = self.target_type(
                    lp,
                    self.level_entity(lp, w.id as i32)
                        .unwrap_or(super::commands::Target::Boat(w.id)),
                );
                moved.push((rider.map(|r| (r.1, r.2)), kind, from, now));
            } else {
                w.still += 1;
                if w.rider.is_none() && w.still > 200 {
                    continue;
                }
            }
            kept.push(w);
        }
        self.server.watched_vehicles = kept;
        // The rider's state is swapped in for the call, so the helpers reach
        // them; a vehicle nobody rides is told of with nobody swapped in.
        for (rider, kind, from, to) in moved {
            let Some((conn, uuid)) = rider else {
                self.native_vehicle_moved(lp, None, &kind, from, to);
                continue;
            };
            let hook = |game: &mut Self, lp: &mut crate::game::server_side::ServerTurn| {
                game.native_vehicle_moved(lp, Some(uuid), &kind, from, to)
            };
            if self.server.players.actor_conn() == Some(conn) {
                hook(self, lp);
            } else {
                self.as_player(lp, conn, hook);
            }
        }
    }

    /// The vehicles the server's players ride: they move with their riders,
    /// not in `tick_boats` and `tick_carts`.
    pub(in crate::game) fn guest_vehicles(&self, players: &impl PlayerBodies) -> Vec<u32> {
        self.server.lan.as_ref().map_or_else(Vec::new, |h| {
            h.hub
                .guests
                .iter()
                .filter_map(|g| players.body_view(g.player)?.vehicle)
                .collect()
        })
    }

    /// Seats guest `gi`'s body at `at`, keeping the place it left as its previous position.
    fn seat_guest_body(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        gi: usize,
        at: [f64; 3],
        off_ground: bool,
    ) {
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let key = host.hub.guests[gi].player;
        let mut players =
            ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl);
        let mut body = players.body_parts(key).expect(NO_RECORD);
        body.presence.previous_position = body.body.view().position();
        body.body.set_position(at);
        if off_ground {
            body.body.set_on_ground(false);
        }
    }

    /// Whether a server player other than the one acting rides `vehicle`.
    pub(in crate::game) fn ridden_by_guest(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> bool {
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        self.server.lan.as_ref().is_some_and(|h| {
            h.hub.guests.iter().any(|g| {
                Some(g.conn) != self.server.players.actor_conn()
                    && players
                        .body_view(g.player)
                        .is_some_and(|b| b.vehicle == Some(vehicle))
            })
        })
    }

    /// `Player.rideTick` for a server player, before its moves this tick:
    /// it stays in its seat, steers its minecart, or gets out.
    pub fn guest_vehicle_tick(&mut self, lp: &mut crate::game::server_side::ServerTurn, conn: u32) {
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let Some(gi) = host.hub.guests.connection_index(conn) else {
            return;
        };
        let g = &host.hub.guests[gi];
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let state = players.body_view(g.player).expect(NO_RECORD);
        let Some(vehicle) = state
            .vehicle
            .filter(|_| host.hub.here(lp.lv.hub_level(), g))
        else {
            return;
        };
        if lp.common.lv.persist.removed_vehicles.contains_key(&vehicle) {
            // A canceled destruction dismount still owns the removed object.
            // Retry in the player's tick, not by silently dropping the edge.
            self.as_player(lp, conn, |game, lp| game.stop_riding(lp));
            return;
        }
        let (keys, dead) = (
            input_keys(g.input),
            state.death.dead || state.body.health() <= 0.0,
        );
        let boat = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .position(|b| b.core.id == vehicle);
        let cart = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .any(|c| c.core.id == vehicle);
        let mount = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| m.core.id == vehicle);
        let cushion = lp
            .common
            .lv
            .entities
            .cushions
            .iter()
            .any(|c| c.id == vehicle);
        let seat = self.seat(lp, vehicle).is_some();
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        // The vehicle is gone (broken, in another level) or the rider died:
        // its client drops it with the entity or the death screen.
        if dead || (boat.is_none() && !cart && !mount && !cushion && !seat) {
            let key = host.hub.guests[gi].player;
            let mut players =
                ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl);
            let mut body = players.body_parts(key).expect(NO_RECORD);
            host.hub.guests.update(gi, |g| g.stop_riding(&mut body));
            return;
        }
        let mut ejected = false;
        if let Some(i) = boat {
            // `Entity.ejectPassengers`: every player in the boat must see
            // the request; the common boat tick clears it once nobody rides.
            ejected = lp.common.lv.entities.boats[i].eject_riders;
        }
        // Getting out goes through the put-back at the end of `guest_turn`, which tells the client and
        // teleports it (ServerPlayer.dismountTo).
        let seat = self.as_player(lp, conn, |game, lp| {
            // A cushion does not move: the rider sits on it until it sneaks
            // (`Cushion.removePassenger` plays the get-up sound).
            if lp
                .common
                .lv
                .entities
                .cushions
                .iter()
                .any(|c| Some(c.id) == lp.common.pl.riding)
            {
                if keys.shift {
                    game.tick_cushion_riding(lp, keys);
                    return None;
                }
                let c = lp
                    .common
                    .lv
                    .entities
                    .cushions
                    .iter()
                    .find(|c| Some(c.id) == lp.common.pl.riding)?;
                let p = c.seat();
                return Some([p.x, p.y, p.z]);
            }
            // An armor stand, a display, a marker...: the rider keeps its seat as the vehicle is
            // moved (/tp, a mod) until it sneaks.
            if lp
                .common
                .pl
                .riding
                .is_some_and(|id| game.seat(lp, id).is_some())
            {
                let p = game.tick_seat_riding(lp, keys)?;
                return Some([p.x, p.y, p.z]);
            }
            if let Some(i) = lp
                .common
                .lv
                .entities
                .boats
                .iter()
                .position(|b| Some(b.core.id) == lp.common.pl.riding)
            {
                if keys.shift || ejected {
                    game.dismount(lp, i);
                    return None;
                }
                let p = game.position_boat_player(lp, i);
                // AbstractBoat.positionRider's clampRotation sets the raw body yaw.
                if let Some(player) = lp.common.pl.player.as_mut() {
                    player.body_yaw = lp.common.lv.entities.boats[i].yaw;
                }
                return Some([p.x, p.y, p.z]);
            }
            // The minecart moves with the rider's input, and lets it out when
            // it sneaks or the cart breaks. An animal takes the rider's input
            // for its own tick (`travelRidden`), or lets it off.
            if !game.tick_cart_riding(lp, keys) && game.tick_mount_riding(lp, keys) {
                lp.common.pl.riding?;
                game.position_rider(lp);
            }
            lp.common.pl.riding?;
            let p = lp.common.pl.player.as_ref()?.position;
            Some([p.x, p.y, p.z])
        });
        if let Some(Some(at)) = seat {
            self.seat_guest_body(lp, gi, at, false);
        }
    }

    /// ServerGamePacketListenerImpl.tickPlayer records the vehicle's last good
    /// position after doTick, so movement by the server is not held against the
    /// rider's next packet.
    pub(in crate::game::server_side) fn guest_vehicle_movement_baseline(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let Some(gi) = host.hub.guests.connection_index(conn) else {
            return;
        };
        let guest = &host.hub.guests[gi];
        let riding = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl)
            .body_view(guest.player)
            .expect(NO_RECORD)
            .vehicle;
        let Some(vehicle) = riding.filter(|_| host.hub.here(lp.lv.hub_level(), guest)) else {
            return;
        };
        let at = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .find(|b| b.core.id == vehicle)
            .map(|b| b.core.position)
            .or_else(|| {
                lp.common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == vehicle && equine::moved_by_client(m))
                    .map(|m| m.core.position)
            });
        if let Some(p) = at {
            host.hub
                .guests
                .update(gi, |g| g.vehicle_good = Some([p.x, p.y, p.z]));
        }
    }

    /// After an interaction: a player that got into a vehicle sits in it,
    /// and its last good vehicle position is where the vehicle is.
    pub fn guest_boarded(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        before: Option<u32>,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let Some(gi) = host.hub.guests.iter().position(|g| g.conn == conn) else {
            return;
        };
        let Some(vehicle) = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl)
            .body_view(host.hub.guests[gi].player)
            .expect(NO_RECORD)
            .vehicle
        else {
            return;
        };
        if before == Some(vehicle) {
            return;
        }
        let rider = host.hub.guests[gi].entity_id as u32;
        let at = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .position(|b| b.core.id == vehicle)
            .map(|i| {
                (
                    lp.common.lv.entities.boats[i].core.position,
                    self.server_boat_seat_of(lp, i, rider),
                )
            })
            .or_else(|| {
                lp.common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .find(|c| c.core.id == vehicle)
                    .map(|c| (c.core.position, player_cart_seat(c.core.position)))
            })
            .or_else(|| {
                lp.common
                    .lv
                    .entities
                    .cushions
                    .iter()
                    .find(|c| c.id == vehicle)
                    .map(|c| (c.position, c.seat()))
            })
            .or_else(|| {
                self.seat(lp, vehicle)
                    .map(|s| (s.position, s.player_seat()))
            });
        if let Some((p, seat)) = at {
            let Some(host) = self.server.lan.as_mut() else {
                return;
            };
            host.hub
                .guests
                .update(gi, |g| g.vehicle_good = Some([p.x, p.y, p.z]));
            self.seat_guest_body(lp, gi, [seat.x, seat.y, seat.z], true);
            return;
        }
        // An animal: the rider sits where `positionRider` puts it.
        let seat = self.as_player(lp, conn, |game, lp| {
            game.position_rider(lp);
            lp.common
                .pl
                .player
                .as_ref()
                .map(|p| [p.position.x, p.position.y, p.position.z])
        });
        if let Some(Some(at)) = seat {
            self.seat_guest_body(lp, gi, at, true);
        }
    }

    /// `ServerGamePacketListenerImpl.handleMoveVehicle`: the boat or the
    /// saddled horse its rider drives goes where the client says, unless it
    /// moved too quickly or wrongly; then it stays, and the client is told
    /// where it is.
    pub fn guest_move_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        p: &play::MoveVehicleRequest,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let Some(gi) = host.hub.guests.iter().position(|g| g.conn == conn) else {
            return;
        };
        let [x, y, z] = p.position;
        if !x.is_finite()
            || !y.is_finite()
            || !z.is_finite()
            || !p.yaw.is_finite()
            || !p.pitch.is_finite()
        {
            host.hub.kick(
                conn,
                translatable("multiplayer.disconnect.invalid_vehicle_movement", &[]),
            );
            return;
        }
        // Unlike MovePlayer, this checks for a resend even before the client has loaded,
        // and does not apply the packet's rotation while awaiting the teleport.
        let mut players =
            ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl);
        if host.hub.update_awaiting_teleport(gi, &mut players) {
            return;
        }
        let state = players
            .body_view(host.hub.guests[gi].player)
            .expect(NO_RECORD);
        if !host.hub.guests[gi].client_loaded(state) {
            return;
        }
        let g = &host.hub.guests[gi];
        let owner = host.hub.singleplayer_owner == Some(g.uuid);
        let allow_flight = host.hub.config.allow_flight;
        let (vehicle, good) = (state.vehicle, g.vehicle_good);
        // Only the vehicle's controlling passenger moves it: the move of a
        // player in a boat's second seat is ignored (#11541).
        if vehicle.is_some_and(|v| !self.guest_controls_vehicle(lp, conn, v)) {
            return;
        }
        let back = |host: &mut LanHost, position: Vec3, yaw: f32| {
            let packet = play::MoveVehicle {
                position: [position.x, position.y, position.z],
                yaw,
                pitch: 0.0,
            };
            host.hub.send_to(conn, &C::MoveVehicle(packet));
        };
        // Only a boat, and a horse its rider's client moves, are driven by
        // their rider (getControllingPassenger); a minecart that is elsewhere
        // on the client is put back.
        let boat = vehicle.and_then(|v| {
            lp.common
                .lv
                .entities
                .boats
                .iter()
                .position(|b| b.core.id == v)
        });
        let mount = vehicle.and_then(|v| {
            lp.common
                .lv
                .entities
                .mobs
                .iter()
                .position(|m| m.core.id == v && equine::moved_by_client(m))
        });
        // The vehicle's id, kind, position, rotation, motion, box, step height
        // and ground.
        let (id, old, yaw, velocity, bounds, step, on_ground) = if let Some(i) = boat {
            let b = &lp.common.lv.entities.boats[i];
            (
                b.core.id,
                b.core.position,
                b.yaw,
                b.core.velocity,
                b.bounds(),
                0.0,
                b.ground.on_ground,
            )
        } else if let Some(i) = mount {
            let m = &lp.common.lv.entities.mobs[i];
            let step = m.kind.step_height as f32;
            (
                m.core.id,
                m.core.position,
                m.yaw,
                m.core.velocity,
                m.bounds(),
                step,
                m.ground.on_ground,
            )
        } else {
            if let Some(c) =
                vehicle.and_then(|v| lp.common.lv.entities.carts.iter().find(|c| c.core.id == v))
                && c.core.position.distance_squared(Vec3::new(x, y, z)) > 1.0
            {
                back(self.server.lan.as_mut().unwrap(), c.core.position, c.yaw);
            }
            return;
        };
        let good = good.map_or(old, |g| Vec3::new(g[0], g[1], g[2]));
        let target = Vec3::new(
            x.clamp(-3.0E7, 3.0E7),
            y.clamp(-2.0E7, 2.0E7),
            z.clamp(-3.0E7, 3.0E7),
        );
        // Moved too quickly: more than 10 blocks past its own motion.
        let moved = target.distance_squared(old) - velocity.length_squared();
        if moved > 100.0 && !owner {
            log::warn!("vehicle {id} moved too quickly! {moved}");
            back(self.server.lan.as_mut().unwrap(), old, yaw);
            return;
        }
        // A living mount on a climbable has no fall, before its move: a move
        // put back below keeps that.
        if let Some(i) = mount
            && lp.common.lv.entities.mobs[i].on_climbable(
                &crate::game::server_side::ServerAtRef {
                    g: &*self,
                    lp: &*lp,
                }
                .mob_world_base(&[]),
            )
        {
            lp.common.lv.entities.mobs[i].fall_distance = 0.0;
        }
        // vehicle.move(PLAYER, target - lastGood) with the vehicle's
        // collisions: where it can't follow the client (a quarter block off,
        // the height aside), it moved wrongly. A Player-cause move through
        // the move gate (#2414); PR 1a records the movement unchanged.
        let mut scene = SceneCollisions {
            world: &lp.common.lv.world,
            binding: self.common.collision,
            subject: None,
        };
        let wanted = target.subtract(good);
        // The vehicle's type name only if a listener asks for it (#2414: no
        // string on a move nobody listens to).
        let kind = || match (boat, mount) {
            (Some(i), _) => std::borrow::Cow::Owned(lp.common.lv.entities.boats[i].entity_type()),
            (None, Some(i)) => std::borrow::Cow::Borrowed(&*lp.common.lv.entities.mobs[i].kind.id),
            // Unreachable: the vehicle was a boat or a mount, or it returned.
            (None, None) => std::borrow::Cow::Borrowed(""),
        };
        let mut gate = sunrise_sim::move_gate::armed_with_controlled(
            &self.common.loop_context,
            id,
            kind,
            MoverType::Player,
            wanted,
            true,
        );
        let wanted = gate.delta();
        // A listener's decision that is not the request (#2414, ruling 5):
        // the driver is put back whatever the distance - the flag comes from
        // the gate, not from the numbers.
        let overridden = gate.overridden();
        let resolved = sunrise_sim::move_gate::scene_resolve(
            &mut gate, &mut scene, bounds, wanted, step, on_ground,
        )
        .unwrap_or(wanted);
        let reached = old.add_vector(resolved);
        let wrongly =
            overridden || (target.x - reached.x).powi(2) + (target.z - reached.z).powi(2) > 0.0625;
        let free_before = scene.unobstructed(bounds).unwrap_or(true);
        // isEntityCollidingWithAnythingNew: a box that was free is not there.
        let moved_box = bounds.move_by(target.subtract(old));
        let free_after = scene
            .unobstructed(moved_box.deflate(Vec3::new(1.0E-5, 1.0E-5, 1.0E-5)))
            .unwrap_or(true);
        // Entity.move in `vehicle.move`, before the checks: a long move through
        // water or a reset block resets the fall, which a move put back keeps
        // (`absSnapTo` restores only the position).
        if let Some(i) = mount {
            lp.common.lv.entities.mobs[i].fall_distance = self.common.vehicle_fall_reset(
                &lp.common,
                lp.common.lv.entities.mobs[i].fall_distance,
                old,
                resolved,
            );
        } else if let Some(i) = boat {
            let reset = self.common.vehicle_fall_reset(
                &lp.common,
                lp.common.lv.entities.boats[i].fall_distance,
                old,
                resolved,
            );
            lp.common
                .lv
                .entities
                .boats
                .update(i, |boat| boat.fall_distance = reset);
        }
        // An overridden decision is put back from wherever the vehicle starts:
        // the free-old-box exemption is the distance test's (review round 1),
        // like the hub's unobstructed-start check.
        if overridden || (free_before && (wrongly || !free_after)) {
            log::warn!("vehicle {id} moved wrongly");
            back(self.server.lan.as_mut().unwrap(), old, yaw);
            return;
        }
        // clientVehicleIsFloating: the move didn't go down a step, the vehicle hadn't come down onto
        // something on its last move (`verticalCollisionBelow` before this one), and nothing but air is
        // around its box grown by 0.0625 and stretched 0.55 down (water holds a boat up). A flying or
        // no-gravity mount, and a server that allows flight, never float.
        let (gravity, no_gravity) = match mount {
            Some(i) => (0.08, lp.common.lv.entities.mobs[i].no_gravity),
            None => (0.04, false),
        };
        let around = moved_box
            .inflate(Vec3::new(0.0625, 0.0625, 0.0625))
            .expand_towards(Vec3::new(0.0, -0.55, 0.0));
        let corner = |max: bool| {
            [Axis::X, Axis::Y, Axis::Z].map(|a| if max { around.max(a) } else { around.min(a) })
        };
        let no_blocks = no_blocks_in(
            &lp.common.lv.world,
            corner(false),
            corner(true),
            &self.server.lan.as_ref().unwrap().hub.encoder,
        );
        let vehicle_chunk = (
            (target.x.floor() as i32) >> 4,
            (target.z.floor() as i32) >> 4,
        );
        let records = crate::game::server_side::players::ServerPlayersRef::new(
            &self.server.players,
            &lp.common.pl,
            &lp.pl,
        );
        let hub = &mut self.server.lan.as_mut().unwrap().hub;
        // `ServerChunkCache.move` after `absSnapTo` of the accepted move.
        hub.release_guest_tickets(gi, Some(vehicle_chunk), &records);
        hub.guests.update(gi, |g| {
            g.vehicle_good = Some([target.x, target.y, target.z]);
            let rested = std::mem::replace(
                &mut g.vehicle_rests,
                wanted.y < 0.0 && resolved.y != wanted.y,
            );
            g.vehicle_floating =
                wanted.y >= -0.03125 && !rested && !allow_flight && !no_gravity && no_blocks;
            g.vehicle_gravity = gravity;
        });
        if let Some(i) = mount {
            use sunrise_sim::mobs::living::MovementAction;

            let (id, join) = (
                lp.common.lv.entities.mobs[i].core.id,
                lp.common.lv.entities.mobs[i].core.join,
            );
            let mut events = Vec::new();
            let mut resume = None;
            while let Some(i) = self.common.mob_index.find(&lp.common.lv.entities.mobs, id) {
                if lp.common.lv.entities.mobs[i].core.join != join
                    || lp.common.lv.entities.mobs[i].removed
                {
                    break;
                }
                let mut m = lp.common.lv.entities.mobs[i].clone();
                let mut lent = sunrise_sim::health::LentLevel::take(&mut lp.common.lv.world);
                let mut paused_hurt = None;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mob_at = crate::game::server_side::ServerAtRef {
                        g: &*self,
                        lp: &*lp,
                    };
                    let w = mob_at.mob_world_base(&[]);
                    let mut level = sunrise_sim::health::DamageLevel::lent(
                        &lp.common.lv.world,
                        self.common.level_data.game_time,
                        self.common.pack.assets.registry,
                        &mut lent,
                        Some(self.items()),
                        Some(&self.common.pack.block_registries),
                        &self.common.damage_hooks,
                    )
                    .with_variants(self.world_variants())
                    .with_reads(crate::game::entity_server::hit_reads_of!(lp; self))
                    .with_mob_hurt_handoff(&mut paused_hurt);
                    if let Some(pause) = resume.take() {
                        m.resume_client_moved_fall(&w, &mut level, &mut events, pause)
                    } else {
                        // absSnapTo, then setOnGroundWithMovement and doCheckFallDamage
                        // with the client's ground and move; the rider's tick seats it.
                        let delta = target.subtract(m.core.position);
                        m.core.position = target;
                        m.yaw = p.yaw;
                        m.head_pitch = p.pitch;
                        m.client_moved_fall(&w, &mut level, delta, p.on_ground, &mut events)
                    }
                }));
                lent.give_back(&mut lp.common.lv.world);
                let pause = outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                lp.common.lv.entities.mobs[i] = m;
                self.server.paused_mob_hurt.0 = paused_hurt;
                // LivingEntity.checkFallDamage sends dust before Block.fallOn.
                // Send it to every nearby player, including the driver.
                for event in events.extract_if(.., |e| {
                    matches!(e, sunrise_sim::mobs::MobEvent::LandingDust { .. })
                }) {
                    if let sunrise_sim::mobs::MobEvent::LandingDust {
                        state,
                        at,
                        count,
                        speed,
                    } = event
                    {
                        self.server_landing_dust(
                            state,
                            Vec3::new(at[0], at[1], at[2]),
                            count,
                            speed,
                            lp,
                        );
                    }
                }
                let Some(pause) = pause else {
                    break;
                };
                match pause.action() {
                    MovementAction::Trample(trample) => {
                        self.trample_farmland(lp, id, false, trample)
                    }
                    MovementAction::SettleHit => {
                        self.finish_mob_damage_at(lp, i);
                        self.settle_creaking_hurt(lp, id);
                    }
                    MovementAction::Passengers(fall) => {
                        self.fall_to_passengers(lp, id, fall.distance, fall.modifier);
                    }
                }
                resume = Some(pause);
            }
            let _ = self.handle_mob_events(lp, events);
            return;
        }
        let Some(i) = boat else {
            return;
        };
        lp.common.lv.entities.boats.update(i, |b| {
            b.previous = old;
            b.core.velocity = target.subtract(old);
            b.core.position = target;
            b.previous_yaw = b.yaw;
            b.yaw = p.yaw;
            b.ground.on_ground = p.on_ground;
        });
        // handleMoveVehicle's `vehicle.move` counts the fall
        // (AbstractBoat.checkFallDamage); the server's baseTick resets it in
        // water (updateFluidInteraction), which this boat's skipped tick
        // doesn't run.
        use super::entity::Entity as _;
        let mut probe = lp.common.lv.entities.boats[i].clone();
        let in_water = probe
            .push_by_fluid(
                &lp.common.lv.world,
                &self.common.res.motion().fluids,
                &self.common.loop_context,
            )
            .0
            > 0.0;
        // The long move reset ran before collision validation.
        let fall = if in_water {
            0.0
        } else {
            self.common
                .boat_fall(&lp.common, &lp.common.lv.entities.boats[i], resolved.y)
        };
        lp.common
            .lv
            .entities
            .boats
            .update(i, |b| b.fall_distance = fall);
        let rider = self
            .server
            .lan
            .as_ref()
            .map_or(u32::MAX, |h| h.hub.guests[gi].entity_id as u32);
        let seat = self.server_boat_seat_of(lp, i, rider);
        self.seat_guest_body(lp, gi, [seat.x, seat.y, seat.z], false);
    }

    /// `Entity.getControllingPassenger` of a vehicle a server player rides: its first
    /// passenger, when that is a player (a boat has two seats, and only the front one drives).
    /// Players sit in the order they got in, this window's player among them
    /// (`seated_passengers`).
    pub(in crate::game::server_side) fn guest_controls_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        conn: u32,
        vehicle: u32,
    ) -> bool {
        let Some(me) = self
            .server
            .lan
            .as_ref()
            .and_then(|h| h.hub.guests.iter().find(|g| g.conn == conn))
            .map(|g| g.entity_id as u32)
        else {
            return false;
        };
        self.first_seated_passenger(lp, vehicle)
            .is_some_and(|(_, id, player)| player && id == me)
    }

    /// `handlePaddleBoat`: the paddles of the boat the player controls
    /// (`player.getControlledVehicle()`); a passenger in the second seat moves
    /// no paddle.
    pub(in crate::game::server_side) fn guest_paddle_boat(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        paddles: [bool; 2],
    ) {
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let vehicle = host
            .hub
            .guests
            .iter()
            .find(|g| g.conn == conn)
            .and_then(|g| players.body_view(g.player)?.vehicle);
        let Some(vehicle) = vehicle.filter(|&v| self.guest_controls_vehicle(lp, conn, v)) else {
            return;
        };
        if let Some(i) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .position(|b| b.core.id == vehicle)
        {
            lp.common.lv.entities.boats.update(i, |b| {
                b.paddling = paddles;
                b.paddle_controller = true;
            });
        }
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;

use sunrise_gameplay_common::game::mounts_common::MountsCommonGameExt1 as _;
