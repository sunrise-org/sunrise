//! The writers `/tp` and `/rotate` share with a vehicle's riders: a vehicle
//! that is teleported takes its passengers along in the same operation, by the
//! vehicle's offset and the angles it was placed at (`Entity.teleport` ->
//! `teleportSameDimension` -> `calculatePassengerTransition`), and `/rotate`
//! turns an entity without teleporting it (`RotateCommand` ->
//! `Entity.forceSetRotation`).
use super::commands::Target;
use super::entity::{Entity as _, with_entity, with_entity_mut};
use crate::game::ServerGame;
use sunrise_core::geometry::Vec3;
use sunrise_core::nbt::Tag;
pub use sunrise_gameplay::teleport_transition::TeleportMotion;
pub(in crate::game) use sunrise_gameplay::teleport_transition::{Pose, Transition};
use sunrise_gameplay::teleport_transition::{absolute_pitch, is_horse};
pub(in crate::game) use sunrise_gameplay::teleport_transition::{
    cart_known_movement, passenger_destination, passenger_rotation,
};
use sunrise_protocol::packets::play::{self, Clientbound as C};
use sunrise_sim::lan::PlayerBodies as _;

/// `Entity.teleportCrossDimension`'s transitions for the general rows of one tree that left their level: the root takes `transition`, each rider its own vehicle's.
pub(in crate::game::server_side) fn transfer_general_tree(
    rows: &mut [super::general::GeneralRow],
    root: u32,
    transition: Transition,
    turn_riders: bool,
) {
    let mut work = vec![(root, transition)];
    while let Some((vehicle, transition)) = work.pop() {
        let Some(at) = rows.iter().position(|row| row.core.id == vehicle) else {
            continue;
        };
        let from = Pose {
            position: rows[at].core.position,
            rotation: rows[at].rotation,
        };
        let riders: Vec<_> = rows
            .iter()
            .filter(|row| row.mount == Some(vehicle))
            .map(|row| {
                let pose = Pose {
                    position: row.core.position,
                    rotation: row.rotation,
                };
                let mut next = transition.for_passenger(from, pose);
                next.rotation = next.rotation.filter(|_| turn_riders);
                (row.core.id, next)
            })
            .collect();
        let row = &mut rows[at];
        row.core.position = transition.position_for(row.core.position);
        row.previous = row.core.position;
        row.core.velocity = transition.velocity_for(row.core.velocity);
        if let Some(rotation) = transition.rotation_for(row.rotation) {
            row.rotation = rotation;
        }
        row.previous_rotation = row.rotation;
        work.extend(riders);
    }
}

