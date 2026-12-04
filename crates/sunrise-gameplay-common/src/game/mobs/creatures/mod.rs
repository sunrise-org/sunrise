//! Mobs in the game loop: ticking with entity snapshots, natural and
//! chunk-generation spawning (`NaturalSpawner`), mob events (attacks,
//! breeding, conversions, drops), projectiles, player interactions
//! (feeding, shearing, milking, spawn eggs, throwing) and rendering.
#[path = "../../creatures/biome_facts.rs"]
pub mod biome_facts;
pub mod borrowed_tick;
pub mod breeding;
pub mod living_draw;
pub use living_draw::LivingFrame;
pub mod player_loot_entity;
pub mod projectile_targets;
#[allow(unused_imports)]
pub use projectile_targets::{NonMobHit, ProjectileHitInfo, TargetQuery};
#[allow(unused_imports)]
pub use sunrise_gameplay_common::projectile_world::ProjWorld;
pub mod pufferfish_player;
#[cfg(any(test, feature = "test-support"))]
pub mod render_fixture;
pub mod world_view;
#[allow(unused_imports)]
pub use super::api_values::TryIntoApi;
pub use super::{Dim, InteractTarget, view_vector};
pub use std::sync::Arc;
pub use sunrise_core::{
    geometry::{Aabb, Vec3},
    position::BlockPos,
    random::RandomSource,
};
#[allow(unused_imports)]
pub use sunrise_game_data::Result;
#[allow(unused_imports)]
pub use sunrise_items::{
    blocks::Fluid,
    items::{ItemStack, Items},
};
#[allow(unused_imports)]
pub use sunrise_sim::{
    crafting::Recipes,
    entities::arrows::EntityHit,
    health::{Attack, HurtSource, Hurting, Knock},
    mobs::{
        Damage, DamageKind, Mob, MobEvent, MobWorld, PlayerView, Seen, SpawnSetup, Species, Who,
        spawning::{self, BiomeFacts},
    },
    projectiles::{Hit, Projectile, ProjectileKind},
};

/// `AbstractArrow.onHitEntity` when `hurtOrSimulate` returned false.
/// An enderman that teleported (`projectileReceivesSideEffectsOnHit` is
/// false) leaves the arrow in flight. Every other refusal, including
/// `Shulker.hurtServer` while `isClosed()`, is
/// `deflect(ProjectileDeflection.REVERSE, entity, owner, false, 0.2)`.
pub fn arrow_miss(dodged: bool) -> EntityHit {
    if dodged {
        EntityHit::Dodged
    } else {
        EntityHit::Refused
    }
}

pub fn arrow_sound_name(sound: sunrise_sim::entities::arrows::ArrowSound) -> &'static str {
    use sunrise_sim::entities::arrows::ArrowSound;
    match sound {
        ArrowSound::Splash => "minecraft:entity.generic.splash",
        ArrowSound::HitGround => "minecraft:entity.arrow.hit",
        ArrowSound::CrossbowHit => "minecraft:item.crossbow.hit",
        ArrowSound::Extinguish => "minecraft:entity.generic.extinguish_fire",
        ArrowSound::TridentHitGround => "minecraft:item.trident.hit_ground",
        ArrowSound::TridentHit => "minecraft:item.trident.hit",
    }
}
pub type SpawnReason = sunrise_sim::mobs::spawn_rules::Reason;

/// Whether vanilla calls `finalizeSpawn` for a mob a spawn site makes, and with
/// which reason. The reason is vanilla's `EntitySpawnReason` at that site.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SpawnSite {
    /// Vanilla calls `finalizeSpawn` with this reason: `finalize_spawn` is told.
    Finalizing(SpawnReason),
    /// Vanilla creates the mob without `finalizeSpawn` (a breeding, a block's or
    /// an item's mob): the game finalizes it as before, and no mod is told.
    Plain,
    Raw,
}

pub mod death_source;
pub mod death_weapon;
#[allow(unused_imports)]
pub use death_source::death_hurt_source;

/// A dying entity whose items drop (`LivingDropsEvent`).
pub struct DyingDrops<'a> {
    pub entity: u32,
    pub kind: &'a str,
    /// The UUID of a dying player.
    pub player: Option<u128>,
    /// The death's source; none when no mod listens.
    pub source: Option<HurtSource<'a>>,
    /// Whether a player hurt it within 100 ticks.
    pub recently_hit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownCause {
    Infer,
    None,
    Attack,
    Entity(u32),
}

/// A queued mod sound and how it is delivered.
pub struct NativeSound {
    pub dimension: &'static str,
    pub sound: String,
    /// A direct holder, with or without a fixed broadcast radius.
    pub inline_range: Option<Option<f32>>,
    pub at: [f64; 3],
    pub source: i32,
    pub volume: f32,
    pub pitch: f32,
    pub seed: i64,
    /// The connection of a player who doesn't hear it, as
    /// `Level.playSound(except, ...)`.
    pub except: Option<u32>,
    /// The entity the sound follows (`ClientboundSoundEntityPacket`), sent
    /// from `at`, where it was when the mod queued the sound.
    pub entity: Option<i32>,
    /// True when queued from inside a `play_level_sound_at_*` listener so the tick flush validates
    /// and delivers the sound without re-dispatching level-sound listeners.
    pub skip_hooks: bool,
}

/// Shared state for the mob runs in one entity pass.
pub struct MobDrawFrame<'a> {
    pub living: LivingFrame<'a>,
    pub precheck: bool,
}

#[derive(Default)]
pub struct NormalActionFrame {
    pub events: std::collections::VecDeque<MobEvent>,
    pub broke: Vec<u32>,
    pub actor: Option<u32>,
}
#[derive(Default)]
pub struct NormalMobActions {
    pub root: NormalActionFrame,
    pub nested: Vec<NormalActionFrame>,
}
impl NormalMobActions {
    pub fn new(events: Vec<MobEvent>) -> Self {
        Self {
            root: NormalActionFrame {
                events: events.into(),
                broke: Vec::new(),
                actor: None,
            },
            nested: Vec::new(),
        }
    }
}
pub struct MobOutputBatch {
    pub normal: NormalMobActions,
    pub guests: Vec<(u32, u32, MobEvent)>,
}
#[derive(Default)]
pub struct PendingMobBatch {
    pub batches: std::collections::VecDeque<MobOutputBatch>,
    pub pushes: sunrise_sim::mobs::PendingPushes,
}

