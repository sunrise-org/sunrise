//! The one stored pick, refreshed before tick inputs and frame extraction.
use super::*;
use mod_api::CrosshairTarget;
use sunrise_gameplay_common::game::view_vector;
use sunrise_gameplay_common::game::{Dim, commands_common::Target};
use sunrise_sim::store::{column::SlotColumn, key::EntityKey};

#[derive(Default)]
pub struct ClientPick {
    pub ray: Option<([f64; 3], [f64; 3])>,
    pub(in crate::game) epoch: Option<mod_api::WorldEpoch>,
    pub(in crate::game) dimension: Option<Dim>,
    pub(in crate::game) origin: [f64; 3],
    pub(in crate::game) entity_reach: f64,
    pub(in crate::game) result: Option<CrosshairTarget>,
    pub entity_metadata: (bool, bool),
    pub rider_candidates: Vec<sunrise_gameplay_common::game::pick_ray::PickCandidate>,
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::game) test_forced_hit: Option<sunrise_gameplay_common::game::Hit>,
    pub(in crate::game) sections:
        std::cell::RefCell<crate::game::pick_entity::pick_sections::PickSectionStorage>,
    pub(in crate::game) dispatching: bool,
    /// How many picks have been taken.
    pub(in crate::game) taken: u64,
}

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// A window always has a decision, including before the first pick (a miss).
    /// None in the outer option means a server ray or the current pick computation.
    pub(in crate::game) fn cached_entity_pick(
        &self,
        lp: &mut crate::game::ClientTurn,
    ) -> Option<Option<(EntityRef, f64, [f64; 3])>> {
        self.side_uses_stored_pick()
            .then(|| match self.crosshair_target(lp) {
                Some(CrosshairTarget::Entity { entity, point }) => {
                    Some((entity, self.pick_distance(point), point))
                }
                _ => None,
            })
    }

    pub(in crate::game) fn pick_target_live(
        &self,
        lp: &crate::game::ClientTurn,
        result: CrosshairTarget,
    ) -> bool {
        use sunrise_gameplay_common::game::api_values::TryIntoApi;
        match result {
            CrosshairTarget::Block { pos, state, .. } => {
                lp.common
                    .lv
                    .world
                    .block(pos.x, pos.y, pos.z)
                    .try_into_api()
                    .ok()
                    == Some(state)
            }
            CrosshairTarget::Entity { entity, .. } => {
                self.native_client_entity_target(lp, entity).is_some()
            }
            _ => false,
        }
    }

    pub(in crate::game) fn ask_can_rider_interact(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        subject: mod_api::EntityRef,
        allowed: &mut bool,
    ) {
        let mut access = ClientPickEntityAccess {
            at: crate::game::client_side::ClientAt { g: self, lp },
            subject,
        };
        native_can_rider_interact(mod_api::__private::CanRiderInteractCall {
            subject: mod_api::EntityClientScope::new(&mut access),
            allowed,
        });
    }

    pub(in crate::game) fn native_client_pick(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        call: mod_api::__private::ClientPickCall<'_>,
    ) {
        self.fire_client_pick(lp, call);
    }
}

pub(in crate::game) fn native_can_rider_interact(
    call: mod_api::__private::CanRiderInteractCall<'_>,
) {
    crate::game::native_hooks::fire::fire_can_rider_interact(call);
}

pub(in crate::game) struct ResidentClientPickEntity {
    pub(in crate::game) kind: Option<mod_api::EntityTypeKey>,
    pub(in crate::game) position: [f64; 3],
    pub(in crate::game) rotation: [f32; 2],
    pub(in crate::game) uuid: Option<u128>,
}

impl mod_api::ResidentClientEntity for ResidentClientPickEntity {
    fn kind(&self) -> Option<mod_api::EntityTypeKey> {
        self.kind
    }
    fn position(&self) -> [f64; 3] {
        self.position
    }
    fn rotation(&self) -> [f32; 2] {
        self.rotation
    }
    fn uuid(&self) -> Option<u128> {
        self.uuid
    }
}

pub(in crate::game) struct ClientPickEntityAccess<'g, 'w> {
    pub(in crate::game) at: crate::game::client_side::ClientAt<'g, 'w>,
    pub(in crate::game) subject: mod_api::EntityRef,
}

