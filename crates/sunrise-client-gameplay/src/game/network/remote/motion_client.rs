pub(in crate::game::client_side) use super::movement::stepped_move;
use super::*;
use sunrise_gameplay_common::game::entity::Entity;
use sunrise_gameplay_common::game::remote::set_mob_rotation;
#[cfg(feature = "client")]
use {
    super::super::replica_facts::ReplicaFacts,
    mod_api::EntityId,
    sunrise_core::geometry::Aabb,
    sunrise_level::collisions::{EntityCollisions, SceneCollisions, no_collision_with_context},
    sunrise_sim::{
        entity_solids::{Mover as SolidRule, Solids},
        lan::track::settings::settings_for_kind,
        mobs::MobEntityMut,
        store::{base::EntityBase, key::EntityKey, occupant::ClientOccupant},
    },
    sunrise_world::linear_interpolation::LinearInterpolation,
};

/// `Entity::setXRot`: `Math.clamp(xRot % 360.0F, -90.0F, 90.0F)`.
#[cfg(feature = "client")]
pub(super) fn clamp_pitch(pitch: f32) -> f32 {
    (pitch % 360.0).clamp(-90.0, 90.0) // fallback: Entity.setXRot clamps a pitch, it is not a wire id
}

/// What one packet or interpolation step changes on a replica's base row.
#[cfg(feature = "client")]
#[derive(Default)]
struct Motion {
    position: Option<Vec3>,
    rotation: Option<(f32, f32)>,
    velocity: Option<Vec3>,
    on_ground: Option<bool>,
}

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// Writes `motion` onto the replica's base through the store's one edit path.
    fn write_replica_motion(&mut self, key: EntityKey, motion: Motion) {
        let mut edit = self.client.replica_store.edit();
        if let Some(at) = motion.position {
            edit.set_position(ClientOccupant(key), at);
        }
        if let Some((mut live, _)) = edit.turn_view(key) {
            if let Some((yaw, pitch)) = motion.rotation {
                live.set_rotation(yaw, pitch);
            }
            if let Some(velocity) = motion.velocity {
                live.set_velocity(velocity);
            }
            if let Some(on_ground) = motion.on_ground {
                live.set_on_ground(on_ground);
            }
        }
        edit.commit();
    }
    /// The replica's current pose as its stepped interpolation sees it.
    fn replica_pos_rot(&self, key: EntityKey) -> Option<PosRot> {
        let base = self.client.replica_store.view().base(key)?;
        Some(PosRot {
            position: base.position().components(),
            yaw: base.yaw,
            pitch: base.pitch,
        })
    }
    /// Starts or updates linear interpolation on `key` from `entity`.
    fn interpolate_replica_linear(
        &mut self,
        key: EntityKey,
        entity: PosRot,
        position: Option<[f64; 3]>,
        rotation: Option<(f32, f32)>,
    ) {
        if let Some(pose) = self.client.replicas.live_pose_mut(key) {
            pose.linear
                .get_or_insert_with(LinearInterpolation::default)
                .interpolate_to(entity, position, rotation);
        }
    }
    /// The entity type tags `Entity.setOnGround`'s support scan reads.
    fn ground_tags(&self) -> &sunrise_items::items::EntityTypeTags {
        &self
            .common
            .server_items
            .as_deref()
            .unwrap_or_else(|| self.common.res.items())
            .entity_type_tags
    }
    /// Sets the replica's previous pose, which a snap makes the frame's start.
    fn set_replica_old_pose(&mut self, key: EntityKey, old: PosRot) {
        if let Some(pose) = self.client.replicas.live_pose_mut(key) {
            pose.old_pos = Vec3::new(old.position[0], old.position[1], old.position[2]);
            pose.old_yaw = old.yaw;
            pose.old_pitch = old.pitch;
        }
    }
    /// Whether a `NO_OP`-interpolated entity snaps its old pose on this packet.
    fn is_no_op_snap(&self, key: EntityKey, at: Vec3, packet: MovePacket) -> bool {
        match packet {
            MovePacket::PositionSyncSnap => true,
            MovePacket::Teleport | MovePacket::PositionSync => self
                .client
                .replica_store
                .view()
                .base(key)
                .is_some_and(|base| {
                    let d = at.subtract(base.position());
                    d.x * d.x + d.y * d.y + d.z * d.z > 4096.0
                }),
            MovePacket::Move => false,
        }
    }
    /// Updates `LivePose.old_*` after a `NO_OP` move/teleport snap.
    fn snap_no_op_old_pose(&mut self, key: EntityKey, snap: bool, snap_old: Option<PosRot>) {
        if snap && let Some(now) = self.replica_pos_rot(key) {
            let old = snap_old.map_or(now, |old| PosRot {
                pitch: clamp_pitch(old.pitch),
                ..old
            });
            self.set_replica_old_pose(key, old);
        }
    }
    /// `SteppedInterpolationHandler.doInterpolate`'s `setPos` and `setRot` on a mob, its yaw kept continuous and its pitch clamped.
    fn place_mob(&mut self, key: EntityKey, m: &mut Mob, at: PosRot) -> PosRot {
        set_mob_rotation(m, at.yaw, at.pitch);
        let placed = PosRot {
            position: at.position,
            yaw: m.yaw,
            pitch: m.head_pitch,
        };
        self.write_replica_motion(
            key,
            Motion {
                position: Some(Vec3::new(at.position[0], at.position[1], at.position[2])),
                rotation: Some((placed.yaw, placed.pitch)),
                ..Motion::default()
            },
        );
        placed
    }
    /// `LivingEntity`'s `SteppedInterpolationHandler` for a move packet to `position`: where `key`'s replica is put at once, if anywhere.
    fn stepped_replica_move(
        &mut self,
        key: EntityKey,
        base: &EntityBase,
        (packet, position): (MovePacket, [f64; 3]),
        (path, rotation): (Option<Path>, Option<(f32, f32)>),
    ) -> Option<PosRot> {
        let entity = PosRot {
            position: base.position().components(),
            yaw: base.yaw,
            pitch: base.pitch,
        };
        let interval = settings_for_kind(base.kind).1;
        self.client.replicas.live_pose_mut(key).and_then(|pose| {
            let handler = pose
                .stepped
                .get_or_insert_with(|| SteppedInterpolation::new(interval as i32));
            stepped_move(handler, packet, entity, position, path, rotation)
        })
    }
    /// The vehicle this client's player directly controls and moves.
    pub fn driven_mount_key(&self) -> Option<EntityKey> {
        let (local, _) = self.client.replicas.local()?;
        let facts = ReplicaFacts::new(&self.client.replicas, &self.client.endpoint_facts);
        self.client
            .replica_store
            .view()
            .riding()
            .direct_controlled_vehicle(ClientOccupant(local), &facts)
            .map(ClientOccupant::key)
            .filter(|&vehicle| self.controls_vehicle(vehicle))
    }
    /// `handleMoveVehicle`'s `getInterpolation().cancel()` for the mount this client steers.
    pub(in crate::game::client_side) fn cancel_driven_mount_interpolation(&mut self, id: u32) {
        if let Some(key) = self.client.replicas.key_by_wire_i32(id as i32)
            && let Some(handler) = self
                .client
                .replicas
                .live_pose_mut(key)
                .and_then(|pose| pose.stepped.as_mut())
        {
            handler.cancel();
        }
    }
    /// `Entity.getClientPositionAndRotation` of the mount this client steers: while an interpolation runs, where it is going.
    #[allow(dead_code)]
    pub(in crate::game::client_side) fn driven_mount_heading(
        &self,
        key: EntityKey,
    ) -> Option<PosRot> {
        let at = self.replica_pos_rot(key)?;
        Some(
            self.client
                .replicas
                .live_pose(key)
                .and_then(|pose| pose.stepped.as_ref())
                .map_or(at, |handler| handler.heading(at)),
        )
    }
    /// `getEntityCollisions` for a mob mount: the solid mobs outside its own riding stack.
    fn mount_solid_boxes(
        &self,
        lp: &crate::game::ClientTurn,
        key: EntityKey,
        happy_ghast: bool,
    ) -> Vec<Aabb> {
        let riding = self.client.replica_store.view().riding();
        let stack = riding.root_of(ClientOccupant(key));
        let wire = self
            .client
            .replicas
            .wire_of_key(key)
            .map_or(0, EntityId::get);
        let mount = riding
            .vehicle_of(ClientOccupant(key))
            .and_then(|vehicle| self.client.replicas.wire_of_key(vehicle.key()))
            .map(EntityId::get);
        let solids = Solids::new(
            SolidRule::Mob {
                id: wire,
                happy_ghast,
                mount,
            },
            None,
        );
        let view = self.client.replica_store.view();
        let rides = self.mob_rides();
        lp.common
            .lv
            .bodies
            .mobs
            .iter()
            .filter(|&(other, m)| {
                riding.root_of(ClientOccupant(other)) != stack && solids.takes(m.solid_kind())
            })
            .filter_map(|(other, m)| {
                let synced = sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, other)?;
                Some(m.solid_candidate(view.base(other)?, synced, &rides))
            })
            .filter(|candidate| solids.accepts(candidate, || None))
            .map(|candidate| candidate.bounds)
            .collect()
    }
    /// `Entity.commonTick` for the mount this client steers: an interpolation it had going runs on, its target carried along by the mount's own moves where the mount fits (`noCollision` with the mount's own context, rider exclusions and the border); returns the pose before the step, which `drive_mount` puts back as the old pose.
    pub(in crate::game::client_side) fn interpolate_driven_mount(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        key: EntityKey,
    ) -> Option<(Vec3, f32, f32)> {
        let wire = self.client.replicas.wire_of_key(key)?.get();
        let entity = self.replica_pos_rot(key)?;
        let happy_ghast =
            lp.common.lv.bodies.mobs.get(key)?.species() == sunrise_sim::mobs::Species::HappyGhast;
        let boxes = self.mount_solid_boxes(lp, key, happy_ghast);
        let tags = &self
            .common
            .server_items
            .as_deref()
            .unwrap_or_else(|| self.common.res.items())
            .entity_type_tags;
        let handler = self.client.replicas.live_pose_mut(key)?.stepped.as_mut()?;
        let m = lp.common.lv.bodies.mobs.get_mut(key)?;
        let world = &lp.common.lv.world;
        let border = lp.common.lv.border.geometry();
        let base = *self.client.replica_store.view().base(key)?;
        handler.follow(entity, |to| {
            let bounds = m.bounds_at(Vec3::new(to[0], to[1], to[2]));
            let (context, subject) = m.support_collision(&base, Some(tags));
            let mut collisions = EntityCollisions::with_border(
                SceneCollisions {
                    world,
                    binding: self.common.collision,
                    subject: Some(subject),
                },
                border,
                [entity.position[0], entity.position[2]],
            );
            collisions.entities = &boxes;
            no_collision_with_context(&mut collisions, bounds, context)
        });
        let before = (
            Vec3::new(entity.position[0], entity.position[1], entity.position[2]),
            m.yaw,
            m.head_pitch,
        );
        let at = handler.interpolate()?;
        let placed = self.place_mob(key, m, at);
        let to = Vec3::new(placed.position[0], placed.position[1], placed.position[2]);
        if to != before.0 {
            let from = before.0;
            self.entity_section_step(lp, wire, [from.x, from.y, from.z], [to.x, to.y, to.z]);
        }
        Some(before)
    }
    /// The mount this client steers teleported to `at` (`moveOrInterpolateTo`): it eases there over its type's update interval.
    pub(in crate::game::client_side) fn interpolate_driven_mount_to(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        key: EntityKey,
        at: PosRot,
    ) {
        let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
            return;
        };
        let Some(entity) = self.replica_pos_rot(key) else {
            return;
        };
        let Some(kind) = self.client.replica_store.view().base(key).map(|b| b.kind) else {
            return;
        };
        let Some(pose) = self.client.replicas.live_pose_mut(key) else {
            return;
        };
        let interval = settings_for_kind(kind).1;
        let handler = pose
            .stepped
            .get_or_insert_with(|| SteppedInterpolation::new(interval as i32));
        if let Start::Snap(to) = handler.interpolate_to(
            entity,
            Some(Path::Linear(at.position)),
            Some((at.yaw, at.pitch)),
        ) {
            let placed = self.place_mob(key, m, to);
            m.previous = Vec3::new(placed.position[0], placed.position[1], placed.position[2]);
            m.previous_yaw = placed.yaw;
            m.previous_head_pitch = placed.pitch;
            self.set_replica_old_pose(key, placed);
        }
    }
    /// A move packet for entity `id`: to the end of `path` (None: a rotation alone), turned to `rotation` if it has one; `packet` says whether a living entity more than 64 blocks away is put there at once (its `snaps`).
    pub(in crate::game) fn move_entity(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        path: Option<Path>,
        rotation: Option<(f32, f32)>,
        on_ground: bool,
        packet: MovePacket,
    ) {
        self.move_entity_with_old(lp, id, path, rotation, on_ground, packet, None);
    }
    /// `Entity.lerpMotion` (and `recreateFromPacket`'s motion) for the entities whose own tick moves them on a client: dropped items, experience orbs, falling blocks and primed TNT.
    pub(in crate::game::client_side) fn remote_motion(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        velocity: [f64; 3],
    ) {
        self.remote_dragon_motion(lp, id, velocity);
        let v = Vec3::new(velocity[0], velocity[1], velocity[2]);
        let key = self.client.replicas.key_by_wire_i32(id);
        let bodies = &lp.common.lv.bodies;
        if let Some(key) = key.filter(|&k| {
            bodies.mobs.contains(k)
                || bodies.items.contains(k)
                || bodies.falling.contains(k)
                || bodies.tnts.contains(k)
                || bodies.orbs.contains(k)
                || bodies.carts.contains(k)
                || bodies.boats.contains(k)
                || bodies.projectiles.contains(k)
                || bodies.tridents.contains(k)
                || bodies.rockets.contains(k)
                || bodies.eyes.contains(k)
        }) {
            self.write_replica_motion(
                key,
                Motion {
                    velocity: Some(v),
                    ..Motion::default()
                },
            );
            if let Some(p) = lp.common.lv.bodies.projectiles.get_mut(key) {
                // AbstractArrow.lerpMotion: the stuck timer restarts, and an arrow the server set moving leaves its block.
                if let Some(st) = p.arrow.as_mut() {
                    st.life = 0;
                    if st.in_ground && v.length_squared() > 0.0 {
                        st.in_ground = false;
                        p.stuck = false;
                    }
                }
            }
            if let Some(t) = lp.common.lv.bodies.tridents.get_mut(key) {
                // AbstractArrow.lerpMotion (ThrownTrident keeps it): `life` restarts, and a trident set moving leaves its block.
                t.life = 0;
                if t.in_ground && v.length_squared() > 0.0 {
                    t.in_ground = false;
                }
            }
        } else {
            self.remote_hook_motion(lp, id as u32, v);
        }
    }

    /// `move_entity` with an explicit old pose (`setValuesFromPositionPacket`'s snapped old pose).
    pub(in crate::game) fn move_entity_with_old(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        path: Option<Path>,
        rotation: Option<(f32, f32)>,
        on_ground: bool,
        packet: MovePacket,
        snap_old: Option<PosRot>,
    ) {
        let key = self.client.replicas.key_by_wire_i32(id);
        // The dragon is drawn from its own state, which tick_remote_dragon eases through its stepped pose; its mob copy draws nothing (#2083).
        let dragon = key.is_some_and(|k| lp.common.lv.bodies.dragons.contains(k));
        let driven =
            key.is_some_and(|k| self.driven_mount_key() == Some(k) || self.controls_boat(k));
        let mob = key.filter(|&k| !dragon && lp.common.lv.bodies.mobs.contains(k));
        let tracked = key
            .and_then(|k| self.client.replicas.live_pose(k))
            .map(|pose| pose.codec_base);
        let current = key
            .and_then(|k| self.client.replica_store.view().base(k))
            .map(EntityBase::position);
        let position = path
            .as_ref()
            .map(Path::end)
            .or_else(|| tracked.or(current).map(|at| at.components()))
            .unwrap_or([0.0; 3]);
        let at = Vec3::new(position[0], position[1], position[2]);
        if self.client.remote.is_some() {
            if path.is_some()
                && let Some(pose) = key.and_then(|k| self.client.replicas.live_pose_mut(k))
            {
                pose.codec_base = at;
            }
            // Authoritative client mounts/boats keep their own position and interpolation.
            if driven {
                return;
            }
            // The dragon's SteppedInterpolationHandler is read by its own tick (`tick_remote_dragon`).
            if let Some(key) = key.filter(|_| dragon)
                && let Some(base) = self.client.replica_store.view().base(key).copied()
            {
                let stepped =
                    self.stepped_replica_move(key, &base, (packet, position), (path, rotation));
                if let Some(to) = stepped {
                    let to_pos = Vec3::new(to.position[0], to.position[1], to.position[2]);
                    let to_pitch = clamp_pitch(to.pitch);
                    let to_pose = PosRot {
                        position: to.position,
                        yaw: to.yaw,
                        pitch: to_pitch,
                    };
                    self.write_replica_motion(
                        key,
                        Motion {
                            position: Some(to_pos),
                            rotation: Some((to.yaw, to_pitch)),
                            ..Motion::default()
                        },
                    );
                    let old = snap_old.map_or(to_pose, |old| PosRot {
                        pitch: clamp_pitch(old.pitch),
                        ..old
                    });
                    self.set_replica_old_pose(key, old);
                    if let Some(d) = lp.common.lv.bodies.dragons.get_mut(key) {
                        d.position = to_pos;
                        d.yaw = to.yaw;
                        d.pitch = to_pitch;
                        d.previous = Vec3::new(old.position[0], old.position[1], old.position[2]);
                        d.previous_yaw = old.yaw;
                    }
                    self.common.place_dragon_parts(&mut lp.common);
                    if let Some(d) = lp.common.lv.bodies.dragons.get_mut(key) {
                        for part in &mut d.parts {
                            part.1 = part.0;
                        }
                    }
                }
                return;
            }
            if let Some(key) = mob
                && let Some(base) = self.client.replica_store.view().base(key).copied()
                && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
            {
                // Shulker uses NO_OP interpolation: setPos immediately, keeping old block.
                if m.species() == sunrise_sim::mobs::Species::Shulker {
                    let snap = self.is_no_op_snap(key, at, packet);
                    if let Some(pose) = self.client.replicas.live_pose_mut(key) {
                        pose.stepped = None;
                    }
                    let mut moved = base;
                    if path.is_some() && packet == MovePacket::PositionSyncSnap {
                        // `snapTo` of a non-ticking sync is `setPosRaw`: no block centring and no slide.
                        self.write_replica_motion(
                            key,
                            Motion {
                                position: Some(at),
                                ..Motion::default()
                            },
                        );
                        moved = self
                            .client
                            .replica_store
                            .view()
                            .base(key)
                            .copied()
                            .unwrap_or(moved);
                    } else if path.is_some() {
                        sunrise_sim::mobs::shulker::client_set_pos(
                            m,
                            &mut moved,
                            position[0],
                            position[1],
                            position[2],
                        );
                        if moved.position() != base.position() {
                            self.write_replica_motion(
                                key,
                                Motion {
                                    position: Some(moved.position()),
                                    ..Motion::default()
                                },
                            );
                        }
                    }
                    if let Some((yaw, pitch)) = rotation {
                        set_mob_rotation(m, yaw, pitch);
                        self.write_replica_motion(
                            key,
                            Motion {
                                rotation: Some((m.yaw, m.head_pitch)),
                                ..Motion::default()
                            },
                        );
                    }
                    if snap {
                        let placed = PosRot {
                            position: moved.position().components(),
                            yaw: m.yaw,
                            pitch: m.head_pitch,
                        };
                        let old = snap_old.map_or(placed, |old| PosRot {
                            pitch: clamp_pitch(old.pitch),
                            ..old
                        });
                        m.previous = Vec3::new(old.position[0], old.position[1], old.position[2]);
                        m.previous_yaw = old.yaw;
                        m.previous_head_pitch = old.pitch;
                        self.set_replica_old_pose(key, old);
                    } else if moved.position() != base.position()
                        && m.previous == moved.position()
                        && let Some(pose) = self.client.replicas.live_pose_mut(key)
                    {
                        pose.old_pos = moved.position();
                    }
                    let Some(synced) =
                        sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, key)
                    else {
                        return;
                    };
                    let _ = MobEntityMut {
                        mob: &mut *m,
                        synced,
                    }
                    .update_retained_ground(
                        &moved,
                        &lp.common.lv.world,
                        self.common.collision,
                        self.ground_tags(),
                        on_ground,
                        None,
                    );
                    return;
                }
                // LivingEntity SteppedInterpolationHandler over its type's update interval.
                let stepped =
                    self.stepped_replica_move(key, &base, (packet, position), (path, rotation));
                if let Some(to) = stepped {
                    let placed = self.place_mob(key, m, to);
                    let old = snap_old.map_or(placed, |old| PosRot {
                        pitch: clamp_pitch(old.pitch),
                        ..old
                    });
                    m.previous = Vec3::new(old.position[0], old.position[1], old.position[2]);
                    m.previous_yaw = old.yaw;
                    m.previous_head_pitch = old.pitch;
                    self.set_replica_old_pose(key, old);
                }
                // ClientPacketListener sets onGround after moving or queuing interpolation.
                if let Some(now) = self.client.replica_store.view().base(key).copied() {
                    let Some(synced) =
                        sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, key)
                    else {
                        return;
                    };
                    let _ = MobEntityMut {
                        mob: &mut *m,
                        synced,
                    }
                    .update_retained_ground(
                        &now,
                        &lp.common.lv.world,
                        self.common.collision,
                        self.ground_tags(),
                        on_ground,
                        None,
                    );
                }
                return;
            }
            // Armor stands use the same stepped handler in `tick_remote_entities`.
            if let Some(key) = key
                && let Some(base) = self.client.replica_store.view().base(key).copied()
                && let Some(a) = lp.common.lv.bodies.armor_stands.get_mut(key)
            {
                let stepped =
                    self.stepped_replica_move(key, &base, (packet, position), (path, rotation));
                if let Some(to) = stepped {
                    let pos = Vec3::new(to.position[0], to.position[1], to.position[2]);
                    let pitch = a.snap(pos, to.yaw, to.pitch);
                    self.write_replica_motion(
                        key,
                        Motion {
                            position: Some(pos),
                            rotation: Some((to.yaw, pitch)),
                            ..Motion::default()
                        },
                    );
                    let old = snap_old.map_or(PosRot { pitch, ..to }, |old| PosRot {
                        pitch: clamp_pitch(old.pitch),
                        ..old
                    });
                    if snap_old.is_some() {
                        a.previous = Vec3::new(old.position[0], old.position[1], old.position[2]);
                        a.previous_yaw = old.yaw;
                        a.previous_pitch = old.pitch;
                    }
                    self.set_replica_old_pose(key, old);
                }
                if let Some(now) = self.client.replica_store.view().base(key).copied() {
                    let _ = a.update_retained_ground(
                        &now,
                        &lp.common.lv.world,
                        self.common.collision,
                        self.ground_tags(),
                        on_ground,
                        None,
                    );
                }
                return;
            }
            // Interaction keeps NO_OP interpolation: the server's position replaces its own at once.
            if self.side_move_remote_interaction(
                id,
                position,
                path.is_some(),
                rotation,
                packet,
                snap_old,
            ) {
                return;
            }
            // Projectiles keep Entity's NO_OP InterpolationHandler: placed at once, flown on by `tick_remote_projectiles`.
            if let Some(key) = key
                && let Some(p) = lp.common.lv.bodies.projectiles.get_mut(key)
            {
                let snap = self.is_no_op_snap(key, at, packet);
                let rot = rotation.map(|(yaw, pitch)| (yaw, clamp_pitch(pitch)));
                if let Some((yaw, pitch)) = rot {
                    p.yaw = yaw;
                    p.pitch = pitch;
                }
                self.write_replica_motion(
                    key,
                    Motion {
                        position: path.is_some().then_some(at),
                        rotation: rot,
                        ..Motion::default()
                    },
                );
                self.snap_no_op_old_pose(key, snap, snap_old);
                return;
            }
            // EyeOfEnder keeps Entity's NO_OP InterpolationHandler too: placed at once, flown on by `tick_remote_eyes`.
            if let Some(key) = key.filter(|&k| lp.common.lv.bodies.eyes.contains(k)) {
                self.write_replica_motion(
                    key,
                    Motion {
                        position: path.is_some().then_some(at),
                        rotation,
                        ..Motion::default()
                    },
                );
                return;
            }
            // A fishing hook keeps a LinearInterpolationHandler: eased towards the update over three ticks (`tick_remote_hooks`).
            if path.is_some() {
                let own = self
                    .client_own_profile_uuid()
                    .and_then(|owner| self.common.own_hook(&lp.common, owner))
                    .map(|(own, _)| own);
                if let Some(key) = key.filter(|&key| Some(key) == own)
                    && let Some(at) = self
                        .client
                        .replica_store
                        .view()
                        .base(key)
                        .map(EntityBase::position)
                    && let Some(h) = lp.common.lv.bodies.hooks.get_mut(key)
                {
                    h.move_to(at, position, on_ground);
                    return;
                }
                if self.client_move_remote_hook(lp, id as u32, position, on_ground) {
                    return;
                }
            }
            // A thrown trident is an arrow: placed at once, flown on by its tick.
            if let Some(key) = key
                && let Some(t) = lp.common.lv.bodies.tridents.get_mut(key)
            {
                if let Some((yaw, pitch)) = rotation {
                    t.yaw = yaw;
                    t.pitch = pitch;
                }
                self.write_replica_motion(
                    key,
                    Motion {
                        position: path.is_some().then_some(at),
                        rotation,
                        ..Motion::default()
                    },
                );
                return;
            }
            // So does a firework rocket: its own tick flies it on.
            if path.is_some()
                && let Some(key) = key.filter(|&k| lp.common.lv.bodies.rockets.contains(k))
            {
                self.write_replica_motion(
                    key,
                    Motion {
                        position: Some(at),
                        ..Motion::default()
                    },
                );
                return;
            }
            // EndCrystal has no interpolation handler: the server's position replaces its own at once.
            if let Some(key) = key
                && let Some(c) = lp.common.lv.bodies.crystals.get_mut(key)
            {
                let snap = self.is_no_op_snap(key, at, packet);
                self.write_replica_motion(
                    key,
                    Motion {
                        position: path.is_some().then_some(at),
                        rotation: rotation.map(|(yaw, pitch)| (yaw, clamp_pitch(pitch))),
                        ..Motion::default()
                    },
                );
                if path.is_some() {
                    c.position = at;
                }
                if snap {
                    self.snap_no_op_old_pose(key, true, snap_old);
                    if let Some(live) = self.client.replicas.live_pose(key) {
                        c.previous = live.old_pos;
                    }
                }
                return;
            }
            // AreaEffectCloud keeps Entity's NO_OP InterpolationHandler: sync EntityBase and RemoteCloud.at.
            if self.client.remote_clouds.iter().any(|c| c.id == id as u32) {
                let mut synced_at = path.is_some().then_some(position);
                if let Some(key) = key {
                    let snap = self.is_no_op_snap(key, at, packet);
                    self.write_replica_motion(
                        key,
                        Motion {
                            position: path.is_some().then_some(at),
                            rotation: rotation.map(|(yaw, pitch)| (yaw, clamp_pitch(pitch))),
                            ..Motion::default()
                        },
                    );
                    if let Some(pos) = self
                        .client
                        .replica_store
                        .view()
                        .base(key)
                        .map(EntityBase::position)
                    {
                        synced_at = Some(pos.components());
                    }
                    self.snap_no_op_old_pose(key, snap, snap_old);
                }
                if let Some(pos) = synced_at
                    && let Some(c) = self
                        .client
                        .remote_clouds
                        .iter_mut()
                        .find(|c| c.id == id as u32)
                {
                    c.at = pos;
                }
                return;
            }
            // ItemEntity, FallingBlockEntity and PrimedTnt keep Entity's NO_OP InterpolationHandler: placed at once, moved on by their own tick between updates.
            if let Some(key) = key
                && let Some(d) = lp.common.lv.bodies.items.get_mut(key)
            {
                d.ground.on_ground = on_ground;
                self.write_replica_motion(
                    key,
                    Motion {
                        position: Some(at),
                        on_ground: Some(on_ground),
                        ..Motion::default()
                    },
                );
                return;
            }
            if let Some(key) = key.filter(|&k| lp.common.lv.bodies.falling.contains(k)) {
                let snap = self.is_no_op_snap(key, at, packet);
                self.write_replica_motion(
                    key,
                    Motion {
                        position: path.is_some().then_some(at),
                        rotation: rotation.map(|(yaw, pitch)| (yaw, clamp_pitch(pitch))),
                        ..Motion::default()
                    },
                );
                self.snap_no_op_old_pose(key, snap, snap_old);
                return;
            }
            if let Some(key) = key
                && let Some(t) = lp.common.lv.bodies.tnts.get_mut(key)
            {
                t.ground.on_ground = on_ground;
                self.write_replica_motion(
                    key,
                    Motion {
                        position: Some(at),
                        on_ground: Some(on_ground),
                        ..Motion::default()
                    },
                );
                return;
            }
            // ExperienceOrb.createInterpolationHandler is a LinearInterpolationHandler: the correction is spread over 3 ticks (`tick_remote_entities`) while `ExperienceOrb.tick` keeps moving it.
            if let Some(key) = key
                && let Some(o) = lp.common.lv.bodies.orbs.get_mut(key)
            {
                o.ground.on_ground = on_ground;
                self.write_replica_motion(
                    key,
                    Motion {
                        on_ground: Some(on_ground),
                        ..Motion::default()
                    },
                );
                if self.client.remote.is_some()
                    && let Some(entity) = self.replica_pos_rot(key)
                {
                    self.interpolate_replica_linear(
                        key,
                        entity,
                        path.is_some().then_some(position),
                        None,
                    );
                }
                return;
            }
            let has_cart_lerp = key.is_some_and(|k| self.client.replicas.has_cart_lerp(k));
            if has_cart_lerp {
                // A minecart on NewMinecartBehavior keeps Entity's NO_OP InterpolationHandler: a teleport puts it there at once.
                if let Some(key) = key
                    && let Some(c) = lp.common.lv.bodies.carts.get_mut(key)
                {
                    if let Some((yaw, pitch)) = rotation {
                        c.yaw = yaw;
                        c.pitch = pitch;
                    }
                    self.write_replica_motion(
                        key,
                        Motion {
                            position: path.is_some().then_some(at),
                            rotation,
                            ..Motion::default()
                        },
                    );
                }
            } else if !self.side_has_remote_text_display(id)
                && let Some(key) = key
                && self.client.remote.is_some()
            {
                let general = self
                    .client
                    .remote
                    .as_ref()
                    .and_then(|r| r.general.rows.get(&id))
                    .map(|row| PosRot {
                        position: row.position,
                        yaw: row.rotation[0],
                        pitch: row.rotation[1],
                    });
                if let Some(entity) = general.or_else(|| self.replica_pos_rot(key)) {
                    self.interpolate_replica_linear(
                        key,
                        entity,
                        path.is_some().then_some(position),
                        rotation,
                    );
                }
            }
        }
        self.turn_remote_object(lp, id, rotation.map(|(yaw, _)| yaw), on_ground);
        match packet {
            MovePacket::PositionSync | MovePacket::PositionSyncSnap => {
                self.position_sync_display(lp, id, position, rotation);
            }
            MovePacket::Move | MovePacket::Teleport => {
                self.move_display(id, path.is_some().then_some(position), rotation);
            }
        }
        self.turn_remote_projectile(lp, id, rotation);
    }

    /// Vanilla `Entity.canSimulateMovement` on a client: the local player, a vehicle the local player is driving (`AUTHORITATIVE_SIDE`), and every `SERVER_AND_CLIENT` body (items, experience orbs, primed TNT, falling blocks, projectiles, tridents, rockets, fishing hooks, thrown potions, and a dying ender dragon).
    pub(in crate::game) fn client_can_simulate_movement(
        &self,
        lp: &crate::game::ClientTurn,
        entity_id: u32,
    ) -> bool {
        let id = entity_id as i32;
        let Some(remote) = self.client.remote.as_ref() else {
            return false;
        };
        if id == remote.entity_id {
            return true;
        }
        let key = self.client.replicas.key_by_wire_i32(id);
        let bodies = &lp.common.lv.bodies;
        key.is_some_and(|k| {
            self.driven_mount_key() == Some(k)
                || self.controls_boat(k)
                || bodies.items.contains(k)
                || bodies.tnts.contains(k)
                || bodies.falling.contains(k)
                || bodies.orbs.contains(k)
                || bodies.projectiles.contains(k)
                || bodies.tridents.contains(k)
                || bodies.rockets.contains(k)
                || bodies.hooks.contains(k)
                || bodies.dragons.get(k).is_some_and(|d| {
                    d.death_time > 0
                        || !d.alive()
                        || self.client.replica_store.view().body(k).is_some_and(
                            sunrise_sim::store::entity_store::FamilyBody::is_dead_or_dying,
                        )
                })
        })
    }

    /// `Entity.moveOrInterpolateTo` for a client mod (`EntityRef::interpolate_to`): routes to the family's own interpolation handler, falling back to a direct set for families without one; refuses bodies the client simulates (`Entity.canSimulateMovement`), non-finite inputs, stale handles and server-side calls.
    pub(in crate::game) fn entity_interpolate_to(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        entity: mod_api::EntityRef,
        position: [f64; 3],
        rotation: Option<[f32; 2]>,
    ) -> bool {
        if !position.iter().all(|v| v.is_finite())
            || rotation.is_some_and(|[yaw, pitch]| !yaw.is_finite() || !pitch.is_finite())
        {
            return false;
        }
        if self.common.is_logical_server() {
            return false;
        }
        let Ok((_, id)) = self.native_client_entity_context(entity) else {
            return false;
        };
        let entity_id = entity.id().get();
        if self.resident_dragon_part(lp, entity_id).is_some()
            || self.client_can_simulate_movement(lp, entity_id)
            || self.client.tracked_entity(id).is_none()
        {
            return false;
        }
        let on_ground = self.entity_on_ground(lp, entity).unwrap_or(false);
        self.remote_move_entity_and_file(
            lp,
            id,
            Some(Path::Linear(position)),
            rotation.map(|[yaw, pitch]| (yaw, pitch)),
            on_ground,
        );
        true
    }
}

use sunrise_gameplay_common::game::side_ops::player::PlayerSideGameExt as _;

use sunrise_gameplay_common::game::dragon_common::DragonCommonGameExt1 as _;
use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;
use sunrise_gameplay_common::game::native_entity_motion_values::NativeEntityMotionValuesGameExt1 as _;