/// Remove the current action before dispatch; retain only the unentered tail on unwind.
pub struct RemainingActions<'a, T> {
    pub(in crate::game) remaining: std::vec::IntoIter<T>,
    pub(in crate::game) target: &'a mut Vec<T>,
}
impl<'a, T> RemainingActions<'a, T> {
    pub fn new(target: &'a mut Vec<T>) -> Self {
        Self {
            remaining: std::mem::take(target).into_iter(),
            target,
        }
    }
}
impl<T> Iterator for RemainingActions<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.remaining.next()
    }
}
impl<T> Drop for RemainingActions<'_, T> {
    fn drop(&mut self) {
        let remaining = std::mem::replace(&mut self.remaining, Vec::new().into_iter());
        *self.target = remaining.collect();
    }
}

/// Cached raw registration predicates for server `MobWorld` construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MobHookMask(u16);

impl MobHookMask {
    const MOB_HOOKS: u16 = 1 << 0;
    const GOAL_HOST: u16 = 1 << 1;
    const ANIMAL_TAME: u16 = 1 << 2;
    const LIVING_DESTROY_BLOCK: u16 = 1 << 3;
    const BABY_SPAWN: u16 = 1 << 4;

    pub fn poll() -> Self {
        let mut bits = 0u16;
        if [
            mod_api::HookId::EndermanAnger,
            mod_api::HookId::GazeDisguise,
            mod_api::HookId::EntityMobGriefing,
            mod_api::HookId::LivingVisibility,
            mod_api::HookId::LivingChangeTarget,
        ]
        .into_iter()
        .any(mod_api::__private::listened)
            || [
                mod_api::HookId::CanEntityDestroy,
                mod_api::HookId::BlockPathType,
                mod_api::HookId::AdjacentBlockPathType,
            ]
            .into_iter()
            .any(mod_api::__private::has_scoped_hook)
        {
            bits |= Self::MOB_HOOKS;
        }
        if [
            mod_api::HookId::RegisterGoals,
            mod_api::HookId::RegisterBehaviors,
        ]
        .into_iter()
        .any(mod_api::__private::has_scoped_hook)
            || mod_api::__private::listened(mod_api::HookId::LivingChangeTarget)
        {
            bits |= Self::GOAL_HOST;
        }
        if mod_api::__private::listened(mod_api::HookId::AnimalTame) {
            bits |= Self::ANIMAL_TAME;
        }
        if mod_api::__private::listened(mod_api::HookId::LivingDestroyBlock) {
            bits |= Self::LIVING_DESTROY_BLOCK;
        }
        if mod_api::__private::listened(mod_api::HookId::BabyEntitySpawn) {
            bits |= Self::BABY_SPAWN;
        }
        Self(bits)
    }

    pub const fn mob_hooks(self) -> bool {
        self.0 & Self::MOB_HOOKS != 0
    }

    pub const fn goal_host(self) -> bool {
        self.0 & Self::GOAL_HOST != 0
    }

    pub const fn animal_tame(self) -> bool {
        self.0 & Self::ANIMAL_TAME != 0
    }

    pub const fn living_destroy_block(self) -> bool {
        self.0 & Self::LIVING_DESTROY_BLOCK != 0
    }

    pub const fn baby_spawn(self) -> bool {
        self.0 & Self::BABY_SPAWN != 0
    }
}

/// Mob-system state owned by the game.
#[derive(Default)]
pub struct Creatures {
    /// Reusable kind-name buffer for `native_other_tick_alone`.
    pub tick_hooks: super::native_ticks::TickBuffers,
    /// The guests (by connection) whose `ServerPlayer.tick` a mod's Pre canceled this tick:
    /// every part of it skips them (game/network/lan_actions/tick.rs).
    pub canceled_players: Vec<u32>,
    /// The snapshot's buffer between ticks, empty: ~400 bytes a mob, so
    /// thousands of mobs would allocate and free megabytes every tick.
    pub seen_buf: Vec<Seen>,
    /// Per-tick scratch retained between creature ticks.
    pub event_buf: Vec<MobEvent>,
    pub keep_buf: Vec<bool>,
    pub seen_grid: sunrise_sim::mobs::seen_grid::SeenGrid,
    pub seen_index: sunrise_level::fast_hash::FxHashMap<u32, u32>,
    pub villager_slots_buf: Vec<u32>,
    pub solid_slots_buf: Vec<u32>,
    pub pickable_projectile_targets: Vec<sunrise_sim::projectiles::TargetCandidate>,
    pub arrow_hit_scratch: sunrise_sim::entities::arrows::ArrowHitScratch,
    /// For each arrow an entity hit in this projectile tick, the projectiles
    /// that ticked after it and stayed, in order: a bounced one goes back
    /// before the first still listed (`finish_arrow_hit`).
    pub bounced_followers: Vec<(u32, Vec<u32>)>,
    pub pending: std::collections::HashMap<&'static str, PendingMobBatch>,
    /// The mobs whose own tick ran in the last `tick_creature_entities`:
    /// `ServerLevel.tick` ticks only the entities in entity-ticking range, so
    /// what the passes after the loop do for a mob's `aiStep`, goals or brain
    /// (pickups, item searches) is for these alone.
    pub ticked: sunrise_level::fast_hash::FxHashSet<u32>,
    pub deferred_hits: bool,
    /// The game time of the spear rows below, and for each attacker the latest contact
    /// whose `setLastHurtMob` was applied then. A player's row is delivered after the
    /// attacker's other rows, so an earlier contact never overwrites a later one.
    pub(in crate::game) stab_memory: (i64, sunrise_level::fast_hash::FxHashMap<u32, usize>),
    /// When each player last put a parrot on a shoulder (`timeEntitySatOnShoulder`).
    pub shoulder_time: std::collections::HashMap<[i32; 4], i64>,
    /// Each level's custom spawners, built when the level opens and dropped on unload.
    pub custom_spawners: std::collections::HashMap<super::Dim, mod_api::__private::CustomSpawners>,
    /// True while `ask_level_sound` is running `play_level_sound_at_*` listeners so sounds emitted
    /// from inside a listener are not re-dispatched to level-sound hooks.
    pub asking_level_sound: bool,
    /// Cached raw mob-world hook subscription bits keyed by the active hook tables.
    pub mob_hook_mask: std::cell::Cell<Option<(mod_api::__private::HookTableKey, MobHookMask)>>,
}

