//! A living entity's `SteppedInterpolationHandler` step on this client, and its `adjustInterpolationPosition` fit.
use super::*;
use sunrise_core::geometry::{Aabb, COLLISION_EPSILON};
use sunrise_gameplay_common::game::collision_source::boat;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
use sunrise_gameplay_common::game::pick_entity_common::PickKind;
use sunrise_level::collisions::{
    EntityCollisions, PowderSnowSubject, SceneCollisions, no_collision_with_context,
};
use sunrise_sim::entity_solids::{Mover, Side, SolidKind, Solids};
use sunrise_sim::join_seq::residency::table::SectionSearch;
use sunrise_world::collision_context::CollisionContext;

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// `CollisionGetter.noCollision(entity, bounds)` for an entity at `at`: blocks and border first, then the entities `rule` takes in the sections around `bounds`.
    pub(in crate::game::client_side) fn interpolation_fits(
        &self,
        bounds: Aabb,
        (context, subject): (CollisionContext<'_>, PowderSnowSubject<'_>),
        at: Vec3,
        rule: Mover,
    ) -> bool {
        let scene = SceneCollisions {
            world: &self.common.world,
            binding: self.common.collision,
            subject: Some(subject),
        };
        let mut blocks =
            EntityCollisions::with_border(scene, self.common.border.geometry(), [at.x, at.z]);
        if !no_collision_with_context(&mut blocks, bounds, context) {
            return false;
        }
        // `EntityGetter.getEntityCollisions`: a box under 1e-7 (a marker stand's) meets no entity.
        if bounds.average_size() < COLLISION_EPSILON {
            return true;
        }
        let area = bounds.inflate(Vec3::new(
            COLLISION_EPSILON,
            COLLISION_EPSILON,
            COLLISION_EPSILON,
        ));
        let solids = Solids::new(rule, None);
        let entities = &self.common.entities;
        for member in self.client_section_candidates(SectionSearch::new(area)) {
            let candidate = match member.kind {
                PickKind::Mob => self
                    .common
                    .mob_index
                    .get_ref(&entities.mobs, member.id)
                    .filter(|m| solids.takes(m.solid_kind()))
                    .map(|m| m.solid_candidate()),
                PickKind::Boat if solids.takes(SolidKind::Boat) => entities
                    .boats
                    .iter()
                    .find(|b| b.core.id == member.id)
                    .map(|b| boat(|id, p, b| self.client_copy_box(id, p, b), b)),
                _ => None,
            };
            if candidate.is_some_and(|c| c.bounds.intersects(area) && solids.accepts(&c, || None)) {
                return false;
            }
        }
        true
    }

    /// [`Self::interpolation_fits`] for `mobs[i]` moved to `to`; `player` for another player.
    fn mob_fits_at(&self, i: usize, to: [f64; 3], player: bool) -> bool {
        let mob = &self.common.entities.mobs[i];
        let tags = &self
            .common
            .server_items
            .as_deref()
            .unwrap_or_else(|| self.common.res.items())
            .entity_type_tags;
        self.interpolation_fits(
            mob.bounds_at(Vec3::new(to[0], to[1], to[2])),
            mob.support_collision(Some(tags)),
            mob.core.position,
            if player {
                Mover::Player {
                    feet_y: mob.core.position.y,
                    riding: mob.extra.mount,
                    side: Side::Client,
                }
            } else {
                Mover::Mob {
                    id: mob.core.id,
                    happy_ghast: mob.species() == sunrise_sim::mobs::Species::HappyGhast,
                    mount: mob.extra.mount,
                }
            },
        )
    }

    /// `AbstractInterpolationHandler.interpolate` for `mobs[i]`: whether it still interpolates after the step, None without one.
    pub(in crate::game::client_side) fn step_mob_interpolation(
        &mut self,
        i: usize,
        player: bool,
    ) -> Option<bool> {
        let id = self.common.entities.mobs[i].core.id as i32;
        // Out of the map for the step, so the fit query can read the whole level.
        let mut handler = self.client.remote.as_mut()?.stepped.remove(&id)?;
        let pose = mob_pos_rot(&self.common.entities.mobs[i]);
        let stepped = handler
            .step(pose, |to| self.mob_fits_at(i, to, player))
            .map(|at| {
                let m = &mut self.common.entities.mobs[i];
                place_interpolated(m, at);
                handler.placed(mob_pos_rot(m));
                handler.active()
            });
        if let Some(r) = self.client.remote.as_mut() {
            r.stepped.insert(id, handler);
        }
        stepped
    }

    /// The same step for the armor stand `armor_stands[i]`, after its `setOldPosAndRot`.
    pub(in crate::game::client_side) fn step_stand_interpolation(&mut self, i: usize) {
        let id = self.common.entities.armor_stands[i].core.id as i32;
        let handler = self
            .client
            .remote
            .as_mut()
            .and_then(|r| r.stepped.remove(&id));
        let Some(mut handler) = handler else {
            self.common.entities.armor_stands[i].interpolate(None);
            return;
        };
        let pose = |a: &sunrise_sim::entities::ArmorStand| PosRot {
            position: a.core.position.components(),
            yaw: a.yaw,
            pitch: a.pitch,
        };
        let step = handler.step(pose(&self.common.entities.armor_stands[i]), |to| {
            let a = &self.common.entities.armor_stands[i];
            self.interpolation_fits(
                a.bounds_at(Vec3::new(to[0], to[1], to[2])),
                a.support_collision(),
                a.core.position,
                Mover::Passive,
            )
        });
        let a = &mut self.common.entities.armor_stands[i];
        a.interpolate(step.map(|at| {
            let p = at.position;
            (Vec3::new(p[0], p[1], p[2]), at.yaw, at.pitch)
        }));
        if step.is_some() {
            handler.placed(pose(a));
        }
        if let Some(r) = self.client.remote.as_mut() {
            r.stepped.insert(id, handler);
        }
    }
}
