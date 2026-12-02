use super::minecarts::Minecart;
use crate::game::ServerGame;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::collision_source::Mover;
use sunrise_level::collisions::SceneCollisions;

impl ServerGame<'_> {
    /// Entity.move for a cart: collisions zero the blocked components, the world border's walls
    /// among them (`CollisionGetter.borderCollision`, asked for every entity).
    pub fn move_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        c: &mut Minecart,
        delta: Vec3,
    ) -> bool {
        // The cart's own move is a self move (#2414: vanilla's
        // `AbstractMinecart.move` passes SELF for its own tick); PR 1a
        // records the movement unchanged.
        let mut gate = sunrise_sim::move_gate::armed(
            &self.common.loop_context,
            c.core.id,
            c.kind.id(),
            sunrise_world::entity_move::MoverType::SelfMovement,
            delta,
        );
        let mut delta = gate.delta();
        // Entity.move: a stuck multiplier scales this move and zeroes the velocity.
        if c.stuck.length_squared() > 1.0e-7 {
            delta = delta.multiply(c.stuck);
            c.stuck = Vec3::ZERO;
            c.core.velocity = Vec3::ZERO;
        }
        let scene = SceneCollisions {
            world: &lp.common.lv.world,
            binding: self.common.collision,
            subject: None,
        };
        // A zero move stays zero whatever surrounds it (`Entity.collide`, and the
        // step-up needs a blocked horizontal move): a cart standing on its rails,
        // as most do, gathers no entity boxes.
        let entities = if delta.length_squared() == 0.0 {
            Vec::new()
        } else {
            self.entity_collisions(lp, Mover::Cart(c))
        };
        let mut scene = sunrise_level::collisions::EntityCollisions {
            blocks: scene,
            entities: &entities,
            border: Some((
                lp.common.lv.border.geometry(),
                [c.core.position.x, c.core.position.z],
            )),
        };
        if let Ok(moved) = sunrise_sim::move_gate::entities_resolve(
            &mut gate,
            &mut scene,
            c.bounds(),
            delta,
            0.0,
            c.ground.on_ground,
        ) {
            let from = c.core.position;
            c.core.position = Vec3::new(
                c.core.position.x + moved.x,
                c.core.position.y + moved.y,
                c.core.position.z + moved.z,
            );
            let side = game_side!(lp; self);
            let motion = sunrise_sim::motion::BodyMotion {
                world: &lp.common.lv.world,
                collision: self.common.collision,
                facts: self.common.res.facts(),
                blocks: Some(&self.common.motion.blocks),
                context: &self.common.loop_context,
                side: Some(&side),
            };
            if !gate.skipped() {
                motion.record_move(
                    sunrise_sim::motion::BodyCollision {
                        footprint: (c.core.position, c.bounds()),
                        movement: (delta, moved),
                        authoritative: true,
                        context: sunrise_sim::motion::BodyMotion::entity_context(
                            c.core.id,
                            c.core.position,
                        ),
                        subject: None,
                    },
                    &mut c.ground,
                );
            }
            let effect = motion.legacy_contact(c.core.position, &c.ground);
            let (fall_distance, landing) = self.cart_move_fall(lp, c, from, moved);
            c.fall_distance = fall_distance;
            if landing.is_some() {
                let id = c.core.id;
                let join = c.core.join;
                if !self.finish_cart_landing(lp, landing, effect, |game, lp, power| {
                    game.explode_cart(lp, c, power)
                }) || !lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .any(|row| row.core.id == id && row.core.join == join)
                    || lp
                        .common
                        .lv
                        .persist
                        .removals
                        .contains(&super::commands::Target::Cart(id))
                {
                    return false;
                }
            }
            let entity = (c.core.id, c.kind.id());
            let response = self
                .common
                .body_motion(&lp.common, &game_side!(lp; self))
                .restitute(
                    entity,
                    sunrise_sim::motion::BodyMove {
                        wanted: delta,
                        moved,
                        effect,
                    },
                    sunrise_sim::entity_rules::EntityRules::get_gravity(c),
                    0.95_f32,
                    c.core.velocity,
                    c.fall_distance,
                );
            c.core.velocity = self.finish_body_restitution(lp, entity, c.core.position, response);
            self.common
                .body_motion(&lp.common, &game_side!(lp; self))
                .apply_block_speed(c.core.position, &mut c.core.velocity);
        }
        // OldMinecartBehavior applies block effects here and at tick end.
        // NewMinecartBehavior applies them after recording each track step.
        if !self.minecart_improvements() {
            self.cart_block_effects(lp, c);
        }
        true
    }
}

use sunrise_gameplay_common::game::collision_source::CollisionSourceGameExt1 as _;

use sunrise_gameplay_common::game::minecarts::MinecartRailGameExt as _;