impl Creatures {
    /// Returns the cached raw mob-world hook mask, recomputing when the active hook tables change.
    pub fn mob_hook_mask(&self) -> MobHookMask {
        let key = mod_api::__private::hook_table_key();
        if let Some((cached_key, mask)) = self.mob_hook_mask.get()
            && cached_key == key
        {
            return mask;
        }
        let mask = MobHookMask::poll();
        self.mob_hook_mask.set(Some((key, mask)));
        mask
    }
}
/// `Projectile.isPickable`: a projectile in `#minecraft:redirectable_projectile`
/// (a ghast's fireball and both wind charges) is pickable, so another
/// projectile's `ProjectileUtil.getEntityHitResult` can strike it
/// (`Projectile.onHit` then redirects it). `PICKABLE_PROJECTILE_IDS + j` is
/// `projectiles[j]` during `tick_projectiles`, below the dragon's reserved ids.
#[cfg(test)]
pub const PICKABLE_PROJECTILE_IDS: u32 = crate::game::dragon_common::SPECIAL - 0x10000;

/// The index of the projectile a `pickable_projectile_hitboxes` id stands for.
#[cfg(test)]
pub fn pickable_projectile_hit(id: u32) -> Option<usize> {
    (PICKABLE_PROJECTILE_IDS..crate::game::dragon_common::SPECIAL)
        .contains(&id)
        .then(|| (id - PICKABLE_PROJECTILE_IDS) as usize)
}

#[cfg(test)]
pub fn pickable_projectile_hitboxes_into(
    projectiles: &[Projectile],
    alive: &[bool],
    skip: usize,
    tags: &sunrise_items::items::EntityTypeTags,
    out: &mut Vec<(Who, Aabb)>,
) {
    let redirectable = |q: &Projectile| {
        !q.stuck
            && tags.has_flag(
                q.entity_type(),
                sunrise_items::items::EntityTypeTags::REDIRECTABLE_PROJECTILE,
            )
    };
    out.clear();
    out.extend(
        projectiles
            .iter()
            .enumerate()
            .filter(|(j, q)| *j != skip && alive[*j] && redirectable(q))
            .map(|(j, q)| (Who::Mob(PICKABLE_PROJECTILE_IDS + j as u32), q.aabb())),
    );
}

/// Where an arrow an entity turned back goes back among `projectiles`: before
/// the first of `followers` (the projectiles that ticked after it and stayed,
/// in order) still listed, else last. Spawns restored ahead of the survivors
/// and settled impacts can leave the list out of join order, so its place is
/// taken from the tick, not from the join numbers.
pub fn bounced_place(projectiles: &[Projectile], followers: &[u32]) -> usize {
    followers
        .iter()
        .find_map(|id| projectiles.iter().position(|q| q.core.id == *id))
        .unwrap_or(projectiles.len())
}

#[cfg(test)]
pub fn pickable_projectile_hitboxes(
    projectiles: &[Projectile],
    alive: &[bool],
    skip: usize,
    tags: &sunrise_items::items::EntityTypeTags,
) -> Vec<(Who, Aabb)> {
    let mut out = Vec::new();
    pickable_projectile_hitboxes_into(projectiles, alive, skip, tags, &mut out);
    out
}

#[inline(always)]
pub fn seen(m: &Mob, player: Option<[i32; 4]>, items: &Items) -> Seen {
    m.seen(player, items)
}

/// Whether a mob a packet named may take the click: `mob_hit` skips a mob in
/// its death animation, the one the player rides (it shares the player's root
/// vehicle) and the camera entity the pick starts from, so a packet that names
/// one of those does nothing rather than reaching the feed, shear, leash or
/// name paths the pick path refuses.
pub fn named_mob_pickable(alive: bool, id: u32, riding: Option<u32>, camera: Option<u32>) -> bool {
    alive && Some(id) != riding && Some(id) != camera
}

/// What an entity drew on the GPU path: the skin frame's mark before its draws, and their
/// camera-relative bounds (`cull_skinned`).
pub type Skinned = Option<((usize, usize, u32), Option<(glam::Vec3, glam::Vec3)>)>;

