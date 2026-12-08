//! The writers `/tp` and `/rotate` share with a vehicle's riders: a vehicle
//! that is teleported takes its passengers along in the same operation, by the
//! vehicle's offset and the angles it was placed at (`Entity.teleport` ->
//! `teleportSameDimension` -> `calculatePassengerTransition`), and `/rotate`
//! turns an entity without teleporting it (`RotateCommand` ->
//! `Entity.forceSetRotation`).
use super::actors::ActorRef;
use super::commands::Target;
use super::server_travel::TravelCause;
use super::transfer::{TransferCause, TransferIntent};
use crate::game::ServerGame;
use mod_api::EntityId;
use sunrise_core::geometry::Vec3;
pub use sunrise_gameplay::teleport_transition::TeleportMotion;
pub(in crate::game) use sunrise_gameplay::teleport_transition::{Pose, Transition};
use sunrise_gameplay::teleport_transition::{absolute_pitch, is_horse};
pub(in crate::game) use sunrise_gameplay::teleport_transition::{
    cart_known_movement_with, passenger_destination,
};
use sunrise_protocol::packets::play::{self, Clientbound as C};
use sunrise_sim::lan::PlayerBodies as _;
use sunrise_sim::store::{
    base::EntityBase, key::EntityKey, occupant::ServerOccupant, owner::ServerTarget,
};

/// The store key of the live entity wire id `id` names in the installed level.
fn entity_key(lp: &crate::game::server_side::ServerTurn, id: u32) -> Option<EntityKey> {
    lp.common.lv.store.by_id(EntityId::new(id)?)?.entity_key()
}

/// The minecart of wire id `id` beside its base.
fn cart_row(
    lp: &crate::game::server_side::ServerTurn,
    id: u32,
) -> Option<(&super::minecarts::Minecart, &EntityBase)> {
    let key = entity_key(lp, id)?;
    Some((
        lp.common.lv.bodies.carts.get(key)?,
        lp.common.lv.store.base(key)?,
    ))
}

/// The entity id of a command target that is an entity of a level, not a player.
fn entity_target_id(t: Target) -> Option<u32> {
    match t {
        Target::Boat(id)
        | Target::Cart(id)
        | Target::Mob(id)
        | Target::General(id)
        | Target::Stand(id)
        | Target::Other(id)
        | Target::Item(id)
        | Target::Tnt(id)
        | Target::Trident(id)
        | Target::Rocket(id)
        | Target::Orb(id)
        | Target::Projectile(id)
        | Target::Frame(id)
        | Target::Painting(id)
        | Target::Falling(id)
        | Target::Cushion(id)
        | Target::Fangs(id)
        | Target::Crystal(id)
        | Target::Dragon(id)
        | Target::Spawner(id)
        | Target::Cloud(id)
        | Target::Bolt(id) => Some(id),
        _ => None,
    }
}