impl mod_api::EntityClientAccess for ClientPickEntityAccess<'_, '_> {
    fn route_kind(&self) -> Option<mod_api::EntityTypeKey> {
        self.at.g.client_pick_route_kind(&*self.at.lp, self.subject)
    }

    fn with_view(&mut self, call: &mut dyn FnMut(mod_api::EntityClientView<'_>)) {
        let Some(data) = self
            .at
            .g
            .client_pick_entity_view(&*self.at.lp, self.subject)
        else {
            return;
        };
        call(mod_api::EntityClientView::new(self.subject, &data));
    }

    fn host(&mut self) -> &mut dyn mod_api::ClientHost {
        &mut self.at
    }
}
impl crate::game::ClientGame<'_> {
    /// The body `id` in `column` (by wire id), with its replica key.
    fn client_pick_body<'a, T>(
        &self,
        column: &'a SlotColumn<T>,
        id: u32,
    ) -> Option<(EntityKey, &'a T)> {
        let key = self
            .client
            .replicas
            .key_by_wire(mod_api::EntityId::new(id)?)?;
        column.get(key).map(|body| (key, body))
    }

    fn client_pick_at<T>(&self, column: &SlotColumn<T>, id: u32) -> Option<[f64; 3]> {
        let (key, _) = self.client_pick_body(column, id)?;
        self.client_pick_point(key)
    }

    fn client_pick_turn<T>(&self, column: &SlotColumn<T>, id: u32) -> Option<[f32; 2]> {
        let (key, _) = self.client_pick_body(column, id)?;
        self.client_pick_angles(key)
    }

    fn client_pick_point(&self, key: EntityKey) -> Option<[f64; 3]> {
        let p = self.client.replica_store.base(key)?.position();
        Some([p.x, p.y, p.z])
    }

    fn client_pick_angles(&self, key: EntityKey) -> Option<[f32; 2]> {
        let base = self.client.replica_store.base(key)?;
        Some([base.yaw, base.pitch])
    }

    fn client_pick_centre(&self, key: EntityKey) -> Option<[f64; 3]> {
        let bounds = self.client.replica_store.bounds(key)?;
        let (lo, hi) = (bounds.min_position(), bounds.max_position());
        Some([
            (lo.x + hi.x) / 2.0,
            (lo.y + hi.y) / 2.0,
            (lo.z + hi.z) / 2.0,
        ])
    }

    /// The sole mod-output geometry boundary. Occlusion is intentionally not reapplied.
    pub(crate) fn accept_client_pick(
        &self,
        lp: &crate::game::ClientTurn,
        result: CrosshairTarget,
    ) -> bool {
        let (point, reach) = match result {
            CrosshairTarget::Block { hit, .. } => {
                if !matches!(
                    hit.face,
                    [1, 0, 0] | [-1, 0, 0] | [0, 1, 0] | [0, -1, 0] | [0, 0, 1] | [0, 0, -1]
                ) {
                    return false;
                }
                (hit.point, lp.common.pl.block_reach)
            }
            CrosshairTarget::Entity { point, .. } => (point, self.client.client_pick.entity_reach),
            _ => return false,
        };
        point.iter().all(|v| v.is_finite())
            && self.pick_distance(point) <= reach
            && self.pick_target_live(lp, result)
    }
    /// How many picks (a tick's or a frame's) have been taken: an agent command that turned
    /// waits for the count to move before it reads the target.
    pub(crate) fn client_picks(&self) -> u64 {
        self.client.client_pick.taken
    }
    pub fn pick_distance(&self, point: [f64; 3]) -> f64 {
        (0..3)
            .map(|i| (point[i] - self.client.client_pick.origin[i]).powi(2))
            .sum::<f64>()
            .sqrt()
    }
    pub(crate) fn publish_client_pick(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        result: Option<CrosshairTarget>,
    ) {
        self.client.client_pick.result = result;
        self.client.client_pick.entity_metadata = match result {
            Some(CrosshairTarget::Entity { entity, .. }) => (
                !self.client.interactions.contains_key(&entity.id().wire())
                    && sunrise_gameplay_common::game::pick_entity_common::has_pick_result(
                        self.native_client_entity_target(lp, entity),
                    ),
                lp.common
                    .lv
                    .bodies
                    .dragons
                    .iter()
                    .next()
                    .filter(|&(key, _)| {
                        !self.client.replica_store.view().body(key).is_some_and(
                            sunrise_sim::store::entity_store::FamilyBody::is_dead_or_dying,
                        )
                    })
                    .and_then(|(key, _)| self.client.replicas.wire_of_key(key))
                    .is_none_or(|wire| {
                        sunrise_gameplay_common::game::dragon_common::dragon_part_index(
                            wire.get(),
                            entity.id().get(),
                        )
                        .is_none()
                    }),
            ),
            _ => (false, false),
        };
    }

    fn client_target_kind_name<'a>(
        &'a self,
        lp: &'a crate::game::ClientTurn,
        target: Target,
    ) -> Option<&'a str> {
        let bodies = &lp.common.lv.bodies;
        Some(match target {
            Target::Player | Target::Guest(_) => {
                sunrise_gameplay_common::game::native_living_body::PLAYER
            }
            Target::Mob(id) => {
                let (key, mob) = self.client_pick_body(&bodies.mobs, id)?;
                let base = self.client.replica_store.base(key)?;
                let synced = sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, key)?;
                sunrise_gameplay_common::game::native_living_body::body_kind_name(
                    sunrise_sim::health::LivingBody::Mob(mob, base, synced),
                )
            }
            Target::Item(_) => "minecraft:item",
            Target::Orb(_) => "minecraft:experience_orb",
            Target::Projectile(id) => self
                .client_pick_body(&bodies.projectiles, id)?
                .1
                .entity_type(),
            Target::Stand(_) => sunrise_gameplay_common::game::native_living_body::ARMOR_STAND,
            Target::General(id) => self
                .client
                .remote
                .as_ref()?
                .general
                .rows
                .get(&(id as i32))?
                .kind(),
            Target::Frame(id) => {
                if self
                    .client_pick_body(&bodies.item_frames, id)
                    .is_some_and(|(_, f)| f.glow)
                {
                    "minecraft:glow_item_frame"
                } else {
                    "minecraft:item_frame"
                }
            }
            Target::Painting(_) => "minecraft:painting",
            Target::Boat(id) => self
                .client_pick_body(&bodies.boats, id)?
                .1
                .entity_type_name(),
            Target::Cart(id) => self.client_pick_body(&bodies.carts, id)?.1.kind.id(),
            Target::Other(id) => {
                if self.client.interactions.contains_key(&(id as i32)) {
                    "minecraft:interaction"
                } else {
                    self.client
                        .remote
                        .is_some()
                        .then(|| self.client.tracked(id as i32))
                        .flatten()?
                        .0
                }
            }
            Target::Crystal(_) => "minecraft:end_crystal",
            Target::Dragon(_) | Target::DragonPart(_) => {
                sunrise_gameplay_common::game::native_living_body::ENDER_DRAGON
            }
            Target::Tnt(_) => "minecraft:tnt",
            Target::Cushion(_) => "minecraft:cushion",
            Target::Falling(_) => "minecraft:falling_block",
            Target::Rocket(_) => "minecraft:firework_rocket",
            Target::Trident(_) => "minecraft:trident",
            Target::Fangs(_) => "minecraft:evoker_fangs",
            Target::Spawner(_) => "minecraft:ominous_item_spawner",
            Target::Cloud(_) => "minecraft:area_effect_cloud",
            Target::Bolt(_) => "minecraft:lightning_bolt",
            Target::Hook(_) => "minecraft:fishing_bobber",
            Target::Knot(_) => "minecraft:leash_knot",
            Target::Eye(_) => "minecraft:eye_of_ender",
        })
    }

    fn client_target_kind_key(
        &self,
        lp: &crate::game::ClientTurn,
        target: Target,
    ) -> Option<mod_api::EntityTypeKey> {
        let keys = self.common.res.living_type_keys();
        match target {
            Target::Player | Target::Guest(_) => keys.player,
            Target::Mob(id) => self
                .client_pick_body(&lp.common.lv.bodies.mobs, id)
                .map(|(_, m)| m.kind.type_key),
            Target::Stand(_) => keys.armor_stand,
            Target::Dragon(_) | Target::DragonPart(_) => keys.ender_dragon,
            target => mod_api::__private::resolved_entity_type_key(
                self.client_target_kind_name(lp, target)?,
            ),
        }
    }

    fn client_target_position(
        &self,
        lp: &crate::game::ClientTurn,
        target: Target,
    ) -> Option<[f64; 3]> {
        let bodies = &lp.common.lv.bodies;
        match target {
            Target::Player => lp
                .common
                .pl
                .player
                .as_ref()
                .map(|p| [p.position.x, p.position.y, p.position.z]),
            Target::Guest(_) => None,
            Target::Mob(id) => self.client_pick_at(&bodies.mobs, id),
            Target::Item(id) => self.client_pick_at(&bodies.items, id),
            Target::Orb(id) => self.client_pick_at(&bodies.orbs, id),
            Target::Projectile(id) => self.client_pick_at(&bodies.projectiles, id),
            Target::Stand(id) => self.client_pick_at(&bodies.armor_stands, id),
            Target::Frame(id) => self
                .client_pick_body(&bodies.item_frames, id)
                .and_then(|(key, _)| self.client_pick_centre(key)),
            Target::Painting(id) => self
                .client_pick_body(&bodies.paintings, id)
                .and_then(|(key, _)| self.client_pick_centre(key)),
            Target::Boat(id) => self.client_pick_at(&bodies.boats, id),
            Target::Cart(id) => self.client_pick_at(&bodies.carts, id),
            Target::Other(id) => self
                .client
                .interactions
                .get(&(id as i32))
                .map(|e| [e.position.x, e.position.y, e.position.z])
                .or_else(|| {
                    self.client
                        .remote
                        .is_some()
                        .then(|| self.client.tracked(id as i32))
                        .flatten()
                        .map(|(_, p)| p)
                }),
            Target::Crystal(id) => self.client_pick_at(&bodies.crystals, id),
            Target::Dragon(id) => self.client_pick_at(&bodies.dragons, id),
            Target::Cushion(id) => self.client_pick_at(&bodies.cushions, id),
            Target::DragonPart(id) => bodies.dragons.iter().next().and_then(|(key, d)| {
                if self
                    .client
                    .replica_store
                    .view()
                    .body(key)
                    .is_some_and(sunrise_sim::store::entity_store::FamilyBody::is_dead_or_dying)
                {
                    return None;
                }
                let wire = self.client.replicas.wire_of_key(key)?.get();
                let i = sunrise_gameplay_common::game::dragon_common::dragon_part_index(wire, id)?;
                let p = d.parts[i].0;
                Some([p.x, p.y, p.z])
            }),
            Target::Tnt(id) => self.client_pick_at(&bodies.tnts, id),
            Target::Falling(id) => self.client_pick_at(&bodies.falling, id),
            Target::Rocket(id) => self.client_pick_at(&bodies.rockets, id),
            Target::Cloud(id) => self.client_pick_at(&bodies.clouds, id),
            Target::Bolt(id) => self.client_pick_at(&bodies.bolts, id),
            Target::Hook(id) => mod_api::EntityId::new(id)
                .and_then(|wire| self.client.replicas.key_by_wire(wire))
                .filter(|&key| lp.common.lv.bodies.hooks.contains(key))
                .and_then(|key| self.client.replica_store.view().base(key))
                .map(|base| {
                    let p = base.position();
                    [p.x, p.y, p.z]
                })
                .or_else(|| {
                    self.client
                        .remote
                        .is_some()
                        .then(|| self.client.tracked(id as i32))
                        .flatten()
                        .map(|(_, p)| p)
                }),
            Target::Trident(id) => self.client_pick_at(&bodies.tridents, id),
            Target::Fangs(id) => self.client_pick_at(&bodies.fangs, id),
            Target::Spawner(id) => self.client_pick_at(&bodies.ominous_spawners, id),
            Target::Eye(id) => self.client_pick_at(&bodies.eyes, id),
            Target::Knot(id) => self
                .client
                .remote
                .is_some()
                .then(|| self.client.tracked(id as i32))
                .flatten()
                .map(|(_, p)| p),
            Target::General(id) => self
                .client
                .remote
                .as_ref()?
                .general
                .rows
                .get(&(id as i32))
                .map(|row| row.position),
        }
    }

    fn client_target_rotation(&self, lp: &crate::game::ClientTurn, target: Target) -> [f32; 2] {
        use sunrise_sim::entity_nbt::loaded_rotation;
        let bodies = &lp.common.lv.bodies;
        let saved_rotation = |id| {
            lp.common
                .lv
                .persist
                .raw
                .get(&id)
                .map_or([0.0; 2], loaded_rotation)
        };
        let tracked_rotation = |id: u32| {
            self.client
                .remote
                .is_some()
                .then(|| self.client.replicas.key_by_wire_i32(id as i32))
                .flatten()
                .filter(|&k| !self.client.replicas.is_local_key(k))
                .and_then(|k| self.client.replica_store.view().base(k))
                .map_or([0.0; 2], |b| [b.yaw, b.pitch])
        };
        match target {
            Target::Player => [lp.common.pl.yaw, lp.common.pl.pitch],
            Target::Guest(_) => [0.0; 2],
            Target::Mob(id) => self
                .client_pick_body(&bodies.mobs, id)
                .and_then(|(key, mob)| Some([self.client_pick_angles(key)?[0], mob.head_pitch]))
                .unwrap_or([0.0; 2]),
            Target::Item(id) => self.client_pick_turn(&bodies.items, id).unwrap_or([0.0; 2]),
            Target::Orb(id) => self.client_pick_turn(&bodies.orbs, id).unwrap_or([0.0; 2]),
            Target::Projectile(id) => self
                .client_pick_turn(&bodies.projectiles, id)
                .unwrap_or([0.0; 2]),
            Target::Stand(id) => self
                .client_pick_turn(&bodies.armor_stands, id)
                .unwrap_or([0.0; 2]),
            Target::Frame(id) => self
                .client_pick_body(&bodies.item_frames, id)
                .map_or([0.0; 2], |(_, a)| a.entity_rotation()),
            Target::Painting(id) => self
                .client_pick_body(&bodies.paintings, id)
                .map_or([0.0; 2], |(_, a)| {
                    [f32::from(a.facing) * 90.0, saved_rotation(id)[1]]
                }),
            Target::Boat(id) => self.client_pick_turn(&bodies.boats, id).unwrap_or([0.0; 2]),
            Target::Cart(id) => self.client_pick_turn(&bodies.carts, id).unwrap_or([0.0; 2]),
            Target::Fangs(id) => self
                .client_pick_turn(&bodies.fangs, id)
                .map_or([0.0; 2], |[yaw, _]| [yaw, saved_rotation(id)[1]]),
            Target::Crystal(id) => self
                .client_pick_turn(&bodies.crystals, id)
                .unwrap_or([0.0; 2]),
            Target::Cloud(id) => saved_rotation(id),
            Target::Bolt(id) => self.client_pick_turn(&bodies.bolts, id).unwrap_or([0.0; 2]),
            Target::Dragon(id) => self
                .client_pick_turn(&bodies.dragons, id)
                .unwrap_or([0.0; 2]),
            Target::Tnt(id) => self
                .client_pick_body(&bodies.tnts, id)
                .map_or([0.0; 2], |(_, a)| a.rotation),
            Target::Cushion(id) => self
                .client_pick_turn(&bodies.cushions, id)
                .map_or([0.0; 2], |[yaw, _]| [yaw, saved_rotation(id)[1]]),
            Target::Falling(id) => self
                .client_pick_body(&bodies.falling, id)
                .map_or([0.0; 2], |(_, a)| a.rotation),
            Target::Rocket(id) => self
                .client_pick_body(&bodies.rockets, id)
                .map_or([0.0; 2], |(_, a)| a.rotation),
            Target::Trident(id) => self
                .client_pick_turn(&bodies.tridents, id)
                .unwrap_or([0.0; 2]),
            Target::Eye(id) => self.client_pick_turn(&bodies.eyes, id).unwrap_or([0.0; 2]),
            Target::Spawner(id) => self
                .client_pick_body(&bodies.ominous_spawners, id)
                .and_then(|(_, a)| a.raw.as_deref())
                .map_or([0.0; 2], sunrise_sim::entity_nbt::rotation),
            Target::Hook(id) => tracked_rotation(id),
            Target::Other(id) => self
                .client
                .interactions
                .get(&(id as i32))
                .map_or_else(|| tracked_rotation(id), |e| [e.yaw, e.pitch]),
            Target::General(id) => self
                .client
                .remote
                .as_ref()
                .and_then(|r| r.general.rows.get(&(id as i32)))
                .map_or([0.0; 2], |row| row.rotation),
            Target::DragonPart(_) | Target::Knot(_) => [0.0; 2],
        }
    }

    pub(in crate::game) fn client_pick_route_kind(
        &self,
        lp: &crate::game::ClientTurn,
        subject: mod_api::EntityRef,
    ) -> Option<mod_api::EntityTypeKey> {
        if let Some(target) = self.native_client_entity_target(lp, subject) {
            return self.client_target_kind_key(lp, target);
        }
        if let Ok((remote, id)) = self.native_client_entity_context(subject)
            && let Some(row) = remote.general.rows.get(&id)
        {
            return mod_api::__private::resolved_entity_type_key(row.kind());
        }
        mod_api::__private::resolved_entity_type_key(self.native_client_tracked(subject)?.0)
    }

    pub(in crate::game) fn client_pick_entity_view(
        &self,
        lp: &crate::game::ClientTurn,
        subject: mod_api::EntityRef,
    ) -> Option<ResidentClientPickEntity> {
        let (kind, position, rotation) =
            if let Some(target) = self.native_client_entity_target(lp, subject) {
                let position = self.client_target_position(lp, target)?;
                (
                    self.client_target_kind_key(lp, target),
                    position,
                    self.client_target_rotation(lp, target),
                )
            } else if let Ok((remote, id)) = self.native_client_entity_context(subject)
                && let Some(row) = remote.general.rows.get(&id)
            {
                (
                    mod_api::__private::resolved_entity_type_key(row.kind()),
                    row.position,
                    row.rotation,
                )
            } else {
                let (name, position) = self.native_client_tracked(subject)?;
                let rotation = self
                    .client
                    .remote
                    .is_some()
                    .then(|| self.client.replicas.key_by_wire_i32(subject.id().wire()))
                    .flatten()
                    .filter(|&k| !self.client.replicas.is_local_key(k))
                    .and_then(|k| self.client.replica_store.view().base(k))
                    .map(|b| [b.yaw, b.pitch])
                    .unwrap_or([0.0, 0.0]);
                (
                    mod_api::__private::resolved_entity_type_key(name),
                    position,
                    rotation,
                )
            };
        let uuid = self.client.remote.as_ref().and_then(|r| {
            let id = subject.id().wire();
            if r.logged_in && id == r.entity_id {
                return Some(r.profile());
            }
            r.level_entity_uuids
                .get(&id)
                .copied()
                .or_else(|| r.general.rows.get(&id).map(|row| row.uuid))
                .or_else(|| r.level_player(id).map(|(uuid, _)| uuid))
                .or_else(|| {
                    self.client
                        .replicas
                        .key_by_wire_i32(id)
                        .and_then(|key| self.client.replica_store.base(key))
                        .map(|base| base.uuid_u128())
                        .filter(|uuid| *uuid != 0)
                })
        });
        Some(ResidentClientPickEntity {
            kind,
            position,
            rotation,
            uuid,
        })
    }

    pub(crate) fn client_entity_interaction_kind(
        &self,
        lp: &crate::game::ClientTurn,
        id: i32,
    ) -> Option<String> {
        let entity = self.client_entity_ref_by_wire(u32::try_from(id).ok()?)?;
        let bodies = &lp.common.lv.bodies;
        if let Some(target) = self.native_client_entity_target(lp, entity) {
            return match target {
                Target::Mob(uid) => self
                    .client_pick_body(&bodies.mobs, uid)
                    .map(|(_, m)| sunrise_command::args::normalize(&m.kind.id)),
                Target::Boat(uid) => self
                    .client_pick_body(&bodies.boats, uid)
                    .map(|(_, b)| b.entity_type()),
                other => self.client_target_kind_name(lp, other).map(str::to_owned),
            };
        }
        if let Ok((remote, id)) = self.native_client_entity_context(entity)
            && let Some(row) = remote.general.rows.get(&id)
        {
            return Some(row.kind().to_owned());
        }
        self.native_client_tracked(entity)
            .map(|(kind, _)| kind.to_owned())
    }
    pub fn refresh_client_pick(&mut self, lp: &mut crate::game::ClientTurn, partial_tick: f32) {
        if !self.common.native_window()
            || self.client.title.0.is_some()
            || lp.common.pl.player.is_none()
            || self.common.native_lifecycle.epoch().is_none()
        {
            return;
        }
        let Some(camera) = self
            .spectated_camera_snapshot(lp)
            .or_else(|| self.player_camera_entity(lp))
        else {
            return;
        };
        let origin = std::array::from_fn(|i| {
            camera.previous[i]
                + f64::from(partial_tick) * (camera.position[i] - camera.previous[i])
                + if i == 1 {
                    f64::from(camera.eye_height)
                } else {
                    0.0
                }
        });
        let direction = view_vector(
            camera.view_y_rot(partial_tick),
            camera.view_x_rot(partial_tick),
        );
        self.client.client_pick.ray = Some((origin, direction));
        self.client.client_pick.origin = origin;
        self.client.client_pick.epoch = self.common.native_lifecycle.epoch();
        self.client.client_pick.dimension = Some(lp.common.lv.dim());
        let from = sunrise_core::geometry::Vec3::new(origin[0], origin[1], origin[2]);
        let max_distance = lp.common.pl.block_reach.max(lp.common.pl.entity_reach);
        let block_hit = self.pick_unfiltered(lp);
        // LocalPlayer.pick: on a block hit, blockDistanceSq shortens both the ray and search bound;
        // on a block miss, search uses nominal maxDistance^2 while final comparison uses to.distanceToSqr(from).
        let (entity_max_distance, search_max_distance_sq, block_distance_sq) = match block_hit {
            Some(hit) => {
                let d2 = from.distance_squared(sunrise_core::geometry::Vec3::new(
                    hit.point[0],
                    hit.point[1],
                    hit.point[2],
                ));
                (d2.sqrt(), d2, d2)
            }
            None => {
                let to = sunrise_core::geometry::Vec3::new(
                    from.x + direction[0] * max_distance,
                    from.y + direction[1] * max_distance,
                    from.z + direction[2] * max_distance,
                );
                (
                    max_distance,
                    max_distance * max_distance,
                    to.distance_squared(from),
                )
            }
        };
        let block_candidate = block_hit
            .filter(|hit| {
                from.distance_squared(sunrise_core::geometry::Vec3::new(
                    hit.point[0],
                    hit.point[1],
                    hit.point[2],
                )) < lp.common.pl.block_reach * lp.common.pl.block_reach
            })
            .and_then(|hit| self.crosshair_block_target(lp, hit));
        let camera_id = self.pick_camera_id(lp);
        let attack_result = self
            .common
            .active_attack_range(&lp.common)
            .map(|range| self.attack_range_pick_result(lp, &range));
        let mut entity_in_range = None;
        let original = match attack_result {
            Some(
                sunrise_gameplay_common::game::pick_entity_common::AttackRangePickResult::Entity(
                    hit,
                ),
            ) => self
                .client_entity_ref_by_wire(hit.id)
                .map(|entity| CrosshairTarget::Entity {
                    entity,
                    point: hit.point,
                }),
            Some(
                sunrise_gameplay_common::game::pick_entity_common::AttackRangePickResult::Block(
                    hit,
                ),
            ) => self.crosshair_block_target(lp, hit),
            None
            | Some(
                sunrise_gameplay_common::game::pick_entity_common::AttackRangePickResult::Miss,
            ) => {
                let raw_entity_hit = self.pick_entity_candidate_within(
                    lp,
                    entity_max_distance,
                    search_max_distance_sq,
                );
                // Refuse the pick if a rider listener changed camera, epoch, or dimension.
                if camera_id != self.pick_camera_id(lp)
                    || self.client.client_pick.epoch != self.common.native_lifecycle.epoch()
                    || self.client.client_pick.dimension != Some(lp.common.lv.dim())
                {
                    self.client.client_pick.ray = None;
                    self.publish_client_pick(lp, None);
                    return;
                }
                entity_in_range = raw_entity_hit.filter(|target| match target {
                    CrosshairTarget::Entity { point, .. } => {
                        from.distance_squared(sunrise_core::geometry::Vec3::new(
                            point[0], point[1], point[2],
                        )) < lp.common.pl.entity_reach * lp.common.pl.entity_reach
                    }
                    _ => false,
                });
                match raw_entity_hit {
                    Some(CrosshairTarget::Entity { point, .. })
                        if from.distance_squared(sunrise_core::geometry::Vec3::new(
                            point[0], point[1], point[2],
                        )) < block_distance_sq =>
                    {
                        entity_in_range
                    }
                    _ => block_candidate,
                }
            }
        };
        self.publish_client_pick(lp, original);
        self.client.client_pick.taken += 1;
        if !mod_api::__private::listened(mod_api::HookId::ClientPick) {
            self.client.client_pick.ray = None;
            return;
        }
        // Supply block and entity candidates independently only when a ClientPick listener is active.
        let entity_candidate = if matches!(
            attack_result,
            Some(
                sunrise_gameplay_common::game::pick_entity_common::AttackRangePickResult::Entity(_)
            )
        ) {
            original
        } else if entity_in_range.is_some() {
            entity_in_range
        } else if block_hit.is_some()
            || matches!(
                attack_result,
                Some(
                    sunrise_gameplay_common::game::pick_entity_common::AttackRangePickResult::Block(
                        _
                    )
                )
            )
        {
            let independent = self.pick_entity_candidate_within(
                lp,
                lp.common.pl.entity_reach,
                lp.common.pl.entity_reach * lp.common.pl.entity_reach,
            );
            if camera_id != self.pick_camera_id(lp)
                || self.client.client_pick.epoch != self.common.native_lifecycle.epoch()
                || self.client.client_pick.dimension != Some(lp.common.lv.dim())
            {
                self.client.client_pick.ray = None;
                self.publish_client_pick(lp, None);
                return;
            }
            independent.filter(|target| match target {
                CrosshairTarget::Entity { point, .. } => {
                    from.distance_squared(sunrise_core::geometry::Vec3::new(
                        point[0], point[1], point[2],
                    )) < lp.common.pl.entity_reach * lp.common.pl.entity_reach
                }
                _ => false,
            })
        } else {
            None
        };
        self.client.client_pick.ray = None;
        // Capture the same forward-movement envelope as the vanilla item ray,
        // before listeners can change the player or held item.
        self.client.client_pick.entity_reach = self.client_pick_entity_reach(lp, direction);
        self.storage_scope(lp, |game, lp, _| {
            game.client.client_pick.dispatching = true;
            let mut result = original;
            game.native_client_pick(
                lp,
                mod_api::__private::ClientPickCall {
                    partial_tick,
                    origin,
                    original,
                    block_candidate,
                    entity_candidate,
                    result: &mut result,
                },
            );
            game.client.client_pick.dispatching = false;
            let valid_context = game.client.client_pick.epoch == game.native_lifecycle.epoch()
                && game.client.client_pick.dimension == Some(lp.common.lv.dim());
            let result = result.filter(|&result| {
                valid_context && (Some(result) == original || game.accept_client_pick(lp, result))
            });
            game.publish_client_pick(lp, result);
            ((), true)
        });
    }
    /// Consumers read the stored hit as-is until the next pick. In particular,
    /// a block broken earlier in a tick is still that tick's use target.
    pub fn stored_client_pick(&self, lp: &crate::game::ClientTurn) -> Option<CrosshairTarget> {
        if self.client.client_pick.dispatching {
            return self.client.client_pick.result;
        }
        (self.client.client_pick.epoch == self.common.native_lifecycle.epoch()
            && self.client.client_pick.dimension == Some(lp.common.lv.dim()))
        .then_some(())?;
        self.client.client_pick.result
    }
    pub(in crate::game) fn uses_stored_pick(&self) -> bool {
        self.common.native_window() && self.client.client_pick.ray.is_none()
    }
}

use sunrise_gameplay_common::game::side_ops::player::PlayerSideGameExt as _;

use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;