/// What a block's `onProjectileHit` reads of the projectile that struck it:
/// a thrown projectile ([`ProjectileHitter::of`]) or a fishing bobber
/// (`FishingHook.onHitBlock` calls `Projectile.onHitBlock` too).
#[derive(Clone, Copy, Debug)]
pub struct ProjectileHitter {
    /// `Projectile.getOwner`.
    pub owner: Option<Who>,
    /// On a server, the guest (by connection) who owns it.
    pub guest: Option<u32>,
    /// An `AbstractArrow` (a target block resets after 20 ticks, not 8).
    pub arrow: bool,
    /// Its entity type, for `target_hit`'s projectile predicate.
    pub kind: &'static str,
    pub position: Vec3,
}
impl ProjectileHitter {
    pub fn of(p: &Projectile) -> Self {
        Self {
            owner: p.owner,
            guest: p.guest,
            arrow: p.arrow.is_some(),
            kind: p.entity_type(),
            position: p.core.position,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OrbOrder {
    BeforeChild,
    AfterChild,
}

impl crate::game::CommonGame<'_> {
    /// Initializes sulfur cubes' missing attribute maps from defaults and saved attributes before applying body modifiers.
    pub fn init_sulfur_attribute_maps(&mut self, lp: &mut crate::game::CommonTurn) {
        for m in &mut lp.lv.entities.mobs {
            if m.species() == sunrise_sim::mobs::Species::SulfurCube {
                sunrise_sim::mobs::finalize::attribute_map(m, self.motion.attributes());
            }
        }
    }
    /// Biome facts at a position for finalizeSpawn and variant rules.
    pub fn biome_facts(&self, lp: &crate::game::CommonTurn, x: i32, y: i32, z: i32) -> BiomeFacts {
        biome_facts::biome_facts_in(
            &lp.lv.world,
            world_biomes!(self),
            self.res.mob_data(),
            x,
            y,
            z,
        )
    }
    /// Default position for a summon command (3 blocks in front of the player).
    pub fn default_summon_position(&self, lp: &crate::game::CommonTurn) -> Result<[f64; 3]> {
        let p = lp.pl.player.as_ref().ok_or("no player yet")?;
        let d = view_vector(lp.pl.yaw, 0.0);
        Ok([
            p.position.x + d[0] * 3.0,
            p.position.y,
            p.position.z + d[2] * 3.0,
        ])
    }
    /// The `mobs` command: nearby mobs with position, health and running goals.
    pub fn control_mobs(&self, lp: &crate::game::CommonTurn, radius: f64) -> serde_json::Value {
        let center = lp.pl.player.as_ref().map_or(Vec3::ZERO, |p| p.position);
        self.control_mobs_at(lp, radius, center)
    }
    pub fn control_mobs_at(
        &self,
        lp: &crate::game::CommonTurn,
        radius: f64,
        center: Vec3,
    ) -> serde_json::Value {
        let list: Vec<serde_json::Value> = lp.lv.entities.mobs
            .iter()
            .filter(|m| m.distance_sqr(center) <= radius * radius)
            .map(|m| {
                let mut state = serde_json::json!({
                    "id": m.core.id,
                    "kind": m.kind.id,
                    "pos": [m.core.position.x, m.core.position.y, m.core.position.z],
                    "health": m.health,
                    "baby": m.is_baby(),
                    "target": m.ai.target.map(|t| format!("{t:?}")),
                    "goals": m.ai.goals.running_names(),
                    "held": m.extra.main_hand_id(),
                    "mount": m.extra.mount,
                    "rider": m.extra.rider,
                    // A player's input this tick, and whether it steers.
                    "ridden": m.rider.map(|r| r.steer),
                    "controlled": sunrise_sim::mobs::equine::controlled(m),
                    "saddled": m.extra.saddled(),
                    "enchants": sunrise_sim::mobs::gear::gear(m).map(|g| g.slots.iter().map(|s| s.iter().map(|(e, l)| format!("{e}:{l}")).collect::<Vec<_>>()).collect::<Vec<_>>()),
                    "ints": m.extra.ints,
                    "pois": [m.extra.home, m.extra.bed, m.extra.meeting],
                    "profession": m.extra.profession.index(),
                    "targets": m.ai.targets.running_names(),
                    "path": m.ai.nav.path.as_ref().map(|p| p.nodes.len() - p.next.min(p.nodes.len())),
                    "on_ground": m.ground.on_ground,
                    "variant": m.extra.variant,
                    "color": m.extra.color,
                    "sheared": m.extra.sheared,
                    "burning": m.fire_ticks > 0,
                    "size": m.extra.size,
                    "leash": m.extra.leash.map(|h| format!("{h:?}")),
                    "tame": m.extra.tame,
                    // TamableAnimal.isInSittingPose, what this side draws: a server's client
                    // has only that bit of DATA_FLAGS_ID, never the saved order to sit.
                    "sitting": m.extra.sitting_pose,
                    "temper": if sunrise_sim::mobs::equine::is_equine(m.species()) {
                        sunrise_sim::mobs::equine::temper(m)
                    } else { i32::from(m.extra.variant3) },
                    "chested": m.extra.chested,
                });
                // Set apart: one json! with every key goes past the default macro recursion
                // limit, and sunrise-client can't raise it (#8169).
                state["head"] = m.extra.head_id().into();
                state["body"] = m.extra.body_id().into();
                state["warden"] = serde_json::json!(sunrise_sim::mobs::warden::describe(m));
                state["villager"] = serde_json::json!(sunrise_sim::mobs::villager::ext(m).map(|e| serde_json::json!({
                    "food_level": e.food_level,
                    "inventory": e.inventory.iter().map(|s| format!("{}x{}", s.count, s.item)).collect::<Vec<_>>(),
                    "gossips": e.gossips.len(),
                    "last_slept": e.last_slept,
                    "raid": e.raid,
                })));
                state["raider"] = serde_json::json!(sunrise_sim::mobs::raider::state(m).map(|s| serde_json::json!({
                    "raid": s.raid_id,
                    "wave": s.wave,
                    "leader": s.patrol_leader,
                    "patrolling": s.patrolling,
                    "patrol_target": s.patrol_target,
                    "vehicle": m.extra.mount,
                })));
                // Drawn seated (Entity.isPassenger).
                state["passenger"] = m.extra.passenger.into();
                state["guardian_beam"] = serde_json::json!(sunrise_sim::mobs::guardian::beam(m, 0.0));
                state
            })
            .collect();
        serde_json::json!({ "count": lp.lv.entities.mobs.len(), "near": list, "projectiles": lp.lv.entities.projectiles.len() })
    }
    /// Highest motion-blocking (no leaves) block + 1 (Heightmap MOTION_BLOCKING_NO_LEAVES).
    pub fn motion_top(&self, lp: &crate::game::CommonTurn, x: i32, z: i32) -> i32 {
        self.motion_top_in(&lp.lv.world, lp.lv.dim(), x, z)
    }
    /// [`Self::motion_top`] in the loaded level `world` of `dim`.
    pub fn motion_top_in(
        &self,
        world: &sunrise_level::world::World,
        dim: Dim,
        x: i32,
        z: i32,
    ) -> i32 {
        let top = if dim == Dim::Nether { 127 } else { 319 };
        for y in (world.bottom_y()..=top).rev() {
            let f = self.res.facts().get(world.block(x, y, z));
            if (f.full_collision || f.fluid != Fluid::None) && !f.name.ends_with("leaves") {
                return y + 1;
            }
        }
        world.bottom_y()
    }
    /// `ServerLevel.getCurrentDifficultyAt` in the level in place.
    pub fn local_difficulty(
        &self,
        lp: &crate::game::CommonTurn,
        at: [f64; 3],
    ) -> spawning::LocalDifficulty {
        local_difficulty_in(
            &lp.lv.world,
            self.day_time(&lp.lv),
            self.level_data.health_rules,
            at,
        )
    }

    /// `Entity.igniteForSeconds`: `seconds * 20` ticks of fire, scaled by the
    /// target's burning-time attribute.
    pub fn ignite_entity(
        &mut self,
        lp: &mut crate::game::CommonTurn,
        target: Who,
        seconds: i32,
    ) -> Result<()> {
        match target {
            Who::Player => {
                if !lp.pl.creative
                    && let Some(p) = lp.pl.player.as_mut()
                {
                    p.ignite_for_ticks(seconds * 20)?;
                }
            }
            Who::Mob(id) => {
                if let Some(m) = lp.lv.entities.mobs.iter_mut().find(|m| m.core.id == id) {
                    m.ignite_for_ticks(seconds * 20);
                }
            }
        }
        Ok(())
    }

    pub fn apply_setup(&mut self, lp: &mut crate::game::CommonTurn, id: u32, setup: &SpawnSetup) {
        let Some(m) = lp.lv.entities.mobs.iter_mut().find(|m| m.core.id == id) else {
            return;
        };
        if setup.baby {
            m.extra.age = -24000;
        }
        if setup.nausea {
            m.add_effect("minecraft:nausea", 200, 0);
        }
        if setup.size > 0 {
            m.extra.size = setup.size;
        }
        m.yaw = setup.yaw;
        m.body_yaw = setup.yaw;
        m.head_yaw = setup.yaw;
        m.core.velocity = Vec3::new(setup.velocity[0], setup.velocity[1], setup.velocity[2]);
        if let Some(h) = setup.health {
            m.health = h;
        }
        if let Some(v) = setup.variant {
            m.extra.variant = v;
        }
        if let Some(owner) = setup.owner_mob {
            m.extra.counter2 = owner as i32;
        }
        if let Some(home) = setup.home {
            m.extra.home = Some(home);
        }
        if let Some(life) = setup.life {
            m.extra.egg_time = life;
        }
    }

    /// The level as arrows see it, parameterized by side-owned hooks and owner table.
    pub fn arrow_scene_with<'s>(
        &'s self,
        lp: &'s crate::game::CommonTurn,
        rain: &'s dyn Fn(BlockPos) -> bool,
        mob_hooks: Option<&'s dyn sunrise_sim::mobs::MobHooks>,
        owners: &'s dyn sunrise_sim::entities::arrows::OwnerLookup,
    ) -> sunrise_sim::entities::arrows::ArrowScene<'s, 's> {
        sunrise_sim::entities::arrows::ArrowScene {
            world: &lp.lv.world,
            registry: self.pack.assets.registry,
            facts: self.res.facts(),
            collision: self.collision,
            fluids: &self.motion.fluids,
            loop_context: &self.loop_context,
            raining: rain,
            mob_griefing: self
                .ui
                .rules
                .bool_at(sunrise_game_data::gamerules::vanilla::MOB_GRIEFING),
            tnt_explodes: self
                .ui
                .rules
                .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES),
            mob_hooks,
            owners,
        }
    }

