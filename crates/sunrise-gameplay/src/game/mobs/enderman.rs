//! Enderman leave-block attempts need the authoritative block simulation.
use crate::game::ServerGame;
use sunrise_core::{
    geometry::{Aabb, Vec3},
    position::BlockPos,
};
use sunrise_game_data::Result;
use sunrise_sim::mobs::Species;
use sunrise_world::{
    level::{LevelAccess, flags},
    registry::BlockStateId,
};

/// An entity's box (`EntityDimensions.makeBoundingBox`): `width` wide and
/// `height` tall, standing on `feet`.
fn point_box(feet: [f64; 3], width: f64, height: f64) -> Aabb {
    Aabb::new(
        Vec3::new(feet[0] - width / 2.0, feet[1], feet[2] - width / 2.0),
        Vec3::new(
            feet[0] + width / 2.0,
            feet[1] + height,
            feet[2] + width / 2.0,
        ),
    )
}

impl ServerGame<'_> {
    /// `Enderman.hurtServer` teleports inside the hurt (`teleport()`,
    /// `repeatedlyTryToTeleport()`), and so does `Shulker.hurtServer`
    /// (`teleportSomewhere()`, `hitByShulkerBullet()`). `Mob::damage` has no
    /// world, so it leaves them pending (an enderman's tries in `counter2`, a
    /// shulker's flags); a hurt the game layer deals runs them here, right
    /// after it, not on the mob's next AI step.
    pub fn settle_hurt_teleports(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Result<()> {
        let pending: Vec<u32> = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .filter(|m| {
                (m.species() == Species::Enderman && m.extra.counter2 > 0)
                    || sunrise_sim::mobs::shulker::teleport_pending(m)
            })
            .map(|m| m.core.id)
            .collect();
        for id in pending {
            // What `LivingEntity.hurtServer` raised comes first, where the
            // mob was hurt and from its random's next draws: the hurt
            // sound, `InfestedMobEffect.onMobHurt`'s silverfish.
            let Some(i) = lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .position(|m| m.core.id == id)
            else {
                continue;
            };
            let hurt = std::mem::take(&mut lp.common.lv.entities.mobs[i].outbox);
            if !hurt.is_empty() {
                self.handle_mob_events(lp, hurt)?;
            }
            let Some(i) = lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .position(|m| m.core.id == id)
            else {
                continue;
            };
            let shulker = lp.common.lv.entities.mobs[i].species() == Species::Shulker;
            // A shulker's teleport reads the mobs around it (`noCollision`,
            // the crowding count of `hitByShulkerBullet`), itself included as
            // in its own tick; an enderman's reads only blocks.
            let uuid = self.common.level.player_uuid;
            let others: Vec<_> = if shulker {
                lp.common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .map(|m| sunrise_gameplay_common::game::creatures::seen(m, uuid, self.items()))
                    .collect()
            } else {
                Vec::new()
            };
            // The world is read while the mob moves: take it out, then put it
            // back where it was (the mob order stays).
            let mut mob = lp.common.lv.entities.mobs.swap_remove(i);
            let from = mob.core.position;
            let mut events = Vec::new();
            // `hitByShulkerBullet` draws its crowding check from the level's random.
            let mut level_random = lp.common.lv.world.random.clone();
            {
                let mob_at = crate::game::server_side::ServerAtRef {
                    g: &*self,
                    lp: &*lp,
                };
                let world = mob_at.mob_world_base(&others);
                if shulker {
                    sunrise_sim::mobs::shulker::run_pending_teleports(
                        &mut mob,
                        &world,
                        &mut level_random,
                        &mut events,
                    );
                } else {
                    sunrise_sim::mobs::enderman::run_pending_teleports(
                        &mut mob,
                        &world,
                        &mut events,
                    );
                }
            }
            lp.common.lv.world.random = level_random;
            let to = mob.core.position;
            lp.common.lv.entities.mobs.push(mob);
            let last = lp.common.lv.entities.mobs.len() - 1;
            lp.common.lv.entities.mobs.swap(i, last);
            // The hurt's teleport (`teleportTo`) is one position update, told at once.
            self.entity_section_moved(lp, id, Some([from.x, from.y, from.z]), [to.x, to.y, to.z]);
            self.handle_mob_events(lp, events)?;
        }
        Ok(())
    }
    /// `EndermanLeaveBlockGoal.tick`: normalize, check, place, post
    /// BLOCK_PLACE with the enderman and the placed state, then clear.
    pub fn enderman_place_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mob: u32,
        pos: [i32; 3],
        carried: BlockStateId,
        occupants: &[Aabb],
    ) -> Result<()> {
        // Runtime ids identify the actual mob in this level. An obsolete attempt
        // must not clear another mob's hand or a subsequently changed stack.
        if !lp.common.lv.entities.mobs.iter().any(|m| {
            m.core.id == mob
                && m.alive()
                && !m.removed
                && m.species() == Species::Enderman
                && m.extra.carried == Some(carried)
        }) {
            return Ok(());
        }
        let at = BlockPos::new(pos[0], pos[1], pos[2]);
        let area = Aabb::new(
            Vec3::new(f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])),
            Vec3::new(
                f64::from(pos[0] + 1),
                f64::from(pos[1] + 1),
                f64::from(pos[2] + 1),
            ),
        );
        let entity_in_cube = self.non_mob_entity_meets(lp, area);
        struct Candidate {
            state: BlockStateId,
            target: BlockStateId,
            below: BlockStateId,
        }
        let candidate = self.with_level(lp, |b, level, ticks| {
            let target = level.block_state(at);
            let below = level.block_state(at.offset(0, -1, 0));
            // Must run even when eligibility fails: updateShape can schedule
            // ticks and invoke native hooks on the real level.
            let state = b.update_from_neighbour_shapes(level, ticks, at, carried);
            let support = level.facts.get(below);
            if !level.facts.is_air(target)
                || level.facts.is_air(below)
                || &*support.name == "minecraft:bedrock"
                || !support.full_collision
                || !b.can_survive(level, ticks, at, state)
                || occupants.iter().any(|bounds| bounds.intersects(area))
                || entity_in_cube
            {
                return None;
            }
            Some(Candidate {
                state,
                target,
                below,
            })
        });
        let Some(candidate) = candidate else {
            return self.server_process_level_events(lp);
        };
        // Keep the fork's entity_place veto, with the normalized state. A cancel
        // leaves the original carried block intact, even when it normalized to AIR.
        if self.place_canceled(lp, mob, at, candidate.state, candidate.below, None) {
            return self.server_process_level_events(lp);
        }
        // A listener can change the candidate's blocks or the mob. Refuse that
        // stale attempt instead of overwriting its writes or normalizing twice.
        let kind = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .find(|m| {
                m.core.id == mob
                    && m.alive()
                    && !m.removed
                    && m.species() == Species::Enderman
                    && m.extra.carried == Some(carried)
            })
            .map(|m| m.kind.id.clone());
        let Some(kind) = kind else {
            return self.server_process_level_events(lp);
        };
        if lp.common.lv.world.block(pos[0], pos[1], pos[2]) != candidate.target
            || lp.common.lv.world.block(pos[0], pos[1] - 1, pos[2]) != candidate.below
        {
            return self.server_process_level_events(lp);
        }
        let facts = self.common.res.facts();
        let from = facts.get(candidate.target).name.clone();
        let to = facts.get(candidate.state).name.clone();
        // AIR is a legitimate normalized state. setBlock may report no
        // change for it; the eligible operation still empties the hand.
        let changed = self.with_level(lp, |b, level, ticks| {
            b.set_block(level, ticks, at, candidate.state, flags::UPDATE_ALL)
        });
        self.post_block_game_event(
            lp,
            "minecraft:block_place",
            pos,
            Some(sunrise_sim::mobs::Who::Mob(mob)),
            Some(candidate.state),
        );
        if let Some(m) = lp.common.lv.entities.mobs.iter_mut().find(|m| {
            m.core.id == mob
                && !m.removed
                && m.species() == Species::Enderman
                && m.extra.carried == Some(carried)
        }) {
            m.extra.carried = None;
        }
        self.server_process_level_events(lp)?;
        if changed {
            self.native_entity_change_block(lp, mob, &kind, pos, &from, &to);
        }
        Ok(())
    }
    /// The rest of `Level.getEntities(enderman, box)` past the mobs the goal
    /// saw: whether a player who is not a spectator (`NO_SPECTATORS`) or any
    /// other entity has a box meeting `area`.
    fn non_mob_entity_meets(&self, lp: &crate::game::server_side::ServerTurn, area: Aabb) -> bool {
        use super::entity::{Entity as _, EntityLists, entity_lists_of, for_each_entity};
        let boxed = |(lo, hi): ([f64; 3], [f64; 3])| {
            Aabb::new(
                Vec3::new(lo[0], lo[1], lo[2]),
                Vec3::new(hi[0], hi[1], hi[2]),
            )
        };
        let spectator = self.common.spectator(&lp.common);
        let player = lp
            .common
            .pl
            .player
            .as_ref()
            .filter(|_| !spectator)
            .map(|p| {
                point_box(
                    [p.position.x, p.position.y, p.position.z],
                    f64::from(p.dimensions.width),
                    f64::from(p.dimensions.height),
                )
            });
        let lists = EntityLists {
            mobs: &[],
            ..entity_lists_of!(lp.common)
        };
        let mut met = false;
        for_each_entity!(lists, e => {
            met |= !e.is_removed() && e.bounds().intersects(area);
        });
        met || player
            .into_iter()
            .chain(
                self.lan_block_trigger_boxes(
                    lp.lv.hub_level(),
                    &crate::game::server_side::players::ServerPlayersRef::new(
                        &self.server.players,
                        &lp.common.pl,
                        &lp.pl,
                    ),
                )
                .into_iter()
                .map(boxed),
            )
            .chain(
                lp.common
                    .lv
                    .entities
                    .item_frames
                    .iter()
                    .map(|f| boxed(f.bounds())),
            )
            .chain(
                lp.common
                    .lv
                    .entities
                    .paintings
                    .iter()
                    .map(|p| boxed(p.bounds())),
            )
            .chain(
                lp.common
                    .lv
                    .entities
                    .crystals
                    .iter()
                    .map(sunrise_gameplay_common::game::dragon_common::Crystal::bounds),
            )
            .chain(
                lp.common
                    .pl
                    .hook
                    .iter()
                    .map(sunrise_gameplay_common::game::fishing_common::Hook::bounds),
            )
            .any(|b| b.intersects(area))
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;
