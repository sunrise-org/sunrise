//! The window's own ambient effects of entities, which a client makes for
//! itself (`level().isClientSide()` branches): endermen's and endermites'
//! portal particles, blazes' smoke and burn, eyes of ender's trail. They run
//! on the game that has the window, following a server, never on
//! a server: nothing of them goes over the network.
use crate::game::ClientGame;
use mod_api::EntityRef;
use sunrise_client::particles::{ParticleEngine, ParticleLevel};
use sunrise_client_gameplay::mob_ambient as ambient;
use sunrise_core::{
    geometry::Vec3,
    random::{EntityRandom, RandomSource},
};
use sunrise_items::blocks::RenderShape;
use sunrise_level::effects::effect_particle;
use sunrise_level::particle_options::{ParticleOptions, ParticleType};
use sunrise_sim::mobs::MobEvent;
use sunrise_sim::motion::{LAVA, WATER};
use sunrise_sim::pose::Pose;
use sunrise_sim::store::key::EntityKey;

impl ClientGame<'_> {
    pub(in crate::game::client_side) fn tick_client_ambient(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        if self.common.options.dedicated.is_some() {
            return;
        }
        // A window simulating the world already runs `WitherBoss.aiStep`.
        // One following a server does not: `Level.addParticle` on the server
        // draws nothing, so the smoke, the powered effect and the charge
        // cloud have to be made here.
        let following = self.client.remote.is_some();
        let mut events = Vec::new();
        let random = self.client.particles.0.level_random();
        let store = &self.client.replica_store;
        for (key, m) in lp.common.lv.bodies.mobs.iter_mut() {
            let Some(base) = store.base(key) else {
                continue;
            };
            if base.is_removed() {
                continue;
            }
            let Some(synced) = sunrise_sim::mobs::mob_synced_ref(store, key) else {
                continue;
            };
            ambient::client_ai_step(m, base, synced, &mut events);
            ambient::client_particles(m, base, random, &mut events);
            if following && m.species() == sunrise_sim::mobs::Species::Wither {
                sunrise_sim::mobs::wither::head_particles(m, base, synced, random, &mut events);
            }
        }
        for event in events {
            match event {
                MobEvent::ParticleAt { kind, at, velocity } => {
                    if let Some(ty) = ParticleType::from_name(kind) {
                        self.client
                            .particles
                            .0
                            .add(&ParticleOptions::simple(ty), at, velocity);
                    }
                }
                MobEvent::Particles { kind, at, count: 0 } => {
                    if let Some(ty) = ParticleType::from_name(kind) {
                        self.client
                            .particles
                            .0
                            .add(&ParticleOptions::simple(ty), at, [0.0; 3]);
                    }
                }
                MobEvent::ParticleColored {
                    at,
                    color: [r, g, b],
                } => {
                    self.client.particles.0.add(
                        &ParticleOptions::colored(ParticleType::EntityEffect, [r, g, b, 1.0]),
                        at,
                        [0.0; 3],
                    );
                }
                // Each guest of a LAN host makes its own.
                MobEvent::LocalSound(name, at, volume, pitch) => self.play_audio_unshared(
                    lp,
                    &format!("minecraft:{name}"),
                    Some(at),
                    volume,
                    pitch,
                ),
                _ => {}
            }
        }
        self.eye_particles(lp);
        self.panda_effects(lp);
        self.sprint_dust(lp);
        self.effect_swirls(lp);
    }

    /// `Entity.baseTick`'s `spawnSprintParticle` on a client: dust of the
    /// block under a sprinting player's feet streams back from them every
    /// tick, for the window's own player and for the other players it sees.
    fn sprint_dust(&mut self, lp: &mut crate::game::ClientTurn) {
        // Each runner's feet, movement, supporting block, box width and index
        // in `mobs` (none for the window's own player).
        let mut runners: Vec<(Vec3, Vec3, Option<[i32; 3]>, f64, Option<EntityKey>)> = Vec::new();
        // Entity.canSpawnSprintParticle.
        if let Some(p) = lp.common.pl.player.as_ref()
            && p.sprinting
            && !p.spectator
            && p.pose != Pose::Crouching
            && !p.health.dead_or_dying()
            && !p.fluids.was_touching_water
            && !p.is_in_lava()
            && p.fluid_height(WATER) <= 0.0
            && p.fluid_height(LAVA) <= 0.0
        {
            let support = p.ground.supporting_block.map(|b| [b.x, b.y, b.z]);
            runners.push((p.position, p.velocity, support, f64::from(0.6f32), None));
        }
        // IronGolem.canSpawnSprintParticle replaces the sprinting test: one
        // tick in five while it moves at all, in water or not, drawn from the
        // golem's own random as its client copy's Entity.baseTick does.
        let store = &self.client.replica_store;
        let poses = &self.client.replicas;
        for (key, m) in lp.common.lv.bodies.mobs.iter_mut() {
            if &*m.kind.id != "minecraft:iron_golem" {
                continue;
            }
            let (Some(base), Some(pose)) = (store.base(key), poses.live_pose(key)) else {
                continue;
            };
            let position = base.position();
            let movement = position.subtract(pose.old_pos);
            let moving =
                movement.x * movement.x + movement.z * movement.z > f64::from(2.5000003E-7_f32);
            if moving && m.random.next_int_bound(5).unwrap_or(1) == 0 {
                runners.push((position, movement, None, f64::from(m.width()), Some(key)));
            }
        }
        for (key, m) in lp.common.lv.bodies.mobs.iter() {
            let (Some(base), Some(pose)) = (store.base(key), poses.live_pose(key)) else {
                continue;
            };
            let position = base.position();
            // Another player's fluids aren't known here: none where they stand.
            let feet = [
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            ];
            if &*m.kind.id == "minecraft:iron_golem" {
                continue;
            }
            let movement = position.subtract(pose.old_pos);
            let Some(synced) = sunrise_sim::mobs::mob_synced_ref(store, key) else {
                continue;
            };
            if synced.sprinting()
                && !synced.crouching()
                && synced.alive()
                && &*m.kind.id == "minecraft:player"
                && self
                    .common
                    .res
                    .facts()
                    .get(lp.common.lv.world.block(feet[0], feet[1], feet[2]))
                    .fluid_level
                    == 0
            {
                runners.push((position, movement, None, f64::from(0.6f32), Some(key)));
            }
        }
        for (position, movement, support, width, mob) in runners {
            self.sprint_particle(lp, position, movement, support, width, |game, lp| {
                // this.random: a mob's own, so one walking out of sight leaves
                // the particles' random alone. The window's player has none of
                // its own here; the particles' random stands in for it.
                let r = match mob {
                    Some(key) => &mut lp.common.lv.bodies.mobs.get_mut(key)?.random,
                    None => game.client.particles.0.random(),
                };
                Some((r.next_double(), r.next_double()))
            });
        }
    }

    /// Spawn sprint particles when called explicitly by a client mod. A
    /// valid entity returns true even if the block beneath it is invisible.
    /// Returns false for stale, untracked, server-side, or unsupported entities.
    pub(in crate::game) fn entity_sprint_particles(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        entity: EntityRef,
    ) -> bool {
        use sunrise_gameplay_common::game::commands_common::Target;
        let Some(target) = self.native_client_entity_target(lp, entity) else {
            return false;
        };
        let Some([x, y, z]) = self.entity_position(lp, entity) else {
            return false;
        };
        let Some([vx, vy, vz]) = self.entity_delta_movement(lp, entity) else {
            return false;
        };
        let Some([min, max]) = self.entity_bounding_box(lp, entity) else {
            return false;
        };
        let mob = match target {
            Target::Mob(id) => match self.client.replicas.key_by_wire_i32(id as i32) {
                Some(key) => Some(key),
                None => return false,
            },
            _ => None,
        };
        let support = match target {
            Target::Player => lp
                .common
                .pl
                .player
                .as_ref()
                .and_then(|p| p.ground.supporting_block)
                .map(|p| [p.x, p.y, p.z]),
            Target::Mob(_) => mob
                .and_then(|key| lp.common.lv.bodies.mobs.get(key))
                .and_then(|m| m.ground.supporting_block)
                .map(|p| [p.x, p.y, p.z]),
            _ => None,
        };
        self.sprint_particle(
            lp,
            Vec3::new(x, y, z),
            Vec3::new(vx, vy, vz),
            support,
            max[0] - min[0],
            |game, lp| {
                let random = match mob {
                    Some(key) => &mut lp.common.lv.bodies.mobs.get_mut(key)?.random,
                    None => game.client.particles.0.random(),
                };
                Some((random.next_double(), random.next_double()))
            },
        );
        true
    }

    /// `Entity.spawnSprintParticle`: one dust crumb of the block under the
    /// feet at `position` (`getOnPosLegacy`), thrown back against `movement`,
    /// unless that block is invisible. `offsets` draws the two random
    /// `nextDouble`s for x and z (the entity's random in vanilla).
    pub(in crate::game::client_side) fn sprint_particle(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        position: Vec3,
        movement: Vec3,
        support: Option<[i32; 3]>,
        width: f64,
        offsets: impl FnOnce(&mut Self, &mut crate::game::ClientTurn) -> Option<(f64, f64)>,
    ) {
        // Entity.getOnPosLegacy: getOnPos(0.2).
        let below = (position.y - f64::from(0.2f32)).floor() as i32;
        let tall = |game: &Self, s: [i32; 3]| {
            let name = game.block_name(lp, s);
            [
                "minecraft:fences",
                "minecraft:walls",
                "minecraft:fence_gates",
            ]
            .iter()
            .any(|tag| game.named_block_in_tag(tag, &name))
        };
        let at = match support {
            Some(s) if tall(self, s) => s,
            Some(s) => [s[0], below, s[2]],
            None => [position.x.floor() as i32, below, position.z.floor() as i32],
        };
        let state = lp.common.lv.world.block(at[0], at[1], at[2]);
        if self.common.res.facts().get(state).render_shape == RenderShape::Invisible {
            return;
        }
        let Some((sprite, tint)) = self.particle_sprite(lp, state, at) else {
            return;
        };
        let Some((rx, rz)) = offsets(self, lp) else {
            return;
        };
        let mut x = position.x + (rx - 0.5) * width;
        let mut z = position.z + (rz - 0.5) * width;
        // Clamped into the block when the feet are in another column.
        if position.x.floor() as i32 != at[0] {
            x = x.clamp(f64::from(at[0]), f64::from(at[0]) + 1.0);
        }
        if position.z.floor() as i32 != at[2] {
            z = z.clamp(f64::from(at[2]), f64::from(at[2]) + 1.0);
        }
        self.client.particles.0.add(
            &ParticleOptions::block(ParticleType::Block, sprite, tint)
                .with_source(&self.common.res.facts().get(state).name),
            [x, position.y + 0.1, z],
            [movement.x * -4.0, 1.5, movement.z * -4.0],
        );
    }

    /// `LivingEntity.tickEffects` on a client: the swirls around an entity
    /// with visible effects, from the particles its synched data lists. The
    /// window's player has its own effects, a server's mobs and players the
    /// list the server sent, and the mobs and guests of a game in the frame
    /// theirs.
    pub fn effect_swirls(&mut self, lp: &mut crate::game::ClientTurn) {
        // `ITEM_SLIME` and `ITEM_COBWEB` crumbs draw the item's model, which
        // `BreakingItemParticle`'s providers resolve as they spawn: the sprites
        // are kept per type here, and this resolves them once (it returns at
        // once after).
        self.ensure_item_particle_sprites(lp);
        let level = ParticleLevel::new(
            &lp.common.lv.world,
            self.common.res.facts(),
            self.common.collision,
        );
        let invisible = self.own_invisible(lp);
        if let Some(p) = lp.common.pl.player.as_mut() {
            let effects = &lp.common.pl.potion_effects.list;
            let list: Vec<_> = effects
                .iter()
                .filter(|e| e.visible)
                .filter_map(|e| effect_particle(e.id, e.ambient))
                .collect();
            Swirl {
                feet: p.position,
                size: (
                    f64::from(p.dimensions.width),
                    f64::from(p.dimensions.height),
                ),
                list: &list,
                ambient: effects.iter().filter(|e| e.visible).all(|e| e.ambient),
                invisible,
            }
            .tick(&mut self.client.particles.0, &level, &mut p.random);
        }
        for (key, m) in lp.common.lv.bodies.mobs.iter() {
            // A mob with no effects swirls nothing: skipped before its size
            // is worked out, which every mob in a crowded world would pay
            // for (#14053).
            let Some(synced) = sunrise_sim::mobs::mob_synced_ref(&self.client.replica_store, key)
            else {
                continue;
            };
            if !synced.alive()
                || (m.extra.effect_particles.is_empty() && m.extra.effects.is_empty())
            {
                continue;
            }
            let invisible = synced.invisible();
            let Some(base) = self.client.replica_store.base(key) else {
                continue;
            };
            let feet = base.position();
            let size = (f64::from(m.width()), f64::from(m.height()));
            // `DATA_EFFECT_AMBIENCE_ID`, the synched slot both kinds of mob read.
            let Some(ambient) = self
                .client
                .replica_store
                .body(key)
                .and_then(|body| body.effect_ambient())
            else {
                continue;
            };
            // `LivingEntity.tickEffects` draws from the entity's own `random`.
            let Some(random) = self.client.replica_store.random_mut(key) else {
                continue;
            };
            if m.extra.effect_particles.is_empty() {
                // A mob of this game: its own effects, visible, each faint when ambient.
                let list: Vec<_> = m
                    .extra
                    .effects
                    .iter()
                    .filter(|e| !m.extra.hidden_effects.contains(&e.id))
                    .filter_map(|e| effect_particle(e.id, m.extra.ambient_effects.contains(&e.id)))
                    .collect();
                Swirl {
                    feet,
                    size,
                    list: &list,
                    ambient,
                    invisible,
                }
                .tick(&mut self.client.particles.0, &level, random);
            } else {
                Swirl {
                    feet,
                    size,
                    list: &m.extra.effect_particles,
                    ambient,
                    invisible,
                }
                .tick(&mut self.client.particles.0, &level, random);
            }
        }
    }
}