    /// Re-insert a projectile that remains alive after entity hit dispatch, preserving tick order.
    pub fn reinsert_continuing_projectile(
        &mut self,
        lp: &mut crate::game::CommonTurn,
        projectile: Projectile,
    ) {
        let followers = self
            .creatures
            .bounced_followers
            .iter()
            .position(|(id, _)| *id == projectile.core.id)
            .map(|k| self.creatures.bounced_followers.swap_remove(k).1)
            .unwrap_or_default();
        let projectiles = &mut lp.lv.entities.projectiles;
        if let Some(existing) = projectiles.locate(projectile.core.join) {
            projectiles.store_back(existing, projectile);
            return;
        }
        let index = bounced_place(projectiles, &followers);
        projectiles.insert(index, projectile);
    }

    /// Whether `contact` is the attacker's latest affected spear contact applied this tick.
    pub fn latest_stab_contact(
        &mut self,
        _lp: &mut crate::game::CommonTurn,
        attacker: u32,
        contact: usize,
    ) -> bool {
        let now = self.level_data.game_time;
        let (at, latest) = &mut self.creatures.stab_memory;
        if *at != now {
            *at = now;
            latest.clear();
        }
        let seen = latest.entry(attacker).or_insert(contact);
        if contact < *seen {
            return false;
        }
        *seen = contact;
        true
    }
    /// Shared peaceful-mode eligibility for spawn eggs.
    pub fn spawn_egg_allowed(&self, kind: &str) -> bool {
        self.ui.difficulty != 0
            || self
                .res
                .mob_types()
                .get(kind)
                .is_none_or(|t| t.allowed_in_peaceful())
    }
}

pub trait ModGameExt1<'__sg>: crate::game::SideGame<'__sg> {
    fn handle_mob_events(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        mut events: Vec<MobEvent>,
    ) -> Result<()> {
        self.handle_mob_events_reusable(lp, &mut events)
    }

    fn handle_mob_events_reusable(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        events: &mut Vec<MobEvent>,
    ) -> Result<()> {
        self.side_handle_mob_events_reusable(lp, events)
    }