/// The entity id a vehicle's riders point at, for the targets that carry some.
fn vehicle_id(t: Target) -> Option<u32> {
    match t {
        Target::Boat(id)
        | Target::Cart(id)
        | Target::Mob(id)
        | Target::General(id)
        | Target::Stand(id)
        | Target::Other(id) => Some(id),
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
        self.cart_dismount_point_from(
            lp,
            self.cart_object(lp, vehicle)?,
            self.common.mob_object(&lp.common, rider)?,
        )
    }

    pub(in crate::game::server_side) fn cart_dismount_mob(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: &sunrise_sim::mobs::Mob,
    ) -> Option<Vec3> {
        self.cart_dismount_point_from(lp, self.cart_object(lp, vehicle)?, rider)
    }

    /// The live tick snapshot may have moved beyond the cart's owning slot.
    pub(in crate::game) fn cart_dismount_point_from(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        cart: &super::minecarts::Minecart,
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
        let [bx, by, bz] = [
            cart.core.position.x,
            cart.core.position.y,
            cart.core.position.z,
        ]
        .map(|v| v.floor() as i32);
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
        Some(Vec3::new(
            cart.core.position.x,
            cart.core.position.y + super::minecarts::HEIGHT,
            cart.core.position.z,
        ))
    }

    /// `AbstractHorse.getDismountLocationForPassenger`: try either side
    /// through the mount's height, then fall back to its feet.
    pub(in crate::game::server_side) fn horse_dismount_point(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        self.horse_dismount_mobs(
            lp,
            self.common.mob_object(&lp.common, vehicle)?,
            self.common.mob_object(&lp.common, rider)?,
        )
    }

    /// The horse search for a mount and rider currently lent out of the mob list.
    pub(in crate::game::server_side) fn horse_dismount_mobs(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        mount: &sunrise_sim::mobs::Mob,
        rider: &sunrise_sim::mobs::Mob,
    ) -> Option<Vec3> {
        use sunrise_core::geometry::{Aabb, trig};
        if !is_horse(mount.species()) {
            return None;
        }
        let turn = if rider.main_arm_left() { -90.0 } else { 90.0 };
        let reach =
            (f64::from(mount.width()) + f64::from(rider.width()) + f64::from(1e-5_f32)) / 2.0;
        let limit = mount.bounds().max_position().y + 0.75;
        for turn in [turn, -turn] {
            let radians = f64::from((mount.yaw + turn) * 0.017_453_292);
            let (dx, dz) = (-trig::sin(radians), trig::cos(radians));
            let scale = f64::from(dx.abs().max(dz.abs()));
            let x = mount.core.position.x + f64::from(dx) * reach / scale;
            let z = mount.core.position.z + f64::from(dz) * reach / scale;
            let mut y = mount.core.position.y.floor() as i32;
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
        Some(mount.core.position)
    }

    /// `Entity.teleportCrossDimension` ejects the riders before calculating
    /// their transitions. Dismounting also seats their own passengers again.
    fn prepare_vehicle_transition(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
    ) {
        let riders = self.mob_passenger_ids(lp, root);
        for &rider in riders.iter().rev() {
            self.dismount_mob(lp, rider);
        }
        for rider in riders {
            self.prepare_vehicle_transition(lp, rider);
            if let Some(m) = self.mob_object_mut(lp, rider) {
                // Preserve the tree for serialization after all transitions
                // have used the positions left by ejectPassengers.
                m.extra.mount = Some(root);
                m.extra.passenger = true;
            }
        }
    }

    /// `Entity.teleportPassengers` on a mob dismounted during a transition.
    pub(in crate::game) fn snap_mob_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
    ) {
        use sunrise_sim::mobs::riders;
        let Some(vehicle) = self.common.mob_object(&lp.common, root) else {
            return;
        };
        let (position, yaw, width, vehicle_box) = (
            vehicle.core.position,
            vehicle.yaw,
            vehicle.width(),
            vehicle.bounds(),
        );
        let children = self.seated_passengers(lp, root);
        for (seat, &(_, id, player)) in children.iter().enumerate() {
            if player {
                continue;
            }
            let Some(m) = self.common.mob_object(&lp.common, id) else {
                continue;
            };
            let attachment = sunrise_gameplay_common::game::CommonGame::mob_passenger_attachment(
                self.common.mob_object(&lp.common, root).unwrap(),
                sunrise_sim::mobs::drops::is_animal(m.species()),
                seat,
                children.len(),
            );
            let offset = riders::vehicle_attachment(m, width);
            let m = self.mob_object_mut(lp, id).unwrap();
            m.seated(root, offset, vehicle_box);
            let at = riders::seat(attachment, offset, position, yaw);
            sunrise_sim::mobs::living::teleports::snap_to(m, at);
        }
        for (_, child, player) in children {
            if !player {
                self.snap_mob_passengers(lp, child);
            }
        }
    }

    /// `PositionMoveRotation.of(entity).deltaMovement()`: the motion a
    /// transition that keeps it (`TeleportMotion::Keep`) carries over, a
    /// minecart's clamped (`cart_known_movement`). None for a player, whose
    /// client holds its motion, and an entity no level holds.
    pub(in crate::game::server_side) fn transition_motion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
    ) -> Option<Vec3> {
        let id = sunrise_gameplay_common::game::commands_common::target_id(t)?;
        let motion = self
            .in_target_level(lp, t, |g, lp| {
                let h = g.native_walk_entity(&lp.common, id)?;
                Some(with_entity!(lp.common, h, e => e.velocity()))
            })
            .flatten()?;
        Some(if matches!(t, Target::Cart(_)) {
            cart_known_movement(motion)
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
        let Some(id) = sunrise_gameplay_common::game::commands_common::target_id(t) else {
            return;
        };
        let _ = self.in_target_level(lp, t, |g, lp| {
            if let Some(h) = g.native_walk_entity(&lp.common, id) {
                with_entity_mut!(lp.common, h, e => *e.velocity_mut() = motion);
            }
        });
    }

    /// The cross-level teleport of a command's or a mod's target: a general
    /// entity tree carries itself across (identity kept, join identity new)
    /// and always answers; an entity that changes level alone answers; a
    /// vehicle tree answers only when it moved. `None` leaves the target to
    /// the caller's player path.
    pub fn teleport_target_across(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        destination: crate::game::server_side::levels::LevelId,
        at: [f64; 3],
        rotation: Option<[f32; 2]>,
        turn_riders: bool,
        motion: TeleportMotion,
    ) -> sunrise_game_data::Result<Option<bool>> {
        let dest_dim = destination.key.dim;
        if let Target::General(id) = target {
            // Entity.teleport's stopRiding(): a targeted rider leaves its vehicle first.
            if lp.common.lv.dim() != dest_dim
                && self
                    .common
                    .general_row(&lp.common, id)
                    .is_some_and(|row| row.mount.is_some())
                && let Some(entity) = self.entity(lp, id)
            {
                self.entity_stop_riding(lp, entity);
            }
            let tree = self.vehicle_tree_ids(lp, id);
            if tree.iter().all(|&id| {
                self.common.general_row(&lp.common, id).is_some()
                    && lp.common.pl.riding != Some(id)
                    && !self.ridden_by_guest(lp, id)
            }) {
                return Ok(Some(self.teleport_general_tree_across(
                    lp,
                    id,
                    destination,
                    at,
                    rotation,
                    turn_riders,
                    motion,
                )?));
            }
            return self
                .teleport_vehicle_across(lp, target, destination, at, rotation, turn_riders, motion)
                .map(Some);
        }
        if let Target::Stand(id) | Target::Other(id) = target
            && self
                .common
                .general_passengers(&lp.common, id)
                .next()
                .is_some()
        {
            return self
                .teleport_vehicle_across(lp, target, destination, at, rotation, turn_riders, motion)
                .map(Some);
        }
        if let Some(moved) =
            self.teleport_lone_across(lp, target, destination, at, rotation, motion)?
        {
            return Ok(Some(moved));
        }
        Ok(self
            .teleport_vehicle_across(lp, target, destination, at, rotation, turn_riders, motion)?
            .then_some(true))
    }

    /// `Entity.teleportCrossDimension` for an entity that changes level alone
    /// (`lone_traveller_box`: an item, a primed TNT, a trident, a firework, an
    /// experience orb, an arrow or another saved projectile): saved, removed
    /// from its level, and recreated at `at` in `destination` under a new id,
    /// its stack, owner, thrower and portal cooldown kept (`restoreFrom`), its
    /// motion as `motion` says, turned to `rotation` when there is one. None
    /// for a target of another kind; Some(false) for one no level holds, one
    /// already in `destination`, one with no saved form, or one carrying mobs;
    /// Some(true) when it moved, or a mod canceled the travel
    /// (`entity_travel_to_dimension`) and it stayed.
    fn teleport_lone_across(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        destination: crate::game::server_side::levels::LevelId,
        at: [f64; 3],
        rotation: Option<[f32; 2]>,
        motion: TeleportMotion,
    ) -> sunrise_game_data::Result<Option<bool>> {
        let dest_dim = destination.key.dim;
        let (Target::Item(id)
        | Target::Tnt(id)
        | Target::Trident(id)
        | Target::Rocket(id)
        | Target::Orb(id)
        | Target::Projectile(id)
        | Target::Stand(id)
        | Target::Frame(id)
        | Target::Painting(id)
        | Target::Falling(id)
        | Target::Cushion(id)
        | Target::Other(id)
        | Target::Fangs(id)
        | Target::Crystal(id)
        | Target::Dragon(id)
        | Target::Spawner(id)
        | Target::Cloud(id)
        | Target::Bolt(id)) = target
        else {
            return Ok(None);
        };
        self.in_target_level(lp, target, |game, lp| {
            let source = lp.common.lv.dim();
            // Entity.teleportCrossDimension carries the riders; nothing rides
            // these kinds but a mob a server seats on a primed TNT.
            if source == dest_dim
                || game.lone_traveller_box(lp, id).is_none()
                || lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .any(|m| m.extra.mount == Some(id))
            {
                return Ok(Some(false));
            }
            if !game.entity_may_travel(
                lp,
                id,
                dest_dim,
                super::server_travel::TravelCause::Teleport,
            ) {
                return Ok(Some(true));
            }
            // The destination was admitted at the ingress: check it before removing the entity.
            game.destination_enterable(lp, destination)?;
            let cooldown = lp
                .lv
                .portal_states
                .entities
                .get(&id)
                .map_or(0, |s| s.cooldown);
            let Some((mut tag, state)) = game.take_lone_traveller(lp, id) else {
                return Ok(Some(false));
            };
            game.native_leaves_flush(lp);
            let [yaw, pitch] = sunrise_sim::entity_nbt::rotation(&tag);
            // PositionMoveRotation.calculateAbsolute: an axis the teleport
            // does not set keeps the entity's own, the pitch is clamped.
            let [yaw, pitch] = rotation.map_or([yaw, pitch], |[y, p]| {
                [
                    if y.is_finite() { y } else { yaw },
                    absolute_pitch(p).unwrap_or(pitch),
                ]
            });
            let kept = match motion {
                TeleportMotion::Keep => sunrise_sim::entity_nbt::motion(&tag),
                TeleportMotion::Stop => Vec3::ZERO,
            };
            let to = Vec3::new(at[0], at[1], at[2]);
            super::nether_portal::set_arrival_pose(&mut tag, to, kept, [yaw, pitch], 0.0);
            if matches!(
                target,
                Target::Frame(_) | Target::Painting(_) | Target::Cushion(_)
            ) && let Tag::Compound(c) = &mut tag
            {
                c.insert(
                    "block_pos".into(),
                    Tag::IntArray(at.map(|v| v.floor() as i32).to_vec()),
                );
            }
            if let Tag::Compound(c) = &mut tag {
                c.insert("PortalCooldown".into(), Tag::Int(cooldown));
            }
            // ServerLevel.addDuringTeleport: a fresh add, not loaded from disk.
            super::persist::mark_fresh(&mut tag);
            game.run_in_level_exact(lp, destination, |g, lp| {
                g.spawn_teleported_entity(lp, Self::chunk_of(to), tag.into(), Some(state));
            })
            .map_err(|e| format!("could not enter the destination level: {e:?}"))?;
            Ok(Some(true))
        })
        .unwrap_or(Ok(Some(false)))
    }

    /// `Entity.teleportCrossDimension`: carry a command's entire vehicle tree
    /// into the destination level, retaining UUIDs and the passengers' mounts,
    /// the root's motion as `motion` says.
    pub fn teleport_vehicle_across(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        destination: crate::game::server_side::levels::LevelId,
        at: [f64; 3],
        rotation: Option<[f32; 2]>,
        turn_riders: bool,
        motion: TeleportMotion,
    ) -> sunrise_game_data::Result<bool> {
        let dest_dim = destination.key.dim;
        let Some(root) = vehicle_id(target) else {
            return Ok(false);
        };
        self.in_target_level(lp, target, |game, lp| {
            let source = lp.common.lv.dim();
            if source == dest_dim {
                return Ok(false);
            }
            // Refused passengers are dismounted and remain in the source level.
            if !game.tree_may_travel(lp, root, dest_dim) {
                return Ok(true);
            }
            // The destination was admitted at the ingress: check it before changing or removing any entity.
            game.destination_enterable(lp, destination)?;
            if game.general_transfer_conflicts(lp, root, dest_dim) {
                return Err(
                    "a travelling general entity UUID is already in the destination".into(),
                );
            }
            if lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .any(|m| m.core.id == root && m.extra.mount.is_some())
            {
                game.dismount_mob(lp, root);
            }
            if let Some(mount) = game.general_row(&lp.common, root).and_then(|row| row.mount) {
                game.dismount_general(lp, root, mount);
                if game
                    .general_row(&lp.common, root)
                    .is_none_or(|row| row.mount.is_some())
                {
                    return Ok(false);
                }
            }
            game.prepare_vehicle_transition(lp, root);
            let kept = match motion {
                TeleportMotion::Keep => game.transition_motion(lp, target),
                TeleportMotion::Stop => None,
            };
            let from = if let Target::General(id) = target {
                let to = Vec3::new(at[0], at[1], at[2]);
                game.teleport_riders_first(
                    lp,
                    target,
                    to,
                    [false; 3],
                    rotation.filter(|_| turn_riders),
                );
                let row = lp
                    .common
                    .lv
                    .entities
                    .general
                    .rows
                    .iter_mut()
                    .find(|row| row.core.id == id)
                    .ok_or("missing general vehicle")?;
                let before = row.core.position;
                row.core.position = to;
                row.previous = to;
                if let Some([yaw, pitch]) = rotation {
                    if yaw.is_finite() {
                        row.rotation[0] = yaw;
                    }
                    if let Some(pitch) = absolute_pitch(pitch) {
                        row.rotation[1] = pitch;
                    }
                }
                if kept.is_none() {
                    row.core.velocity = Vec3::ZERO;
                }
                Some([before.x, before.y, before.z])
            } else {
                game.place_teleport_in_level(lp, target, at, rotation, [false; 3], turn_riders)
            };
            if let Some(from) = from
                && game.options.dedicated.is_some()
            {
                game.native_entity_teleport(lp, lp.common.lv.dim().id(), root, from, at);
            }
            match kept {
                Some(kept) => game.restore_transition_motion(lp, target, kept),
                None => game.teleport_stops(lp, target),
            }
            let tree = game.vehicle_tree_ids(lp, root);
            let tag = game
                .vehicle_tree_nbt_for(lp, root, true)
                .ok_or("missing vehicle tree")?;
            let state = game
                .capture_vehicle_tree_state(lp, root)
                .ok_or("missing vehicle object state")?;
            let mut players = Vec::new();
            // A command runs with its source player swapped out of the hub.
            if lp.common.pl.riding.is_some_and(|id| tree.contains(&id))
                && let (Some(conn), Some(player)) = (
                    game.server.players.actor_conn(),
                    lp.common.pl.player.as_ref(),
                )
            {
                players.push((
                    conn,
                    [player.position.x, player.position.y, player.position.z],
                    [lp.common.pl.yaw, lp.common.pl.pitch],
                    lp.common.pl.riding.unwrap(),
                ));
            }
            if let Some(host) = game.server.lan.as_ref() {
                let records = crate::game::server_side::players::ServerPlayersRef::new(
                    &game.server.players,
                    &lp.common.pl,
                    &lp.pl,
                );
                for guest in host
                    .hub
                    .guests
                    .iter()
                    .filter_map(|g| sunrise_sim::lan::GuestRead::of(g, &records))
                {
                    if Some(guest.conn) != game.server.players.actor_conn()
                        && guest.body.vehicle.is_some_and(|id| tree.contains(&id))
                    {
                        players.push((
                            guest.conn,
                            guest.position(),
                            [guest.body.yaw, guest.body.pitch],
                            guest.body.vehicle.unwrap(),
                        ));
                    }
                }
            }
            game.extract_vehicle_rows_for_reconstruction(lp, tree);
            game.native_leaves_flush(lp);
            game.run_in_level_exact(lp, destination, |g, lp| -> sunrise_game_data::Result<()> {
                // restoreFrom reloads saved state into fresh entities, rather than
                // retaining navigation paths or goals from the old level.
                let restored_objects = g
                    .restore_vehicle_tree_state(lp, tag, state)
                    .ok_or("could not restore vehicle tree")?;
                // AbstractHorse.addPassenger snaps a reattached passenger to the
                // new horse's getViewYRot(0) / getViewXRot(0). A fresh living
                // entity's previous head yaw is still zero, before its first tick.
                let new_root = restored_objects.root;
                let mounts: Vec<_> = g
                    .mob_objects(lp)
                    .map(|m| (m.core.id, m.extra.mount))
                    .collect();
                let restored = super::persist::vehicle_tree(new_root, &mounts);
                let horses: Vec<_> = g
                    .mob_objects(lp)
                    .filter(|m| restored.contains(&m.core.id) && is_horse(m.species()))
                    .map(|m| (m.core.id, m.head_pitch))
                    .collect();
                for (horse, pitch) in horses {
                    for id in g.mob_passenger_ids(lp, horse) {
                        let Some(rider) = g.mob_object_mut(lp, id) else {
                            continue;
                        };
                        rider.yaw = 0.0;
                        rider.previous_yaw = 0.0;
                        rider.head_pitch = pitch;
                        rider.previous_head_pitch = pitch;
                    }
                }
                for (conn, at, rotation, mount) in players {
                    let vehicle = restored_objects.by_source.get(&mount).copied();
                    match g.level_teleport(
                        lp,
                        conn,
                        destination,
                        at,
                        Some(rotation),
                        motion,
                        vehicle,
                    ) {
                        Some(teleport) => g.server.level_teleports.push(teleport),
                        None => log::warn!("rider {conn} has no level to teleport from"),
                    }
                }
                g.native_joins_flush(lp, false, 0);
                Ok(())
            })
            .map_err(|e| format!("could not enter the destination level: {e:?}"))??;
            Ok(true)
        })
        .unwrap_or(Ok(false))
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

    /// Whether the vehicle `root` and the server players riding it (or what it
    /// carries) may all travel to `destination` by a teleport
    /// (`entity_travel_to_dimension`).
    fn tree_may_travel(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
        destination: super::Dim,
    ) -> bool {
        self.entity_may_travel(
            lp,
            root,
            destination,
            super::server_travel::TravelCause::Teleport,
        )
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
                if let Some(f) = lp
                    .common
                    .lv
                    .entities
                    .item_frames
                    .iter_mut()
                    .find(|f| f.id == id)
                {
                    f.pos = pos;
                }
            }
            Target::Painting(id) => {
                if let Some(p) = lp
                    .common
                    .lv
                    .entities
                    .paintings
                    .iter_mut()
                    .find(|p| p.id == id)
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
        let (Some(id), Some(at)) = (vehicle_id(t), self.target_position(lp, t)) else {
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
        if let Some(m) = self.common.mob_object(&lp.common, id) {
            return Some(Pose {
                position: m.core.position,
                rotation: [m.yaw, m.head_pitch],
            });
        }
        let row = lp
            .common
            .lv
            .entities
            .general
            .rows
            .iter()
            .find(|r| r.core.id == id)?;
        Some(Pose {
            position: row.core.position,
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
        if let Some(m) = self.mob_object_mut(lp, id) {
            let from = m.core.position;
            sunrise_sim::mobs::living::teleports::snap_to(m, transition.position_for(from));
            m.core.velocity = transition.velocity_for(m.core.velocity);
            carried = Some((from, m.core.position));
            if let Some([yaw, pitch]) = transition.rotation_for([m.yaw, m.head_pitch]) {
                m.yaw = yaw;
                m.body_yaw = yaw;
                m.head_yaw = yaw;
                m.head_pitch = pitch;
                m.previous_yaw = yaw;
                m.previous_head_pitch = pitch;
            }
        } else if let Some(row) = lp
            .common
            .lv
            .entities
            .general
            .rows
            .iter_mut()
            .find(|row| row.core.id == id)
        {
            let from = row.core.position;
            row.core.position = transition.position_for(from);
            row.previous = row.core.position;
            row.core.velocity = transition.velocity_for(row.core.velocity);
            if let Some(rotation) = transition.rotation_for(row.rotation) {
                row.rotation = rotation;
            }
            row.previous_rotation = row.rotation;
            carried = Some((from, row.core.position));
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
        let seated = lp.common.pl.riding;
        if seated == Some(vehicle)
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
            let rides = if acting == Some(conn) {
                seated
            } else {
                players.body_view(key).and_then(|b| b.vehicle)
            };
            if rides != Some(vehicle) {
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
        let Some(id) = vehicle_id(t) else {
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
                if let Some(m) = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter_mut()
                    .find(|m| m.core.id == id)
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
                }
            }
            Target::Other(id) => {
                if let Some(i) = lp.lv.others.0.iter().position(|e| e.id == id) {
                    lp.lv.others.0.update(i, |o| {
                        if yaw.is_finite() {
                            o.yaw = yaw;
                        }
                        if let Some(pitch) = pitch {
                            o.pitch = pitch;
                        }
                    });
                }
            }
            Target::Stand(id) => {
                if let Some(a) = lp
                    .common
                    .lv
                    .entities
                    .armor_stands
                    .iter_mut()
                    .find(|a| a.core.id == id)
                {
                    a.set_rotation([yaw, pitch.unwrap_or(a.pitch)]);
                }
            }
            Target::Boat(id) if yaw.is_finite() => {
                if let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .boats
                    .iter()
                    .position(|b| b.core.id == id)
                {
                    lp.common.lv.entities.boats.update(i, |b| {
                        b.yaw = yaw;
                        if let Some(pitch) = pitch {
                            b.pitch = pitch;
                        }
                        // forceSetRotation ends with setOldRot.
                        b.previous_yaw = b.yaw;
                    });
                }
            }
            Target::Cart(id) if yaw.is_finite() => {
                if let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .position(|c| c.core.id == id)
                {
                    lp.common.lv.entities.carts.update(i, |c| {
                        c.yaw = yaw;
                        if let Some(pitch) = pitch {
                            c.pitch = pitch;
                        }
                        // forceSetRotation ends with setOldRot.
                        c.previous_yaw = c.yaw;
                        c.previous_pitch = c.pitch;
                    });
                }
            }
            Target::Fangs(id) if yaw.is_finite() => {
                if let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .fangs
                    .list
                    .iter()
                    .position(|e| e.id == id)
                {
                    lp.common.lv.entities.fangs.list.update(i, |f| {
                        f.yaw = yaw;
                    });
                }
            }
            Target::Bolt(id) => {
                if let Some(i) = lp.common.lv.entities.bolts.iter().position(|e| e.id == id) {
                    lp.common.lv.entities.bolts.update(i, |b| {
                        if yaw.is_finite() {
                            b.rotation[0] = yaw;
                        }
                        if let Some(pitch) = pitch {
                            b.rotation[1] = pitch;
                        }
                    });
                }
            }
            _ => {}
        }
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