/// What `LivingEntity.tickEffects`' client branch swirls around one entity.
struct Swirl<'a> {
    feet: Vec3,
    size: (f64, f64),
    list: &'a [ParticleOptions],
    ambient: bool,
    invisible: bool,
}

impl Swirl<'_> {
    /// One tick, drawing from the entity's own `random`: one in four (fifteen invisible, five times rarer ambient).
    fn tick(
        &self,
        particles: &mut ParticleEngine,
        level: &ParticleLevel<'_>,
        r: &mut EntityRandom,
    ) {
        let Self {
            feet,
            size,
            list,
            ambient,
            invisible,
        } = *self;
        if list.is_empty() {
            return;
        }
        let bound = if invisible { 15 } else { 4 } * if ambient { 5 } else { 1 };
        let Ok(0) = r.next_int_bound(bound) else {
            return;
        };
        // Util.getRandom, then getRandomX(0.5), getRandomY and getRandomZ.
        let pick = r.next_int_bound(list.len() as i32).unwrap_or_default() as usize;
        let x = feet.x + size.0 * (2.0 * r.next_double() - 1.0) * 0.5;
        let y = feet.y + size.1 * r.next_double();
        let z = feet.z + size.0 * (2.0 * r.next_double() - 1.0) * 0.5;
        particles.add_with(Some(level), &list[pick], [x, y, z], [1.0; 3], false, false);
    }
}