    /// `Level.isRainingAt` for arrows.
    fn arrow_rain<'a>(
        &'a self,
        lp: &'a crate::game::Turn<Self::TurnSide>,
    ) -> impl Fn(BlockPos) -> bool + 'a {
        move |p: BlockPos| self.raining_at(lp, p)
    }

    /// `AgeableMob.mobInteract`: whether a click with `item` on `m` gets to
    /// the golden dandelion check (`canUseGoldenDandelion`, which a tadpole
    /// calls with `isBaby` true). A panda that is scared or on its back and an
    /// armadillo in its shell answer in their own `mobInteract` first.
    fn age_lock_takes(&self, m: &Mob, item: &str) -> bool {
        let species = m.species();
        let baby = if species == Species::Tadpole {
            true
        } else if sunrise_sim::mobs::finalize::ageable(species) {
            m.is_baby()
                && !(species == Species::Panda
                    && (sunrise_sim::mobs::panda::scared(m)
                        || sunrise_sim::mobs::panda::is_on_back(m)))
                && !(species == Species::Armadillo && sunrise_sim::mobs::armadillo::scared(m))
        } else {
            false
        };
        let cannot = self.items().entity_type_tags.has_bit(
            m.kind.flags.entity_tag_slot,
            sunrise_items::items::EntityTypeTags::CANNOT_BE_AGE_LOCKED,
        );
        sunrise_sim::mobs::ai::can_use_golden_dandelion(
            item,
            baby,
            m.extra.age_lock_particle_timer,
            cannot,
        )
    }
    /// The mob a normal interaction can reach: a packet's exact validated ID,
    /// or the crosshair's mob before its blocking shape.
    fn mob_interaction_target(
        &self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        target: Option<InteractTarget>,
    ) -> Option<usize> {
        let (index, distance, _) = (match target {
            // The id the packet named, under the filters the crosshair pick
            // applies (`mob_hit`): a mob in its death animation is not clicked
            // by either path, so naming one in a packet must not reach the
            // feed, shear, leash or name paths either.
            Some(t) => {
                crate::game::item_actions::named_entity(&lp.common.lv.entities.mobs, t.id, |m| {
                    m.core.id
                })
                .filter(|&i| {
                    let m = &lp.common.lv.entities.mobs[i];
                    named_mob_pickable(
                        m.alive(),
                        m.core.id,
                        lp.common.pl.riding,
                        self.side_live_remote_camera_id(),
                    ) && !self.side_is_pick_camera(lp, m.core.id)
                })
                .map(|i| (i, 0.0, [0.0; 3]))
            }
            None => self.mob_hit(lp),
        })?;
        // Only a client's own pick is stopped by a block: the range check passed.
        if target.is_none()
            && !self.side_uses_stored_pick()
            && let Some(hit) = self.pick_unfiltered(lp)
            && let Some(eye) = self.eye_position(&lp.common)
        {
            let d = ((hit.point[0] - eye[0]).powi(2)
                + (hit.point[1] - eye[1]).powi(2)
                + (hit.point[2] - eye[2]).powi(2))
            .sqrt();
            if d < distance {
                return None;
            }
        }
        Some(index)
    }
}
impl<'__sg, G: crate::game::SideGame<'__sg>> ModGameExt1<'__sg> for G {}