impl ServerGame<'_> {
    /// `AbstractMinecart.getDismountLocationForPassenger` for a standing mob.
    pub(in crate::game::server_side) fn cart_dismount_point(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        self.cart_dismount_point_from(lp, cart_row(lp, vehicle)?, self.mob_object(lp, rider)?)
    }

    pub(in crate::game::server_side) fn cart_dismount_mob(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: &sunrise_sim::mobs::Mob,
    ) -> Option<Vec3> {
        self.cart_dismount_point_from(lp, cart_row(lp, vehicle)?, rider)
    }

    /// The live tick snapshot may have moved beyond the cart's owning slot.
    pub(in crate::game) fn cart_dismount_point_from(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        (cart, cart_base): (&super::minecarts::Minecart, &EntityBase),
        rider: &sunrise_sim::mobs::Mob,
    ) -> Option<Vec3> {
        use sunrise_core::geometry::Aabb;
        let direction =
            (f64::from(cart.yaw) / 90.0 + 0.5).floor() as i32 + if cart.flipped { 3 } else { 1 };
        let (fx, fz) = [(0, 1), (-1, 0), (0, -1), (1, 0)][(direction & 3) as usize];
        let (rx, rz) = (-fz, fx);
        let offsets = [
            (rx, rz),
            (-rx, -rz),
            (rx - fx, rz - fz),
            (-rx - fx, -rz - fz),
            (fx + rx, fz + rz),
            (fx - rx, fz - rz),
            (-fx, -fz),
            (fx, fz),
        ];
        let at = cart_base.position();
        let [bx, by, bz] = [at.x, at.y, at.z].map(|v| v.floor() as i32);
        let half = f64::from(rider.width().min(1.0) / 2.0);
        for dy in [0, 1, -1] {
            for (dx, dz) in offsets {
                let p = [bx + dx, by + dy, bz + dz];
                let shape = self.block_collision_shape(lp, p);
                let below = self.block_collision_shape(lp, [p[0], p[1] - 1, p[2]]);
                let floor = sunrise_core::geometry::block_floor_height(&shape, || &below);
                if !floor.is_infinite() && floor < 1.0 {
                    let at = Vec3::new(
                        f64::from(p[0]) + 0.5,
                        f64::from(p[1]) + floor,
                        f64::from(p[2]) + 0.5,
                    );
                    let bounds = Aabb::new(
                        Vec3::new(at.x - half, at.y, at.z - half),
                        Vec3::new(at.x + half, at.y + f64::from(rider.height()), at.z + half),
                    );
                    if self.can_dismount_to(lp, bounds) {
                        return Some(at);
                    }
                }
            }
        }
        Some(Vec3::new(at.x, at.y + super::minecarts::HEIGHT, at.z))
    }

    /// `AbstractHorse.getDismountLocationForPassenger`: try either side
    /// through the mount's height, then fall back to its feet.
    pub(in crate::game::server_side) fn horse_dismount_point(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        let (_, mount, base) = self.mob_and_base(lp, vehicle)?;
        self.horse_dismount_mobs(lp, (mount, base), self.mob_object(lp, rider)?)
    }

    /// The horse search for a mount and rider currently lent out of the mob list.
    pub(in crate::game::server_side) fn horse_dismount_mobs(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        (mount, mount_base): (&sunrise_sim::mobs::Mob, &EntityBase),
        rider: &sunrise_sim::mobs::Mob,
    ) -> Option<Vec3> {
        use sunrise_core::geometry::{Aabb, trig};
        if !is_horse(mount.species()) {
            return None;
        }
        let turn = if rider.main_arm_left() { -90.0 } else { 90.0 };
        let reach =
            (f64::from(mount.width()) + f64::from(rider.width()) + f64::from(1e-5_f32)) / 2.0;
        let at = mount_base.position();
        let limit = mount.bounds(mount_base).max_position().y + 0.75;
        for turn in [turn, -turn] {
            let radians = f64::from((mount.yaw + turn) * 0.017_453_292);
            let (dx, dz) = (-trig::sin(radians), trig::cos(radians));
            let scale = f64::from(dx.abs().max(dz.abs()));
            let x = at.x + f64::from(dx) * reach / scale;
            let z = at.z + f64::from(dz) * reach / scale;
            let mut y = at.y.floor() as i32;
            loop {
                let p = [x.floor() as i32, y, z.floor() as i32];
                let shape = self.block_collision_shape(lp, p);
                let below = self.block_collision_shape(lp, [p[0], p[1] - 1, p[2]]);
                let floor = sunrise_core::geometry::block_floor_height(&shape, || &below);
                if f64::from(y) + floor > limit {
                    break;
                }
                if !floor.is_infinite() && floor < 1.0 {
                    let at = Vec3::new(x, f64::from(y) + floor, z);
                    let half = f64::from(rider.width()) / 2.0;
                    let bounds = Aabb::new(
                        Vec3::new(x - half, at.y, z - half),
                        Vec3::new(x + half, at.y + f64::from(rider.height()), z + half),
                    );
                    if self.can_dismount_to(lp, bounds) {
                        return Some(at);
                    }
                }
                y += 1;
                if f64::from(y) >= limit {
                    break;
                }
            }
        }
        Some(at)
    }

    /// `Entity.teleportPassengers` on a mob dismounted during a transition.
    pub(in crate::game) fn snap_mob_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
    ) {
        use sunrise_sim::mobs::riders;
        let Some((_, vehicle, vehicle_base)) = self.mob_and_base(lp, root) else {
            return;
        };
        let (position, yaw, width, vehicle_box) = (
            vehicle_base.position(),
            vehicle.yaw,
            vehicle.width(),
            vehicle.bounds(vehicle_base),
        );
        let children = self.seated_passengers(lp, root);
        for (seat, &(_, id, player)) in children.iter().enumerate() {
            if player {
                continue;
            }
            let Some((key, m, base)) = self.mob_and_base(lp, id) else {
                continue;
            };
            let attachment = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                self.mob_object(lp, root).unwrap(),
                sunrise_sim::mobs::drops::is_animal(m.species()),
                seat,
                children.len(),
            );
            let offset = riders::vehicle_attachment(m, width);
            let mut base = *base;
            let m = self.mob_object_mut(lp, id).unwrap();
            m.seated(root, offset, vehicle_box);
            let at = riders::seat(attachment, offset, position, yaw);
            sunrise_sim::mobs::living::teleports::snap_to(m, &mut base, at);
            self.commit_base(lp, key, &base);
        }
        for (_, child, player) in children {
            if !player {
                self.snap_mob_passengers(lp, child);
            }
        }
    }

    /// `PositionMoveRotation.of(entity).deltaMovement()`: the motion a
    /// transition that keeps it (`TeleportMotion::Keep`) carries over, a
    /// minecart's by its behaviour (`cart_known_movement_with`). None for a player, whose
    /// client holds its motion, and an entity no level holds.
    pub(in crate::game::server_side) fn transition_motion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
    ) -> Option<Vec3> {
        let id = EntityId::new(sunrise_gameplay_common::game::commands_common::target_id(
            t,
        )?)?;
        let motion = self
            .in_target_level(lp, t, |_, lp| {
                let store = &lp.common.lv.store;
                match store.by_id(id)? {
                    ServerOccupant::Entity(key) => store.base(key).map(|base| base.velocity),
                    ServerOccupant::Player(_) => None,
                }
            })
            .flatten()?;
        Some(if matches!(t, Target::Cart(_)) {
            cart_known_movement_with(motion, self.minecart_improvements())
        } else {
            motion
        })
    }
    /// After a teleport placed `t` in its level: `motion` is its motion again
    /// (`Entity.teleportSetPosition` with `Relative.DELTA`).
    pub(in crate::game::server_side) fn restore_transition_motion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        motion: Vec3,
    ) {
        let Some(id) =
            sunrise_gameplay_common::game::commands_common::target_id(t).and_then(EntityId::new)
        else {
            return;
        };
        let _ = self.in_target_level(lp, t, |g, lp| {
            if let Some(ServerOccupant::Entity(key)) = lp.common.lv.store.by_id(id)
                && let Some((mut actor, _)) = g.edit_server(lp).turn_view(key)
            {
                actor.set_velocity(motion);
            }
        });
    }

    /// The cross-level teleport of a command's or a mod's entity target: its whole tree is raised as one transfer into exactly `destination`, its riding players following by their own level teleports and boarding it again on arrival. `None` leaves a player target to the caller's player path; `Some(false)` is a target no level holds or one already in `destination`; `Some(true)` is raised, or refused by a mod (`entity_travel_to_dimension`) and left where it is.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::game) fn teleport_target_across(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        destination: crate::game::server_side::levels::LevelId,
        at: [f64; 3],
        rotation: Option<[f32; 2]>,
        _turn_riders: bool,
        motion: TeleportMotion,
        cause: TransferCause,
    ) -> sunrise_game_data::Result<Option<bool>> {
        let Some(id) = entity_target_id(target) else {
            return Ok(None);
        };
        let Some(entity) = EntityId::new(id) else {
            return Ok(Some(false));
        };
        let levels = &self.server.levels.0;
        let Some(to) = levels.lifetime_of_key(destination.key) else {
            return Err("the destination level has no open storage".into());
        };
        match levels.directory().resolve(entity) {
            Some(ServerTarget::Entity(entry)) if entry.level != to.instance => {}
            _ => return Ok(Some(false)),
        }
        // The destination was admitted at the ingress: check it before anything is raised.
        self.destination_enterable(lp, destination)?;
        let root = ActorRef::Entity(entity);
        if self.server.portals.is_pending(root) {
            return Ok(Some(true));
        }
        let dest_dim = destination.key.dim;
        let asked = self.in_target_level(lp, target, |game, lp| {
            // Entity.teleport's stopRiding(): a targeted rider leaves its vehicle first.
            if let Some(handle) = game.entity(lp, id)
                && game.entity_vehicle(lp, handle).is_some()
            {
                game.entity_stop_riding(lp, handle);
            }
            if !game.travel_veto(lp, id, dest_dim, TravelCause::of_transfer(cause)) {
                return None;
            }
            Some(game.riding_players(lp, id, Vec3::new(at[0], at[1], at[2])))
        });
        let Some(asked) = asked else {
            return Ok(Some(false));
        };
        let Some(players) = asked else {
            return Ok(Some(true));
        };
        let conns: Vec<u32> = players.iter().map(|&(conn, ..)| conn).collect();
        self.server
            .portals
            .note_asked(root, TravelCause::of_transfer(cause), None, &conns);
        for (conn, to, rider_rotation) in players {
            match self.level_teleport(
                lp,
                conn,
                destination,
                to,
                Some(rider_rotation),
                motion,
                None,
            ) {
                Some(teleport) => self.server.level_teleports.push(teleport),
                None => log::warn!("rider {conn} has no level to teleport from"),
            }
        }
        self.request_transfer(
            lp,
            TransferIntent {
                root,
                to,
                at: Transition::to_level(Vec3::new(at[0], at[1], at[2]), motion, rotation),
                cause,
            },
        );
        Ok(Some(true))
    }

    /// The server players riding anywhere in the tree under `root` in the level in place, with where each lands when the root goes to `at` and the angles they keep.
    fn riding_players(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        root: u32,
        at: Vec3,
    ) -> Vec<(u32, [f64; 3], [f32; 2])> {
        let store = &lp.common.lv.store;
        let Some(from) = EntityId::new(root)
            .and_then(|id| store.by_id(id))
            .and_then(|o| match o {
                ServerOccupant::Entity(key) => store.base(key),
                ServerOccupant::Player(_) => None,
            })
            .map(|base| base.position())
        else {
            return Vec::new();
        };
        let tree = self.vehicle_tree_ids(lp, root);
        let land = |position: [f64; 3]| {
            let to =
                passenger_destination(from, at, Vec3::new(position[0], position[1], position[2]));
            [to.x, to.y, to.z]
        };
        let mut players = Vec::new();
        // A command runs with its source player swapped out of the hub.
        if self
            .server_acting_vehicle_id(lp)
            .is_some_and(|id| tree.contains(&id))
            && let (Some(conn), Some(player)) = (
                self.server.players.actor_conn(),
                lp.common.pl.player.as_ref(),
            )
        {
            players.push((
                conn,
                land([player.position.x, player.position.y, player.position.z]),
                [lp.common.pl.yaw, lp.common.pl.pitch],
            ));
        }
        if let Some(host) = self.server.lan.as_ref() {
            let records = crate::game::server_side::players::ServerPlayersRef::new(
                &self.server.players,
                &lp.common.pl,
                &lp.pl,
            );
            for guest in host
                .hub
                .guests
                .iter()
                .filter_map(|g| sunrise_sim::lan::GuestRead::of(g, &records))
            {
                if Some(guest.conn) != self.server.players.actor_conn()
                    && self
                        .server_player_vehicle_id(lp, guest.row.player)
                        .is_some_and(|id| tree.contains(&id))
                {
                    players.push((
                        guest.conn,
                        land(guest.position()),
                        [guest.body.yaw, guest.body.pitch],
                    ));
                }
            }
        }
        players
    }

    /// The exact destination admitted at the ingress is still enterable.
    fn destination_enterable(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        destination: crate::game::server_side::levels::LevelId,
    ) -> sunrise_game_data::Result<()> {
        crate::game::server_side::levels::level_entry::LevelLocator::check(
            &self.server.levels.0,
            lp,
            destination,
        )
        .map(drop)
        .map_err(|e| format!("the destination level cannot be entered: {e:?}").into())
    }

    /// `BlockAttachedEntity.setPos`: a frame or painting moves to the block
    /// holding the position; its bounds follow from it.
    pub(in crate::game) fn teleport_hanging(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        v: Vec3,
    ) {
        let pos = [v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32];
        match t {
            Target::Frame(id) => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(f) = lp.common.lv.bodies.item_frames.get_mut(key)
                {
                    f.pos = pos;
                }
            }
            Target::Painting(id) => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(p) = lp.common.lv.bodies.paintings.get_mut(key)
                {
                    p.pos = pos;
                }
            }
            _ => {}
        }
    }

    /// The riders of `t`, about to be placed at `to`, teleported before it; returns the riding players' connections.
    pub(in crate::game) fn teleport_riders_first(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        to: Vec3,
        relative: [bool; 3],
        rotation: Option<[f32; 2]>,
    ) -> Vec<u32> {
        let (Some(id), Some(at)) = (entity_target_id(t), self.target_position(lp, t)) else {
            return Vec::new();
        };
        let from = Pose {
            position: Vec3::new(at[0], at[1], at[2]),
            rotation: self.target_rotation(lp, t),
        };
        self.teleport_passengers(
            lp,
            id,
            from,
            Transition::of_command(from, to, relative, rotation),
        )
    }

    /// `Entity.teleportSameDimension`'s walk of `vehicle`'s riders, deepest first; returns the players' connections.
    pub(in crate::game::server_side) fn teleport_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
        from: Pose,
        transition: Transition,
    ) -> Vec<u32> {
        struct Frame {
            id: u32,
            from: Pose,
            transition: Transition,
            riders: std::vec::IntoIter<u32>,
        }
        let mut riding = Vec::new();
        let mut stack = vec![Frame {
            id: vehicle,
            from,
            transition,
            riders: self.vehicle_passenger_ids(lp, vehicle).into_iter(),
        }];
        while let Some(frame) = stack.last_mut() {
            if let Some(id) = frame.riders.next() {
                let Some(pose) = self.rider_pose(lp, id) else {
                    continue;
                };
                let transition = frame.transition.for_passenger(frame.from, pose);
                stack.push(Frame {
                    id,
                    from: pose,
                    transition,
                    riders: self.vehicle_passenger_ids(lp, id).into_iter(),
                });
                continue;
            }
            let Some(done) = stack.pop() else { break };
            self.teleport_riding_players(lp, done.id, done.from, done.transition, &mut riding);
            if !stack.is_empty() {
                self.commit_rider(lp, done.id, done.transition);
            }
        }
        riding
    }

    fn rider_pose(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> Option<Pose> {
        if let Some((_, m, base)) = self.mob_and_base(lp, id) {
            return Some(Pose {
                position: base.position(),
                rotation: [m.yaw, m.head_pitch],
            });
        }
        let key = entity_key(lp, id)?;
        let row = lp.common.lv.bodies.general.get(key)?;
        Some(Pose {
            position: lp.common.lv.store.base(key)?.position(),
            rotation: row.rotation,
        })
    }

    /// `Entity.teleportSetPosition` of one non-player rider, then its section step.
    fn commit_rider(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        transition: Transition,
    ) {
        let mut carried = None;
        if let Some((key, _, base)) = self.mob_and_base(lp, id) {
            let mut base = *base;
            if let Some(m) = self.mob_object_mut(lp, id) {
                let from = base.position();
                sunrise_sim::mobs::living::teleports::snap_to(
                    m,
                    &mut base,
                    transition.position_for(from),
                );
                base.velocity = transition.velocity_for(base.velocity);
                carried = Some((from, base.position()));
                if let Some([yaw, pitch]) = transition.rotation_for([m.yaw, m.head_pitch]) {
                    m.yaw = yaw;
                    m.body_yaw = yaw;
                    m.head_yaw = yaw;
                    m.head_pitch = pitch;
                    m.previous_yaw = yaw;
                    m.previous_head_pitch = pitch;
                    base.yaw = yaw;
                    base.pitch = pitch;
                }
            }
            self.commit_base(lp, key, &base);
        } else if let Some(key) = entity_key(lp, id)
            && let Some(base) = lp.common.lv.store.base(key).copied()
            && let Some(row) = lp.common.lv.bodies.general.get_mut(key)
        {
            let from = base.position();
            let to = transition.position_for(from);
            row.previous = to;
            if let Some(rotation) = transition.rotation_for(row.rotation) {
                row.rotation = rotation;
            }
            row.previous_rotation = row.rotation;
            let velocity = transition.velocity_for(base.velocity);
            let mut edit = self.edit_server(lp);
            let _ = edit.set_position(ServerOccupant::Entity(key), to);
            if let Some((mut actor, _)) = edit.turn_view(key) {
                actor.set_velocity(velocity);
            }
            carried = Some((from, to));
        }
        if let Some((from, to)) = carried {
            self.entity_section_step(lp, id, [from.x, from.y, from.z], [to.x, to.y, to.z]);
        }
    }

    /// The players seated on `vehicle` take `transition`: the acting body here (the put-back at the end of `guest_turn` publishes it), the others through the hub.
    fn teleport_riding_players(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
        from: Pose,
        transition: Transition,
        riding: &mut Vec<u32>,
    ) {
        let acting = self
            .server
            .players
            .actor_conn()
            .filter(|_| lp.common.pl.player.is_some());
        if self.server_acting_vehicle_id(lp) == Some(vehicle)
            && let Some(p) = lp.common.pl.player.as_mut()
        {
            let before = p.position;
            let transition = transition.for_passenger(
                from,
                Pose {
                    position: before,
                    rotation: [lp.common.pl.yaw, lp.common.pl.pitch],
                },
            );
            p.position = transition.position_for(before);
            p.velocity = transition.velocity_for(p.velocity);
            p.teleported = true;
            p.teleported_delta = transition.delta;
            self.common.previous_position = p.position;
            let (to, own) = (p.position, self.own_entity_id(lp));
            if let Ok(own) = u32::try_from(own) {
                self.entity_section_step(
                    lp,
                    own,
                    [before.x, before.y, before.z],
                    [to.x, to.y, to.z],
                );
            }
            if let Some([yaw, pitch]) =
                transition.rotation_for([lp.common.pl.yaw, lp.common.pl.pitch])
            {
                lp.common.pl.yaw = yaw;
                lp.common.pl.pitch = pitch;
            }
        }
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let seated: Vec<bool> = host
            .hub
            .guests
            .iter()
            .map(|g| self.server_player_vehicle_id(lp, g.player) == Some(vehicle))
            .collect();
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let mut players = crate::game::server_side::players::ServerPlayers::new(
            &mut self.server.players,
            &mut lp.common.pl,
            &mut lp.pl,
        );
        let mut steps = Vec::new();
        for i in 0..host.hub.guests.len() {
            let conn = host.hub.guests[i].conn;
            let key = host.hub.guests[i].player;
            if !seated[i] {
                continue;
            }
            riding.push(conn);
            if acting == Some(conn) {
                continue;
            }
            let Some(view) = players.body_view(key) else {
                continue;
            };
            let [x, y, z] = view.body.position();
            let before = Vec3::new(x, y, z);
            let transition = transition.for_passenger(
                from,
                Pose {
                    position: before,
                    rotation: [view.yaw, view.pitch],
                },
            );
            if transition.rotation.is_some()
                && let Some(body) = players.body_parts(key)
                && let Some([yaw, pitch]) = transition.rotation_for([*body.yaw, *body.pitch])
            {
                *body.yaw = yaw;
                body.presence.head_yaw = yaw;
                *body.pitch = pitch;
            }
            let id = host.hub.guests[i].entity_id as u32;
            let at = transition.position_for(before);
            host.hub.teleport_rider(
                i,
                [at.x, at.y, at.z],
                transition.delta,
                transition.rotation.is_none(),
                &mut players,
            );
            if let Some(mut body) = players.body_parts(key)
                && let Some(m) = body.body.motion_mut()
            {
                m.velocity = transition.velocity_for(m.velocity);
            }
            steps.push((id, before, at));
        }
        for (id, from, to) in steps {
            self.entity_section_step(lp, id, [from.x, from.y, from.z], [to.x, to.y, to.z]);
        }
    }

    /// `Entity.sendTeleportTransitionToPlayers`: every player riding the tree hears the vehicle's written pose and motion.
    pub(in crate::game) fn announce_vehicle_teleport(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        riding: &[u32],
    ) {
        let Some(id) = entity_target_id(t) else {
            return;
        };
        let (Some(at), [yaw, pitch]) = (self.target_position(lp, t), self.target_rotation(lp, t))
        else {
            return;
        };
        let delta = self.transition_motion(lp, t).unwrap_or(Vec3::ZERO);
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        for &conn in riding {
            if let Some(guest) = host.hub.guest(conn) {
                guest.send(&C::TeleportEntity(play::TeleportEntity {
                    id: id as i32,
                    position: at,
                    delta: [delta.x, delta.y, delta.z],
                    yaw,
                    pitch,
                    relatives: 0,
                    on_ground: false,
                }));
            }
        }
    }

    /// `Entity.forceSetRotation`: yaw, head yaw, pitch and their old values
    /// only. Position, motion, the vehicle and the riders stay.
    pub(in crate::game::server_side) fn set_rotation(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        rotation: [f32; 2],
    ) {
        let _ = self.in_target_level(lp, t, |g, lp| g.set_rotation_in_level(lp, t, rotation));
    }
    fn set_rotation_in_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        [yaw, pitch]: [f32; 2],
    ) {
        let pitch = absolute_pitch(pitch);
        match t {
            Target::Guest(_) => {
                self.for_player(lp, t, |g, lp| {
                    g.set_rotation_in_level(lp, Target::Player, [yaw, pitch.unwrap_or(f32::NAN)])
                });
            }
            Target::Player => {
                if yaw.is_finite() {
                    lp.common.pl.yaw = yaw;
                }
                if let Some(pitch) = pitch {
                    lp.common.pl.pitch = pitch;
                }
                // A server's player hears the turn alone when its turn ends.
                lp.pl.out.rotation_forced = self.server.players.actor_conn().is_some();
            }
            Target::Mob(id) => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
                {
                    if yaw.is_finite() {
                        m.yaw = yaw;
                        m.body_yaw = yaw;
                        m.head_yaw = yaw;
                    }
                    if let Some(pitch) = pitch {
                        m.head_pitch = pitch;
                    }
                    m.previous_yaw = m.yaw;
                    m.previous_head_pitch = m.head_pitch;
                    let (yaw, pitch) = (m.yaw, m.head_pitch);
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            Target::Other(id) => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(o) = lp.common.lv.bodies.others.get_mut(key)
                {
                    if yaw.is_finite() {
                        o.yaw = yaw;
                    }
                    if let Some(pitch) = pitch {
                        o.pitch = pitch;
                    }
                }
            }
            Target::Stand(id) => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(base) = lp.common.lv.store.base(key).copied()
                    && let Some(a) = lp.common.lv.bodies.armor_stands.get_mut(key)
                {
                    let yaw = if yaw.is_finite() { yaw } else { base.yaw };
                    let pitch = pitch.unwrap_or(base.pitch).clamp(-90.0, 90.0);
                    // Entity.forceSetRotation calls ArmorStand.setYHeadRot.
                    a.head_yaw = yaw;
                    a.previous_head_yaw = yaw;
                    a.previous_body_yaw = yaw;
                    a.previous_yaw = yaw;
                    a.previous_pitch = pitch;
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            Target::Boat(id) if yaw.is_finite() => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(b) = lp.common.lv.bodies.boats.get_mut(key)
                {
                    b.yaw = yaw;
                    if let Some(pitch) = pitch {
                        b.pitch = pitch;
                    }
                    // forceSetRotation ends with setOldRot.
                    b.previous_yaw = b.yaw;
                    let (yaw, pitch) = (b.yaw, b.pitch);
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            Target::Cart(id) if yaw.is_finite() => {
                if let Some(key) = entity_key(lp, id)
                    && let Some(c) = lp.common.lv.bodies.carts.get_mut(key)
                {
                    c.yaw = yaw;
                    if let Some(pitch) = pitch {
                        c.pitch = pitch;
                    }
                    // forceSetRotation ends with setOldRot.
                    c.previous_yaw = c.yaw;
                    c.previous_pitch = c.pitch;
                    let (yaw, pitch) = (c.yaw, c.pitch);
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            Target::Fangs(id) if yaw.is_finite() => {
                if let Some(key) = entity_key(lp, id)
                    && lp.common.lv.bodies.fangs.contains(key)
                    && let Some(base) = lp.common.lv.store.base(key)
                {
                    let pitch = base.pitch;
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            Target::Bolt(id) => {
                if let Some(key) = entity_key(lp, id)
                    && lp.common.lv.bodies.bolts.contains(key)
                    && let Some(base) = lp.common.lv.store.base(key)
                {
                    let yaw = if yaw.is_finite() { yaw } else { base.yaw };
                    let pitch = pitch.unwrap_or(base.pitch);
                    self.write_base_rotation(lp, key, yaw, pitch);
                }
            }
            _ => {}
        }
    }

    /// Writes `key`'s yaw and pitch through the level's journal.
    fn write_base_rotation(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        yaw: f32,
        pitch: f32,
    ) {
        if let Some((mut actor, _)) = self.edit_server(lp).turn_view(key) {
            actor.set_rotation(yaw, pitch);
        }
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::minecarts::MinecartRailGameExt as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