use sunrise_gameplay_common::game::tables::WorldTablesExt as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

#[cfg(test)]
mod sprint_handle_tests {
    use mod_api::{ClientHost, EntityId, EntityRef, Incarnation, WorldEpoch};
    use std::sync::Arc;
    use sunrise_core::geometry::Vec3;
    use sunrise_level::chunk::Chunk;
    use sunrise_sim::motion::PlayerMotion;

    #[test]
    #[ignore = "daily"]
    fn client_entity_sprint_particles_use_the_local_block_and_reject_stale_handles() {
        super::super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
            let _server = super::super::native_client_session::tests::logged_client(game, lp);
            lp.common.pl.player.set_live(PlayerMotion::new(
                game.motion,
                Vec3::new(0.5, 64.0, 0.5),
            ));
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            let stone = game
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            lp.common.lv.world.set(0, 63, 0, stone).unwrap();
            assert_eq!(lp.common.lv.world.block(0, 63, 0), stone);
            assert!(
                game.particle_sprite(lp, stone, [0, 63, 0]).is_some(),
                "stone sprite missing"
            );
            game.client.particles.0.requested = Some(Vec::new());
            use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
            let entity = game.entity(lp, 7).unwrap();
            let host: &mut dyn ClientHost = &mut crate::game::client_side::ClientAt { g: &mut *game, lp: &mut *lp };
            assert!(entity.sprint_particles(host));
            let requests = game.client.particles.0.requested.as_ref().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].1[1], 64.1);
            let stale = EntityRef::new(WorldEpoch::new(0), EntityId::new(7).unwrap(), Incarnation::ENTITY);
            assert!(!stale.sprint_particles(&mut crate::game::client_side::ClientAt { g: &mut *game, lp: &mut *lp }));
            game.client.remote.as_mut().unwrap().logged_in = false;
            assert!(!entity.sprint_particles(&mut crate::game::client_side::ClientAt { g: &mut *game, lp: &mut *lp }));
            assert_eq!(game.client.particles.0.requested.as_ref().unwrap().len(), 1);
        })
        });
    }
}