/// `ThrownItemRenderer.submit` turns the item by `CameraRenderState.orientation`
/// (`Camera.setRotation`): the billboard's right and up axes are the camera's.
/// They stay continuous at pitch ±90, and in third-person front view they are
/// the turned-round camera's, not the player's.
pub fn thrown_item_axes(
    camera_type: sunrise_level::camera_math::CameraType,
    yaw: f32,
    pitch: f32,
) -> (glam::Vec3, glam::Vec3) {
    let orientation = super::camera_rotation(camera_type, yaw, pitch);
    (orientation * glam::Vec3::X, orientation * glam::Vec3::Y)
}
/// The four corners of the item billboard, in the order its UVs are laid out.
/// `ThrownItemRenderer` only scales and billboards it; the lift is
/// `item/generated`'s ground display transform, `translation [0, 2, 0]` of 16
/// units = 0.125 blocks, which is `0.125 * scale` == `0.5 * s`.
pub fn thrown_item_quad(
    at: glam::Vec3,
    right: glam::Vec3,
    up: glam::Vec3,
    scale: f32,
    lift: bool,
) -> [glam::Vec3; 4] {
    let s = 0.25 * scale;
    let rise = if lift { 0.5 * s } else { 0.0 };
    let centre = at + up * rise;
    [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
        .map(|k| centre + right * k.0 * s + up * k.1 * s)
}
/// Whether vanilla draws the kind as `ThrownItemRenderer`'s item billboard, the
/// only ones that take that lift. Llama spit shares this quad but
/// `LlamaSpitRenderer` is a model, with its own offset, and a fireball's item
/// is drawn as the item model that carries the lift itself.
pub fn is_item_billboard(kind: &ProjectileKind) -> bool {
    matches!(
        kind,
        ProjectileKind::Snowball | ProjectileKind::Egg | ProjectileKind::EnderPearl
    )
}
/// `Bucketable.getBucketItemStack` and `getPickupSound` of a mob that a water
/// bucket picks up.
pub fn bucketable(species: Species) -> Option<(&'static str, &'static str)> {
    let fish = "minecraft:item.bucket.fill_fish";
    Some(match species {
        Species::Cod => ("minecraft:cod_bucket", fish),
        Species::Salmon => ("minecraft:salmon_bucket", fish),
        Species::Pufferfish => ("minecraft:pufferfish_bucket", fish),
        Species::TropicalFish => ("minecraft:tropical_fish_bucket", fish),
        Species::Tadpole => (
            "minecraft:tadpole_bucket",
            "minecraft:item.bucket.fill_tadpole",
        ),
        Species::Axolotl => (
            "minecraft:axolotl_bucket",
            "minecraft:item.bucket.fill_axolotl",
        ),
        _ => return None,
    })
}
#[allow(unused_imports)]
pub use sunrise_sim::health::{damage_type, melee, source_damage_type};
/// A live item as a loot stack: ordinary enchantments and the complete saved
/// component patch, including removals. The TOOL getter resolves its prototype.
pub fn to_loot(stack: &ItemStack) -> sunrise_world::loot::LootStack {
    let components = match sunrise_items::item_data::component_snapshot(stack) {
        Some(sunrise_core::nbt::Tag::Compound(patch)) => patch
            .into_iter()
            .map(|(id, value)| {
                let id = id.to_string_lossy();
                if let Some(base) = id.strip_prefix('!') {
                    (base.to_owned(), None)
                } else {
                    (id, Some(value))
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    sunrise_world::loot::LootStack {
        item: stack.item.to_string(),
        count: stack.count as i32,
        damage: stack.damage as i32,
        enchantments: stack
            .data()
            .map(|data| data.enchantments.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|(e, l)| (e.to_string(), *l as i32))
            .collect(),
        potion: None,
        map: false,
        exploration: None,
        ominous_amplifier: None,
        stew_effects: Vec::new(),
        names: Vec::new(),
        components,
    }
}
/// A generated loot stack as a Sunrise item stack.
pub fn from_loot(stack: &sunrise_world::loot::LootStack) -> ItemStack {
    let mut item = ItemStack {
        item: Arc::from(stack.item.as_str()),
        count: stack.count.max(1) as u32,
        damage: stack.damage.max(0) as u32,
        extra: None,
    };
    for (id, level) in &stack.enchantments {
        item.enchant(id, (*level).max(0) as u32);
    }
    if let Some(potion) = &stack.potion {
        item = item.with_potion(potion);
    }
    if let Some(amplifier) = stack.ominous_amplifier.filter(|a| *a > 0) {
        item.data_mut().ominous_amplifier = Some(amplifier as u8);
    }
    for (id, text) in &stack.names {
        item.data_mut().set_loot_name(id, text);
    }
    for (id, value) in &stack.components {
        item.data_mut().set_loot_component(id, value);
    }
    item
}
/// The instance a mob effect gives the player; `None` for a creative or
/// spectator player (`immune`) unless it is ambient (the nautilus's Breath).
pub fn mob_effect_instance(
    effect: &'static str,
    ticks: i32,
    amplifier: i32,
    ambient: bool,
    immune: bool,
) -> Option<sunrise_level::effects::EffectInstance> {
    if immune && !ambient {
        return None;
    }
    let id = effect.strip_prefix("minecraft:").unwrap_or(effect);
    let mut instance = sunrise_level::effects::EffectInstance::new(id, ticks, amplifier);
    instance.ambient = ambient;
    Some(instance)
}

#[cfg(any(test, feature = "test-support"))]
#[path = "mob_griefing_tests.rs"]
pub mod mob_griefing_tests;

#[cfg(test)]
pub mod local_sound_event_tests;

#[cfg(test)]
pub mod general_creature_tests;

/// Whether the killing blow's causing entity (`DamageSource.getEntity`) was a
/// mob, such as a tame wolf whose owner gets the kill credit.
pub fn killed_by_mob(m: &Mob) -> bool {
    m.last_damage
        .is_some_and(|(d, _)| matches!(d.attacker, Some(Who::Mob(_))))
}

/// `Animal.finalizeSpawnChildFromBreeding`'s player: the one who fed the
/// parent, or else the one who fed the partner (`getLoveCause`). `Some(None)`
/// is the host, `Some(Some(conn))` a guest. Both animals are spent.
/// `DyeColor.getMixedColor`: the colour of the crafting recipe that mixes
/// the two dyes, else one of the two picked at random.
pub fn dye_mix(
    context: &sunrise_world::native_load_context::LoopContext,
    recipes: &Recipes,
    random: &mut impl RandomSource,
    a: u8,
    b: u8,
) -> u8 {
    if let Some(mixed) = dye_color_mix_in_recipes(context, recipes, a, b) {
        return mixed;
    }
    if random.next_boolean() { a } else { b }
}

/// `DyeColor.findColorMixInRecipes`: the dye colour a two-dye crafting recipe
/// makes, when its result is a dye. The two dyes are the grid's first row
/// (`CraftingInput.of(2, 1, ...)`) and the recipe manager answers for it; the
/// result's `_dye` item names the colour.
pub fn dye_color_mix_in_recipes(
    context: &sunrise_world::native_load_context::LoopContext,
    recipes: &Recipes,
    a: u8,
    b: u8,
) -> Option<u8> {
    let dye = |c: u8| {
        let name = sunrise_level::dyes::DYE_NAMES[usize::from(c) & 15];
        Some(ItemStack::new(&format!("minecraft:{name}_dye"), 1))
    };
    let grid = [dye(a), dye(b), None, None];
    let (_, result) = recipes.find(context, &grid, 2)?;
    let name = result
        .item
        .strip_prefix("minecraft:")?
        .strip_suffix("_dye")?;
    let index = sunrise_level::dyes::DYE_NAMES
        .iter()
        .position(|n| *n == name)?;
    u8::try_from(index).ok()
}

pub fn breeding_credit(
    love_cause: &mut std::collections::HashMap<u32, Option<u32>>,
    parent: u32,
    partner: u32,
) -> Option<Option<u32>> {
    let from_parent = love_cause.remove(&parent);
    let from_partner = love_cause.remove(&partner);
    from_parent.or(from_partner)
}

#[cfg(test)]
pub mod shulker_arrow_tests;

#[cfg(test)]
pub mod damage_type_tests;

#[cfg(test)]
pub mod knockback_tests;

#[cfg(test)]
pub mod dye_mix_tests;

#[cfg(test)]
pub mod conversion_subscriber_tests;

#[cfg(test)]
pub mod living_drops_tests;

#[cfg(test)]
pub mod pickable_projectile_tests;

#[cfg(test)]
#[path = "rabbit_colour_tests.rs"]
pub mod rabbit_colour_tests;

/// `ServerLevel.getCurrentDifficultyAt` in `world`: the difficulty, the level's clock, and
/// the inhabited time and moon of the chunk at `at` (both 0 when it isn't loaded).
pub fn local_difficulty_in(
    world: &sunrise_level::world::World,
    day_time: i64,
    rules: sunrise_level::world::HealthRules,
    at: [f64; 3],
) -> spawning::LocalDifficulty {
    use sunrise_world::food::Difficulty;
    let base = match rules.difficulty {
        Difficulty::Peaceful => 0,
        Difficulty::Easy => 1,
        Difficulty::Normal => 2,
        Difficulty::Hard => 3,
    };
    let key = ((at[0].floor() as i32) >> 4, (at[2].floor() as i32) >> 4);
    let (inhabited, moon) = if world.chunks.contains_key(&key) {
        let phase = day_time.div_euclid(24000).rem_euclid(8) as usize;
        (
            world.inhabited.get(&key).copied().unwrap_or(0),
            spawning::MOON_BRIGHTNESS[phase],
        )
    } else {
        (0, 0.0)
    };
    spawning::LocalDifficulty::new(base, day_time, inhabited, moon)
}
#[cfg(test)]
#[path = "../../entities/tests/leash_without_item_criterion_tests.rs"]
pub mod leash_without_item_criterion_tests;

#[cfg(test)]
#[path = "../../entities/tests/leash_without_item_postbaseline_controls.rs"]
pub mod leash_without_item_postbaseline_controls;

pub mod knockback;

use crate::game::side_ops::mobs_creatures::MobsCreaturesSideGameExt as _;

use crate::game::side_ops::player::PlayerSideGameExt as _;

use crate::game::side_ops::presentation::PresentationSideGameExt as _;

use crate::game::tables::GameItems as _;

use crate::game::weather::WeatherGameExt as _;

use crate::game::pick_ray::PickRayGameExt1 as _;

#[cfg(test)]
mod mob_hook_mask_tests {
    use super::*;

    struct PathPart;
    #[mod_api::sunrise_part]
    impl mod_api::BlockPart for PathPart {
        fn block_path_type(
            &self,
            _: &dyn mod_api::LevelHost,
            _: &mut mod_api::BlockPathTypeEvent,
        ) -> Option<mod_api::PathType> {
            None
        }
    }

    struct GoalPart;
    #[mod_api::sunrise_part]
    impl mod_api::EntityPart for GoalPart {
        fn register_goals(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::RegisterGoalsEvent<'_, '_>,
        ) {
        }
    }

    struct FullHooksMod;
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for FullHooksMod {
        fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
            let stone = r.block_key("minecraft:stone");
            r.block_part(stone, PathPart);
            r.entity_part("minecraft:zombie", GoalPart);
        }
        fn animal_tame(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::AnimalTameEvent<'_>,
        ) -> mod_api::Flow {
            mod_api::Flow::Continue
        }
        fn living_destroy_block(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::LivingDestroyBlockEvent<'_>,
        ) -> mod_api::Flow {
            mod_api::Flow::Continue
        }
        fn baby_entity_spawn(
            &self,
            _: &mut dyn mod_api::ServerHost,
            _: &mut mod_api::BabyEntitySpawnEvent<'_>,
        ) -> mod_api::Flow {
            mod_api::Flow::Continue
        }
    }

    struct TargetOnlyMod;
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for TargetOnlyMod {
        fn living_change_target(
            &self,
            _: &dyn mod_api::Host,
            _: &mut mod_api::LivingChangeTargetEvent<'_>,
        ) -> mod_api::Flow {
            mod_api::Flow::Continue
        }
    }

    #[test]
    fn mob_hook_mask_cache_invalidates_on_table_and_switch_changes() {
        let creatures = Creatures::default();
        let empty: mod_api::Mods = Vec::new().into();
        mod_platform::testing::with_mods(empty, || {
            mod_platform::__private::part_tests::install_parts_fixture(&[]).unwrap();
            let baseline = creatures.mob_hook_mask();
            assert_eq!(baseline, MobHookMask::poll());
            assert!(!baseline.mob_hooks());
            assert!(!baseline.goal_host());
            assert!(!baseline.animal_tame());
            assert!(!baseline.living_destroy_block());
            assert!(!baseline.baby_spawn());
            let initial_key = creatures.mob_hook_mask.get().unwrap().0;
            assert_eq!(creatures.mob_hook_mask(), baseline);

            let full: mod_api::Mods = vec![mod_api::ModEntry::new(
                "mob_mask_full",
                Box::new(FullHooksMod),
            )]
            .into();
            mod_platform::testing::with_mods(full.clone(), || {
                // Mods table swapped before parts installation: direct hooks refresh immediately.
                let before_parts = creatures.mob_hook_mask();
                assert_eq!(before_parts, MobHookMask::poll());
                assert!(!before_parts.mob_hooks());
                assert!(!before_parts.goal_host());
                assert!(before_parts.animal_tame());
                assert!(before_parts.living_destroy_block());
                assert!(before_parts.baby_spawn());
                let mods_only_key = creatures.mob_hook_mask.get().unwrap().0;
                assert_ne!(mods_only_key, initial_key);

                // Parts table swap refreshes scoped hooks even with the same mods table.
                mod_platform::__private::part_tests::install_parts_fixture(&full).unwrap();
                let with_parts = creatures.mob_hook_mask();
                assert_eq!(with_parts, MobHookMask::poll());
                assert!(with_parts.mob_hooks());
                assert!(with_parts.goal_host());
                assert!(with_parts.animal_tame());
                assert!(with_parts.living_destroy_block());
                assert!(with_parts.baby_spawn());
                let with_parts_key = creatures.mob_hook_mask.get().unwrap().0;
                assert_ne!(with_parts_key, mods_only_key);

                // Switching a mod bumps `mods_switched()` and invalidates the cached key.
                assert!(mod_api::__private::set_mod_enabled("mob_mask_full", false));
                let after_disable = creatures.mob_hook_mask();
                assert_eq!(after_disable, MobHookMask::poll());
                let disabled_key = creatures.mob_hook_mask.get().unwrap().0;
                assert_ne!(disabled_key, with_parts_key);

                assert!(mod_api::__private::set_mod_enabled("mob_mask_full", true));
                let after_enable = creatures.mob_hook_mask();
                assert_eq!(after_enable, MobHookMask::poll());
                assert_ne!(creatures.mob_hook_mask.get().unwrap().0, disabled_key);
            });

            // Restoring an empty parts table and switching to a target-only mod updates both bits.
            mod_platform::__private::part_tests::install_parts_fixture(&[]).unwrap();
            let target_only: mod_api::Mods = vec![mod_api::ModEntry::new(
                "mob_mask_target",
                Box::new(TargetOnlyMod),
            )]
            .into();
            mod_platform::testing::with_mods(target_only, || {
                let target_mask = creatures.mob_hook_mask();
                assert_eq!(target_mask, MobHookMask::poll());
                assert!(target_mask.mob_hooks());
                assert!(target_mask.goal_host());
                assert!(!target_mask.animal_tame());
                assert!(!target_mask.living_destroy_block());
                assert!(!target_mask.baby_spawn());
            });

            let restored = creatures.mob_hook_mask();
            assert_eq!(restored, MobHookMask::poll());
            assert_eq!(restored, baseline);
        });
    }
}
