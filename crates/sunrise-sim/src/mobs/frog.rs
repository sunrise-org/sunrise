//! Frogs (`Frog`, `FrogAi`): the poses, long jump and client animation states.
//! The `FrogAi` activities run as the `Kind::Frog` animal brain; see
//! `frog_brain.rs` for their behaviours.
use super::{
    DamageLevel, Mob, MobEvent, MobSyncedRef, MobSyncedWork, MobWorld, Species, Who,
    goals::{Cx, Goal, LOOK, MOVE, goal_clone},
    sync,
};
use crate::store::base::{BaseFlags, EntityBase};
use mod_api::SoundSource;
use std::ops::ControlFlow;
use sunrise_core::{geometry::Vec3, random::RandomSource};

const JUMP: usize = 0;
const CROAK: usize = 1;
const TONGUE: usize = 2;
const SWIM_IDLE: usize = 3;

/// `Croak.CROAK_TICKS`.
pub(super) const CROAK_TICKS: i32 = 60;
pub(super) const EATING_DISTANCE: f64 = 1.75;

/// `FrogAi.TIME_BETWEEN_LONG_JUMPS` and the brain memory
/// `LONG_JUMP_COOLDOWN_TICKS` (saved with the others, as `finalize` sets it).
const TIME_BETWEEN_LONG_JUMPS: (i32, i32) = (100, 140);
/// `GoatAi.TIME_BETWEEN_LONG_JUMPS`.
const GOAT_TIME_BETWEEN_LONG_JUMPS: (i32, i32) = (600, 1200);
const LONG_JUMP_COOLDOWN: &str = "long_jump_cooling_down";
/// `FrogAi`'s `LongJumpToPreferredBlock`: `MAX_LONG_JUMP_WIDTH`,
/// `MAX_LONG_JUMP_HEIGHT`, `MAX_JUMP_VELOCITY_MULTIPLIER` and the chance to
/// look for a lily pad or big dripleaf first.
const JUMP_WIDTH: i32 = 4;
const JUMP_HEIGHT: i32 = 2;
/// The goat's `MAX_JUMP_VELOCITY_MULTIPLIER` is the same number.
const JUMP_VELOCITY_MULTIPLIER: f32 = 3.571_428_8;
const PREFERRED_BLOCKS_CHANCE: f32 = 0.5;
/// `GoatAi`'s `LongJumpToRandomPos`: `MAX_LONG_JUMP_WIDTH` and
/// `MAX_LONG_JUMP_HEIGHT`.
const GOAT_JUMP_WIDTH: i32 = 5;
const GOAT_JUMP_HEIGHT: i32 = 5;
/// `LongJumpToRandomPos.ALLOWED_ANGLES`, `FIND_JUMP_TRIES` and
/// `PREPARE_JUMP_DURATION`.
const ALLOWED_ANGLES: [i32; 4] = [65, 70, 75, 80];
const FIND_JUMP_TRIES: i32 = 20;
const PREPARE_JUMP_DURATION: i32 = 40;
/// `LongJumpMidJump`'s duration (`TIME_OUT_DURATION`).
const MID_JUMP_DURATION: i32 = 100;

/// `ShootTongue.State`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Phase {
    MoveToTarget,
    CatchAnimation,
    EatAnimation,
    #[default]
    Done,
}

/// The frog's brain memories and `DATA_TONGUE_TARGET_ID`.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// `ATTACK_TARGET` while `ShootTongue` runs (the synched tongue target is `MobSpeciesSlots::tongue_target`).
    pub(super) target: Option<u32>,
    pub(super) phase: Phase,
    pub(super) eat_timer: i32,
    pub(super) path_counter: i32,
    pub(super) time: i32,
    /// `LivingEntity.discardFriction`, set through the long jump.
    pub discard_friction: bool,
}

/// The frog brain's attack target, while its tongue behavior is active.
pub fn attack_target(m: &Mob) -> Option<Who> {
    super::animal_brain::mem_ref(m)
        .and_then(|mm| mm.attack_target.value())
        .or_else(|| m.extra.frog.target.map(Who::Mob))
}

pub fn register(m: &mut Mob) {
    // `Frog()`: SmoothSwimmingMoveControl(85, 10, 0.02, 0.1, true). The
    // frog's movement speed is 1.0, so the controller's 0.1 outside-water
    // speed is what keeps a walking frog at vanilla's pace; the plain ground
    // controller walks ten times too fast (#2213).
    m.ai.mov.kind = super::control::MoveKind::SmoothSwimming {
        max_turn_x: 85.0,
        max_turn_y: 10.0,
        in_water: 0.02,
        outside: 0.1,
        gravity: true,
    };
    // `Frog.FrogPathNavigation` (`AmphibiousPathNavigation`, and
    // `prefersShallowSwimming` is the frog's own override): water deeper than
    // ten blocks under sea level costs more, so a frog paths the shallows.
    m.ai.nav.kind = super::nav::NavKind::Amphibious {
        prefers_shallow: true,
    };
    // `FrogAi` runs as the `Kind::Frog` animal brain; a frog registers no goals.
}

/// `Entity.setPose` and `Frog.onSyncedDataUpdated(DATA_POSE)`.
pub fn set_pose(m: &mut Mob, base: &EntityBase, id: u8) {
    let old = std::mem::replace(&mut m.extra.pose, id);
    if old != id {
        pose_changed(m, base);
    }
}
/// The animation states of the pose the frog has taken.
pub fn pose_changed(m: &mut Mob, base: &EntityBase) {
    let age = base.tick_count as f32;
    let pose = m.extra.pose;
    let states = &mut m.anim.states;
    for (state, on) in [
        (JUMP, pose == sync::LONG_JUMPING),
        (CROAK, pose == sync::CROAKING),
        (TONGUE, pose == sync::USING_TONGUE),
    ] {
        if on {
            states[state].start(age);
        } else {
            states[state].stop();
        }
    }
}
/// `Frog.tick` on a client: the idle swim while it floats still. The server
/// runs it too, for a window that shows its own mobs.
pub fn tick(m: &mut Mob, base: &EntityBase) {
    let age = base.tick_count as f32;
    let still = base.flags.contains(BaseFlags::IN_WATER) && m.limb_speed <= 1.0e-5;
    m.anim.states[SWIM_IDLE].animate_when(still, age);
}
/// `Frog.travelInWater`: `moveRelative(getSpeed(), input)`, the move, then
/// the motion scaled by 0.9. `getSpeed` is the speed the move control stored.
/// Out of water the usual travel runs.
pub(super) fn travel(
    m: &mut Mob,
    base: &mut EntityBase,
    synced: &mut MobSyncedWork,
    w: &MobWorld,
    level: &mut DamageLevel<'_>,
    input: Vec3,
    events: &mut Vec<MobEvent>,
    pause: bool,
) -> ControlFlow<super::living::TravelPause> {
    m.move_relative(base, m.ai.speed, input);
    m.travel_move(
        base,
        synced,
        w,
        level,
        events,
        pause,
        sunrise_world::travel::TravelMode::Water,
        |m, base, _, _, _, _| {
            let v = base.velocity.scale(0.9);
            m.set_velocity(base, v);
        },
    )
}

/// `Frog.canEat`: a slime or magma cube of size 1.
/// `Frog.updateWalkAnimation`: the frog's short steps walk the legs 25 times
/// the distance (the base is 4), and not at all while the jump plays.
pub fn walk_target(m: &Mob, distance: f32) -> f32 {
    if m.anim.states[JUMP].started.is_some() {
        0.0
    } else {
        (distance * 25.0).min(1.0)
    }
}

pub(super) fn can_eat(species: Species, size: i32) -> bool {
    matches!(species, Species::Slime | Species::MagmaCube) && size == 1
}

/// `IS_PREGNANT`, set by `Frog.spawnChildFromBreeding` and erased once the
/// frog has laid its frogspawn.
const PREGNANT: &str = "is_pregnant";
pub fn is_pregnant(m: &Mob) -> bool {
    m.extra.memories.iter().any(|x| x.0 == PREGNANT)
}
pub fn set_pregnant(m: &mut Mob, on: bool) {
    let at = m.extra.memories.iter().position(|x| x.0 == PREGNANT);
    match (at, on) {
        (None, true) => m.extra.memories.push((PREGNANT, 1, i64::MAX)),
        (Some(i), false) => {
            m.extra.memories.remove(i);
        }
        _ => {}
    }
}

/// `Direction.Plane.HORIZONTAL` as x and z steps: north, east, south, west.
pub(super) const HORIZONTAL: [[i32; 2]; 4] = [[0, -1], [1, 0], [0, 1], [-1, 0]];
/// `BlockPos.withinManhattan`: nearest first, then x, y, and +z before -z.
pub(super) fn manhattan_box(o: [i32; 3], range: i32) -> impl Iterator<Item = [i32; 3]> {
    (0..=range * 3).flat_map(move |depth| {
        let max_x = range.min(depth);
        (-max_x..=max_x).flat_map(move |x| {
            let max_y = range.min(depth - x.abs());
            (-max_y..=max_y).flat_map(move |y| {
                let z = depth - x.abs() - y.abs();
                [
                    (z <= range).then(|| [o[0] + x, o[1] + y, o[2] + z]),
                    (z > 0 && z <= range).then(|| [o[0] + x, o[1] + y, o[2] - z]),
                ]
                .into_iter()
                .flatten()
            })
        })
    })
}

/// `CountDownCooldownTicks.tick` of `LONG_JUMP_COOLDOWN_TICKS`: one less each
/// tick, erased the tick after it reaches 0 (the core activity of a frog and
/// a goat).
pub(super) fn count_down_cooldown(m: &mut Mob) {
    match jump_cooldown(m) {
        Some(t) if t > 0 => set_jump_cooldown(m, Some(t - 1)),
        Some(_) => set_jump_cooldown(m, None),
        None => {}
    }
}
/// `LONG_JUMP_COOLDOWN_TICKS`.
pub(crate) fn jump_cooldown(m: &Mob) -> Option<i64> {
    m.extra
        .memories
        .iter()
        .find(|x| x.0 == LONG_JUMP_COOLDOWN)
        .map(|x| x.1)
}
pub(crate) fn set_jump_cooldown(m: &mut Mob, ticks: Option<i64>) {
    let memories = &mut m.extra.memories;
    let at = memories.iter().position(|x| x.0 == LONG_JUMP_COOLDOWN);
    match (at, ticks) {
        (Some(i), Some(t)) => memories[i].1 = t,
        (Some(i), None) => {
            memories.remove(i);
        }
        (None, Some(t)) => memories.push((LONG_JUMP_COOLDOWN, t, i64::MAX)),
        (None, None) => {}
    }
}
/// `TIME_BETWEEN_LONG_JUMPS.sample` from the level's random, divided as the
/// caller asks.
fn sample_cooldown(m: &mut Mob, lr: &mut impl RandomSource, div: i32) {
    let (lo, hi) = if m.species() == Species::Goat {
        GOAT_TIME_BETWEEN_LONG_JUMPS
    } else {
        TIME_BETWEEN_LONG_JUMPS
    };
    let t = lr.next_int_between_inclusive(lo, hi).unwrap_or(lo) / div;
    set_jump_cooldown(m, Some(i64::from(t)));
}

/// The jump sound each activity hands to `LongJumpToRandomPos`: the frog's, or
/// the goat's, which has a screaming one.
fn jump_sound(m: &Mob, synced: MobSyncedRef<'_>) -> &'static str {
    let screaming = synced
        .species()
        .and_then(|s| s.screaming())
        .unwrap_or(false);
    match (m.species(), screaming) {
        (Species::Goat, true) => "entity.goat.screaming.long_jump",
        (Species::Goat, false) => "entity.goat.long_jump",
        _ => "entity.frog.long_jump",
    }
}

/// `LivingEntity.setDiscardFriction`: the flag lives in the frog's or the
/// goat's state.
fn set_discard_friction(m: &mut Mob, on: bool) {
    if m.species() == Species::Goat {
        m.extra.goat.discard_friction = on;
    } else {
        m.extra.frog.discard_friction = on;
    }
}
/// `Entity.setPose` to or from a long jump: a goat's box changes with it.
fn set_jump_pose(m: &mut Mob, base: &mut EntityBase, w: &MobWorld, id: u8) {
    if m.species() == Species::Goat {
        super::goat::set_pose(m, base, w, id);
    } else {
        set_pose(m, base, id);
    }
}

/// `FrogAi.isAcceptableLandingSpot`: no fluid in the target, below or above
/// it; a lily pad or big dripleaf (`frog_prefer_jump_to`) or a trapdoor; else
/// `LongJumpToRandomPos.defaultAcceptableLandingSpot`: a solid block below
/// and a path type the frog walks without a malus.
fn acceptable_landing(m: &Mob, w: &MobWorld, [x, y, z]: [i32; 3]) -> bool {
    use super::path::PathType;
    if (y - 1..=y + 1).any(|y| w.fluid(x, y, z) != crate::blocks::Fluid::None) {
        return false;
    }
    let preferred = |y| w.has_tag("minecraft:frog_prefer_jump_to", w.block_name(x, y, z));
    if preferred(y) || preferred(y - 1) {
        return true;
    }
    let here = w.path_type_static(x, y, z);
    if here == PathType::Trapdoor
        || w.facts.is_air(w.world.block(x, y, z))
            && w.path_type_static(x, y - 1, z) == PathType::Trapdoor
    {
        return true;
    }
    default_acceptable_landing(m, w, [x, y, z])
}
/// `LongJumpToRandomPos.defaultAcceptableLandingSpot`: a solid block below and
/// a path type the mob walks without a malus.
fn default_acceptable_landing(m: &Mob, w: &MobWorld, [x, y, z]: [i32; 3]) -> bool {
    w.facts.get(w.world.block(x, y - 1, z)).solid_render
        && m.malus(w.path_type_static(x, y, z)) == 0.0
}

/// `LongJumpToRandomPos.PossibleJump`: a block and its weight.
type Candidate = ([i32; 3], i32);

/// `FrogAi`'s long jump activity: `LongJumpToPreferredBlock` looks for a spot
/// it cannot walk to, faces it for 40 ticks and leaps; `LongJumpMidJump`
/// holds the pose until it lands. One goal here, like the brain activity
/// that keeps the idle croak and stroll from starting meanwhile.
#[derive(Clone, Debug, Default)]
pub(super) struct LongJump {
    candidates: Vec<Candidate>,
    not_preferred: Vec<Candidate>,
    wanting_preferred: bool,
    initial: Option<Vec3>,
    chosen: Option<Vec3>,
    /// The chosen spot, looked at while preparing.
    look: [f64; 3],
    tries: i32,
    /// Ticks since the jump was chosen.
    prepare: i32,
    /// `LONG_JUMP_MID_JUMP`, and the ticks `LongJumpMidJump` has run.
    mid_jump: bool,
    in_air: Option<i32>,
}
impl LongJump {
    pub(super) fn mid_jump(&self) -> bool {
        self.mid_jump
    }
    /// `WeightedRandom.getRandomItem` with the level's random over the
    /// candidates, removed once drawn.
    fn draw(&mut self, lr: &mut impl RandomSource) -> Option<Candidate> {
        let total: i32 = self.candidates.iter().map(|c| c.1).sum();
        if total == 0 {
            return None;
        }
        let mut pick = lr.next_int_bound(total).unwrap_or(0);
        let i = self.candidates.iter().position(|c| {
            pick -= c.1;
            pick < 0
        })?;
        Some(self.candidates.remove(i))
    }
    /// `LongJumpToPreferredBlock.getJumpCandidate`: while it wants them, the
    /// first drawn spot over a preferred block, else the first one passed over.
    fn candidate(&mut self, w: &MobWorld, lr: &mut impl RandomSource) -> Option<Candidate> {
        if !self.wanting_preferred {
            return self.draw(lr);
        }
        while !self.candidates.is_empty() {
            if let Some(c) = self.draw(lr) {
                let [x, y, z] = c.0;
                if w.has_tag("minecraft:frog_prefer_jump_to", w.block_name(x, y - 1, z)) {
                    return Some(c);
                }
                self.not_preferred.push(c);
            }
        }
        (!self.not_preferred.is_empty()).then(|| self.not_preferred.remove(0))
    }
    /// `LongJumpToRandomPos.pickCandidate`: the first acceptable spot it can
    /// reach in an arc but not by an 8 block path.
    fn pick(
        &mut self,
        m: &mut Mob,
        base: &EntityBase,
        synced: MobSyncedRef<'_>,
        w: &MobWorld,
        lr: &mut impl RandomSource,
    ) {
        while !self.candidates.is_empty() {
            let Some((target, _)) = self.candidate(w, lr) else {
                continue;
            };
            let here = [
                base.position().x.floor() as i32,
                base.position().z.floor() as i32,
            ];
            // GoatAi's landing spot is LongJumpToRandomPos's default; the
            // frog's is FrogAi.isAcceptableLandingSpot.
            let acceptable = if m.species() == Species::Goat {
                default_acceptable_landing(m, w, target)
            } else {
                acceptable_landing(m, w, target)
            };
            if here == [target[0], target[2]] || !acceptable {
                continue;
            }
            let centre = Vec3::new(
                f64::from(target[0]) + 0.5,
                f64::from(target[1]) + 0.5,
                f64::from(target[2]) + 0.5,
            );
            let Some(v) = optimal_jump_vector(m, base, synced, w, centre) else {
                continue;
            };
            self.look = [centre.x, centre.y, centre.z];
            if m.extra.animal_brain.is_some() {
                super::animal_brain::mem(m)
                    .look_target
                    .set(super::animal_brain::Tracker::Block(target));
            }
            let walkable = m
                .create_path_raw(base, synced, w, &[target], 0, 8.0)
                .is_some_and(|p| p.reached);
            if !walkable {
                self.chosen = Some(v);
                self.prepare = 0;
                return;
            }
        }
    }
    /// `LongJumpMidJump.stop` (a goat lands with `entity.goat.step`, a frog
    /// with `entity.frog.step`), or the end of a search.
    fn end(&mut self, m: &mut Mob, cx: &mut Cx) {
        if self.mid_jump {
            if cx.base.flags.contains(BaseFlags::ON_GROUND) {
                // multiply(0.1F, 1.0, 0.1F): the float widened.
                let slow = f64::from(0.1_f32);
                cx.base.velocity = cx.base.velocity.multiply(Vec3::new(slow, 1.0, slow));
                let landing = if m.species() == Species::Goat {
                    "entity.goat.step"
                } else {
                    "entity.frog.step"
                };
                cx.events.push(MobEvent::bound_sound(
                    cx.base,
                    landing,
                    mod_api::SoundSource::Neutral,
                    2.0,
                    1.0,
                ));
            }
            set_jump_pose(m, cx.base, cx.w, sync::STANDING);
            if let Ok(random) = cx.level.random() {
                sample_cooldown(m, random, 1);
            }
        }
        set_discard_friction(m, false);
        *self = Self::default();
    }
}
/// `LongJumpToRandomPos.start`'s candidates: every block of the box but the
/// mob's own, weighted by the squared distance, in `betweenClosed` order.
fn candidates([x, y, z]: [i32; 3], width: i32, height: i32) -> Vec<Candidate> {
    let mut out = Vec::new();
    for dz in -width..=width {
        for dy in -height..=height {
            for dx in -width..=width {
                if (dx, dy, dz) != (0, 0, 0) {
                    out.push(([x + dx, y + dy, z + dz], dx * dx + dy * dy + dz * dz));
                }
            }
        }
    }
    out
}
/// `LongJumpToRandomPos.calculateOptimalJumpVector`: the angles shuffled, the
/// first arc that reaches the target clear of blocks. `Collections.shuffle`
/// without a random draws from an unseeded one, not the mob's or the level's.
fn optimal_jump_vector(
    m: &Mob,
    base: &EntityBase,
    synced: MobSyncedRef<'_>,
    w: &MobWorld,
    target: Vec3,
) -> Option<Vec3> {
    let mut random = crate::random_source::create();
    let mut angles = ALLOWED_ANGLES;
    for i in (2..=angles.len()).rev() {
        let j = random.next_int_bound(i as i32).unwrap_or(0) as usize;
        angles.swap(i - 1, j);
    }
    let max = (m.attrs.jump_strength * f64::from(JUMP_VELOCITY_MULTIPLIER)) as f32;
    angles
        .iter()
        .find_map(|&a| super::breeze::jump_vector(m, base, synced, target, max, a, Some(w)))
}
impl Goal for LongJump {
    goal_clone!();
    #[inline]
    fn flags(&self) -> u8 {
        MOVE | LOOK
    }
    #[inline]
    fn interruptable(&self) -> bool {
        !self.mid_jump
    }
    #[inline]
    fn every_tick(&self) -> bool {
        true
    }
    #[inline]
    fn can_use(&mut self, m: &mut Mob, cx: &mut Cx) -> bool {
        // LongJumpToRandomPos enters when off cooldown; an active behaviour still samples cooldown in checkExtraStartConditions even in water.
        if jump_cooldown(m).is_some() {
            return false;
        }
        // GoatAi.initLongJumpActivity's other memories, and the activity
        // order of GoatAi.updateActivity.
        if m.species() == Species::Goat && !super::goat::long_jump_activity(m, cx.base, cx.w) {
            return false;
        }
        // checkExtraStartConditions: on the ground, not in water or lava or
        // on honey.
        let (x, y, z) = (
            cx.base.position().x.floor() as i32,
            cx.base.position().y.floor() as i32,
            cx.base.position().z.floor() as i32,
        );
        let can = cx.base.flags.contains(BaseFlags::ON_GROUND)
            && !cx.base.flags.contains(BaseFlags::IN_WATER)
            && !cx.base.flags.contains(BaseFlags::IN_LAVA)
            && cx.w.block_name(x, y, z) != "minecraft:honey_block";
        if !can && let Ok(random) = cx.level.random() {
            sample_cooldown(m, random, 2);
        }
        can
    }
    #[inline]
    fn start(&mut self, m: &mut Mob, cx: &mut Cx) {
        // LongJumpToRandomPos.start.
        let (x, y, z) = (
            cx.base.position().x.floor() as i32,
            cx.base.position().y.floor() as i32,
            cx.base.position().z.floor() as i32,
        );
        let (width, height) = if m.species() == Species::Goat {
            (GOAT_JUMP_WIDTH, GOAT_JUMP_HEIGHT)
        } else {
            (JUMP_WIDTH, JUMP_HEIGHT)
        };
        *self = Self {
            candidates: candidates([x, y, z], width, height),
            tries: FIND_JUMP_TRIES,
            initial: Some(cx.base.position()),
            ..Self::default()
        };
        // LongJumpToPreferredBlock.start: the frog's; a goat's activity is a
        // plain LongJumpToRandomPos, which draws nothing from the mob's random.
        if m.species() != Species::Goat {
            self.wanting_preferred = m.random.next_float() < PREFERRED_BLOCKS_CHANCE;
        }
    }
    #[inline]
    fn can_continue(&mut self, m: &mut Mob, cx: &mut Cx) -> bool {
        if self.mid_jump {
            // LongJumpMidJump starts the tick after the leap and runs until
            // the mob is on the ground again, for 100 ticks at most; water
            // switches a frog's brain to the swim activity, which stops it
            // too (a goat has none).
            match self.in_air {
                None => {
                    self.in_air = Some(0);
                    set_discard_friction(m, true);
                    set_jump_pose(m, cx.base, cx.w, sync::LONG_JUMPING);
                }
                Some(t) => self.in_air = Some(t + 1),
            }
            return !cx.base.flags.contains(BaseFlags::ON_GROUND)
                && (m.species() == Species::Goat || !cx.base.flags.contains(BaseFlags::IN_WATER))
                && self.in_air.is_some_and(|t| t <= MID_JUMP_DURATION);
        }
        let valid = self.initial == Some(cx.base.position())
            && self.tries > 0
            && !cx.base.flags.contains(BaseFlags::IN_WATER)
            && !(self.chosen.is_none() && self.candidates.is_empty());
        if !valid && let Ok(random) = cx.level.random() {
            sample_cooldown(m, random, 2);
        }
        valid
    }
    #[inline]
    fn stop(&mut self, m: &mut Mob, cx: &mut Cx) {
        self.end(m, cx);
    }
    #[inline]
    fn tick(&mut self, m: &mut Mob, cx: &mut Cx) {
        if self.mid_jump {
            return;
        }
        let Some(jump) = self.chosen else {
            self.tries -= 1;
            if let Ok(random) = cx.level.random() {
                self.pick(m, cx.base, cx.synced.read(), cx.w, random);
            }
            return;
        };
        if m.extra.animal_brain.is_none() {
            m.look_at(self.look);
        }
        self.prepare += 1;
        if self.prepare < PREPARE_JUMP_DURATION {
            return;
        }
        // The leap: the body's facing, no friction, the arc's velocity
        // lengthened by jump boost.
        cx.base.yaw = m.body_yaw;
        set_discard_friction(m, true);
        let len = jump.length();
        let boost = m
            .extra
            .effects
            .iter()
            .find(|e| e.id == "minecraft:jump_boost")
            .map_or(0.0, |e| f64::from(0.1_f32 * (e.amplifier + 1) as f32));
        cx.base.velocity = jump.scale((len + boost) / len);
        self.mid_jump = true;
        // level.playSound(null, body, getJumpSound(body), NEUTRAL, 1, 1).
        let sound = MobEvent::bound_sound(
            cx.base,
            jump_sound(m, cx.synced.read()),
            SoundSource::Neutral,
            1.0,
            1.0,
        );
        cx.events.push(sound);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobs::TestMob;
    use sunrise_core::random::LegacyRandom;

    fn frog() -> TestMob {
        let mut kind = crate::mobs::sensor_scan_tests::kind();
        let k = std::sync::Arc::make_mut(&mut kind);
        k.id = "minecraft:frog".into();
        k.species = Species::Frog;
        TestMob::new(1, kind, Vec3::new(0.5, 0.0, 0.5), 0.0)
    }

    #[test]
    #[ignore = "daily"]
    fn tongue_acquisition_honors_brain_hooks_and_edible_redirects() {
        use crate::mobs::{MobHooks, PlayerView, TargetChange};
        use std::cell::Cell;
        struct Hook(TargetChange, Cell<usize>);
        impl MobHooks for Hook {
            fn enderman_anger_suppressed(&self, _: u32, _: &PlayerView) -> bool {
                false
            }
            fn can_grief(&self, _: u32, rule: bool) -> bool {
                rule
            }
            fn grief_hooked(&self) -> bool {
                false
            }
            fn living_visibility(&self, _: &PlayerView, _: u32, v: f64) -> f64 {
                v
            }
            fn living_change_target(
                &self,
                _: &mut Mob,
                _: &mut crate::store::base::EntityBase,
                _: crate::mobs::MobSyncedRef<'_>,
                world: &MobWorld<'_>,
                brain: bool,
                proposed: Option<Who>,
            ) -> TargetChange {
                assert!(brain);
                assert_eq!(proposed, Some(Who::Mob(2)));
                self.1.set(self.1.get() + 1);
                // Mirror the native host selecting a redirected player.
                if self.0 == TargetChange::Set(Some(Who::Player))
                    && let Some(selection) = world.player_selection
                {
                    assert!(selection.select(100));
                }
                assert_eq!(world.selected_player_identity().map(|p| p.1), Some(99));
                self.0
            }
        }
        let mut others = Vec::new();
        assert!(crate::mobs::world::with_test_world(&[], |_, types| {
            for (id, name, size) in [
                (2, "slime", 1),
                (3, "magma_cube", 1),
                (4, "slime", 2),
                (5, "zombie", 1),
            ] {
                let kind = std::sync::Arc::new(types.types[&format!("minecraft:{name}")].clone());
                let mut seen = TestMob::new(id, kind, Vec3::new(1.5, 64.0, 0.5), 0.0).seen(
                    &crate::mobs::EmptyRides,
                    None,
                    &crate::items::Items::empty(),
                );
                seen.size = size;
                others.push(seen);
            }
        }));
        assert!(crate::mobs::world::with_built_test_world(
            &others,
            |world, registry| {
                for x in -1..=0 {
                    for z in -1..=0 {
                        world.chunks.insert(
                            (x, z),
                            std::sync::Arc::new(crate::chunk::Chunk::empty(x, z)),
                        );
                    }
                }
                let stone = registry.default_state("minecraft:stone").unwrap();
                for x in -4..=4 {
                    for z in -4..=4 {
                        world.set(x, 63, z, stone).unwrap();
                    }
                }
            },
            |world, types| {
                for (with_hook, outcome, expected) in [
                    (false, TargetChange::Keep, Some(2)),
                    (true, TargetChange::Keep, None),
                    (true, TargetChange::Set(None), None),
                    (true, TargetChange::Set(Some(Who::Mob(2))), Some(2)),
                    (true, TargetChange::Set(Some(Who::Mob(3))), Some(3)),
                    (true, TargetChange::Set(Some(Who::Mob(4))), None),
                    (true, TargetChange::Set(Some(Who::Mob(5))), None),
                    (true, TargetChange::Set(Some(Who::Mob(999))), None),
                    (true, TargetChange::Set(Some(Who::Player)), None),
                ] {
                    let hook = Hook(outcome, Cell::new(0));
                    let selection = crate::mobs::player_selection::PlayerSelection::new(
                        [99, 100]
                            .into_iter()
                            .map(|entity_id| crate::mobs::player_selection::TickPlayer {
                                entity_id,
                                connection: Some(entity_id),
                                view: crate::mobs::world::test_player(Vec3::new(3.5, 64.0, 0.5)),
                            })
                            .collect(),
                        Some(99),
                    )
                    .unwrap();
                    let mut world = world.clone();
                    world.player_selection = Some(&selection);
                    world.mob_hooks = with_hook.then_some(&hook as &dyn MobHooks);
                    let kind = std::sync::Arc::new(types.types["minecraft:frog"].clone());
                    let mut t = TestMob::new(1, kind, Vec3::new(0.5, 64.0, 0.5), 0.0);
                    let TestMob {
                        mob: m,
                        base,
                        synced,
                    } = &mut t;
                    register(m);
                    base.flags.insert(BaseFlags::ON_GROUND);
                    crate::mobs::animal_brain::init(m, 0);
                    crate::mobs::animal_brain::mem(m)
                        .nearest_attackable
                        .set(Who::Mob(2));
                    let mut events = Vec::new();
                    let mut fixture = crate::health::TestLevel::new(0);
                    let mut bx = crate::mobs::animal_brain::Bx {
                        w: &world,
                        base,
                        synced,
                        level: &mut fixture.level(),
                        events: &mut events,
                        now: world.game_time,
                    };
                    let mut attack = crate::mobs::frog_brain::FrogBehavior::start_attacking();
                    assert_eq!(
                        attack.try_start(m, &mut bx),
                        expected.is_some(),
                        "{outcome:?}"
                    );
                    attack.tick_or_stop(m, &mut bx);
                    assert_eq!(attack_target(m), expected.map(Who::Mob));
                    assert_eq!(hook.1.get(), usize::from(with_hook));
                    assert_eq!(selection.selected().unwrap().entity_id, 99);
                    assert!(!selection.has_switched());
                    if expected.is_some() {
                        let mut tongue = crate::mobs::frog_brain::FrogBehavior::shoot_tongue();
                        assert!(tongue.try_start(m, &mut bx), "the tongue starts");
                        assert_eq!(
                            bx.synced.read().species().and_then(|s| s.tongue_target()),
                            Some(expected)
                        );
                        tongue.do_stop(m, &mut bx);
                        assert_eq!(attack_target(m), None);
                        assert_eq!(
                            bx.synced.read().species().and_then(|s| s.tongue_target()),
                            Some(None)
                        );
                        assert_eq!(
                            hook.1.get(),
                            usize::from(with_hook),
                            "ShootTongue.stop erases memory directly"
                        );
                    }
                }
            }
        ));
    }

    /// `Frog.travelInWater`: the move uses `getSpeed` (the speed the move
    /// control stored, here 0.25, not the movement attribute 1.0 and not the
    /// turtle's 0.1), then the whole motion is scaled by 0.9. Out of water
    /// this path does not run.
    #[test]
    #[ignore = "daily"]
    fn water_travel_uses_get_speed_and_scales_by_nine_tenths() {
        let ran = crate::mobs::world::with_test_world(&[], |w, _| {
            let mut m = frog();
            m.attrs.speed = 1.0;
            m.ai.speed = 0.25;
            m.base.yaw = 0.0;
            m.base.velocity = Vec3::new(1.0, -0.5, 0.125);
            let mut test_level = crate::health::TestLevel::new(0);
            m.base.flags.insert(BaseFlags::IN_WATER);
            m.set_position(Vec3::new(0.5, 80.0, 0.5));
            m.mob.travel(
                &mut m.base,
                &mut m.synced,
                w,
                &mut test_level.level(),
                Vec3::new(0.0, 0.0, 1.0),
                &mut Vec::new(),
            );
            // (1, -0.5, 0.125) + (0, 0, getSpeed 0.25) = (1, -0.5, 0.375),
            // then * 0.9 = (0.9, -0.45, 0.3375).
            assert!(
                (m.base.velocity.x - 0.9).abs() < 1.0e-9,
                "{}",
                m.base.velocity.x
            );
            assert!(
                (m.base.velocity.y - -0.45).abs() < 1.0e-9,
                "{}",
                m.base.velocity.y
            );
            assert!(
                (m.base.velocity.z - 0.3375).abs() < 1.0e-9,
                "{}",
                m.base.velocity.z
            );
        });
        // Without a test world the closure does not run; there is nothing else to check.
        assert!(ran, "vanilla data is missing");
    }

    /// `Frog.updateWalkAnimation`: target `min(distance * 25, 1)`, 0 while
    /// the jump animation is started, eased by 0.4 (`WalkAnimationState.update`).
    #[test]
    fn a_frog_walks_its_legs_at_the_vanilla_rate() {
        let mut m = frog();
        m.mob.previous = m.base.position();
        let p = m.base.position();
        m.set_position(Vec3::new(p.x + 0.02, p.y, p.z));
        let old = m.server_old();
        m.mob.update_walk_animation(&m.base, m.synced.read(), old);
        assert!((m.limb_speed - 0.5 * 0.4).abs() < 1e-6, "{}", m.limb_speed);
        assert!((m.limb_position - m.limb_speed).abs() < 1e-6);

        let mut m = frog();
        m.mob.previous = m.base.position();
        let p = m.base.position();
        m.set_position(Vec3::new(p.x + 0.1, p.y, p.z));
        let old = m.server_old();
        m.mob.update_walk_animation(&m.base, m.synced.read(), old);
        assert!((m.limb_speed - 0.4).abs() < 1e-6, "{}", m.limb_speed);

        let mut m = frog();
        m.anim.states[JUMP].start(0.0);
        m.mob.previous = m.base.position();
        let p = m.base.position();
        m.set_position(Vec3::new(p.x + 0.02, p.y, p.z));
        let old = m.server_old();
        m.mob.update_walk_animation(&m.base, m.synced.read(), old);
        assert_eq!(m.limb_speed, 0.0);
    }

    /// `LongJumpToRandomPos.start`: the 9 x 5 x 9 box without the frog's own
    /// block, x fastest, then y, then z, each weighted by its squared distance.
    #[test]
    fn the_candidates_cover_the_jump_box_in_vanilla_order() {
        let c = candidates([10, 64, -3], JUMP_WIDTH, JUMP_HEIGHT);
        assert_eq!(c.len(), 9 * 5 * 9 - 1);
        assert_eq!(c[0], ([6, 62, -7], 16 + 4 + 16));
        assert_eq!(c[1], ([7, 62, -7], 9 + 4 + 16));
        assert_eq!(c[9], ([6, 63, -7], 16 + 1 + 16));
        assert_eq!(c[45], ([6, 62, -6], 16 + 4 + 9));
        assert!(!c.iter().any(|(p, _)| *p == [10, 64, -3]));
        assert_eq!(c.last().unwrap().0, [14, 66, 1]);
    }

    /// `WeightedRandom.getRandomItem`: `nextInt(total)` walked down the
    /// list, and the drawn candidate is removed.
    #[test]
    fn a_draw_takes_the_weighted_candidate_out() {
        let mut j = LongJump {
            candidates: vec![([0, 0, 0], 1), ([1, 0, 0], 4), ([2, 0, 0], 9)],
            ..LongJump::default()
        };
        let mut r = LegacyRandom::new(7);
        let mut lr = r.clone();
        let pick = r.next_int_bound(14).unwrap();
        let want = if pick < 1 {
            0
        } else if pick < 5 {
            1
        } else {
            2
        };
        assert_eq!(j.draw(&mut lr).unwrap().0, [want, 0, 0]);
        assert_eq!(j.candidates.len(), 2);
        assert!(!j.candidates.iter().any(|c| c.0 == [want, 0, 0]));
    }

    /// `CountDownCooldownTicks`: the memory falls by one a tick and is gone
    /// the tick after it reached 0; the sample is 100..=140, halved after a
    /// failed search, drawn from the level's random and not the frog's.
    #[test]
    fn pregnancy_is_a_memory_that_the_laying_erases() {
        let mut m = frog();
        assert!(!is_pregnant(&m));
        set_pregnant(&mut m, true);
        set_pregnant(&mut m, true);
        assert!(is_pregnant(&m));
        assert_eq!(
            m.extra.memories.iter().filter(|x| x.0 == PREGNANT).count(),
            1
        );
        set_pregnant(&mut m, false);
        assert!(!is_pregnant(&m));
    }

    #[test]
    fn the_land_search_goes_out_by_manhattan_distance() {
        let all: Vec<_> = manhattan_box([0, 0, 0], 8).collect();
        assert_eq!(all[0], [0, 0, 0]);
        assert_eq!(all.len(), 17 * 17 * 17);
        // x, then y, and +z before -z, at distance 1.
        assert_eq!(
            all[1..7],
            [
                [-1, 0, 0],
                [0, -1, 0],
                [0, 0, 1],
                [0, 0, -1],
                [0, 1, 0],
                [1, 0, 0]
            ]
        );
    }

    #[test]
    fn the_long_jump_cooldown_counts_down_and_is_erased() {
        let mut m = frog();
        let own = m.random.state();
        sample_cooldown(&mut m, &mut LegacyRandom::new(3), 2);
        let t = jump_cooldown(&m).unwrap();
        assert!((50..=70).contains(&t));
        assert_eq!(m.random.state(), own);
        set_jump_cooldown(&mut m, Some(1));
        set_jump_cooldown(&mut m, Some(0));
        assert_eq!(jump_cooldown(&m), Some(0));
        set_jump_cooldown(&mut m, None);
        assert_eq!(jump_cooldown(&m), None);
        assert!(!m.extra.memories.iter().any(|x| x.0 == LONG_JUMP_COOLDOWN));
    }

    /// `FrogAi.initCoreActivity`: `AnimalPanic(2.0)`. A hurt frog starts the
    /// core panic behaviour and walks at twice its speed.
    #[test]
    #[ignore = "daily"]
    fn a_hurt_frog_panics_at_vanillas_two_times_speed() {
        let ran = crate::mobs::world::with_built_test_world(
            &[],
            |world, registry| {
                for x in -2..=1 {
                    for z in -2..=1 {
                        world.chunks.insert(
                            (x, z),
                            std::sync::Arc::new(crate::chunk::Chunk::empty(x, z)),
                        );
                    }
                }
                let stone = registry.default_state("minecraft:stone").unwrap();
                for x in -8..=8 {
                    for z in -8..=8 {
                        world.set(x, 63, z, stone).unwrap();
                    }
                }
            },
            |w, types| {
                let kind = std::sync::Arc::new(types.types["minecraft:frog"].clone());
                let mut t = TestMob::new(1, kind, Vec3::new(0.5, 64.0, 0.5), 0.0);
                let TestMob {
                    mob: m,
                    base,
                    synced,
                } = &mut t;
                register(m);
                base.flags.insert(BaseFlags::ON_GROUND);
                crate::mobs::animal_brain::init(m, 0);
                crate::mobs::animal_brain::mem(m).hurt_by.set(true);
                let mut events = Vec::new();
                let mut fixture = crate::health::TestLevel::new(0);
                crate::mobs::animal_brain::tick(
                    m,
                    base,
                    synced,
                    w,
                    &mut fixture.level(),
                    &mut events,
                );
                assert!(m.ai.panicking);
                assert_eq!(
                    crate::mobs::animal_brain::mem_ref(m)
                        .and_then(|mm| mm.walk_target.value())
                        .map(|walk| walk.speed),
                    Some(2.0)
                );
            },
        );
        assert!(ran, "vanilla data is missing");
    }

    /// `Frog` keeps its pregnancy as the `IS_PREGNANT` brain memory, and
    /// `Brain.Packed` saves every memory: `mob_to_nbt`/`mob_from_nbt` are the
    /// pair `Game::mob_tree_nbt` and `Game::load_mob` go through. Sunrise read
    /// the memory back but wrote no `Brain` for a frog, so a frog made
    /// pregnant in play that unloaded with its chunk came back unpregnant and
    /// never laid its frogspawn.
    #[test]
    fn a_pregnant_frog_keeps_its_pregnancy_through_a_save() {
        use crate::entity_nbt::{mob_from_nbt, mob_to_nbt};
        use sunrise_core::nbt::Tag;
        let memory = |tag: &Tag| {
            tag.get("Brain")
                .and_then(|b| b.get("memories"))
                .and_then(|b| b.get("minecraft:is_pregnant"))
                .cloned()
        };
        let mut m = frog();
        set_pregnant(&mut m, true);
        let saved = mob_to_nbt(
            &m.mob,
            &m.base,
            m.synced.read(),
            None,
            None,
            |_| None,
            &Default::default(),
        );
        assert_eq!(
            memory(&saved),
            Some(Tag::compound([(
                "value",
                Tag::Compound(Default::default())
            )])),
            "the save names the pregnancy"
        );
        let types = std::collections::HashMap::from([(m.kind.id.clone(), m.kind.clone())]);
        let (_, back, _) = mob_from_nbt(&saved, &types, 2, None).unwrap();
        assert!(is_pregnant(&back), "the reloaded frog is pregnant");
        // A frog that laid its spawn saves no memory, even over a compound
        // that still names one.
        set_pregnant(&mut m, false);
        let saved = mob_to_nbt(
            &m.mob,
            &m.base,
            m.synced.read(),
            Some(&saved),
            None,
            |_| None,
            &Default::default(),
        );
        assert_eq!(memory(&saved), None, "a laid frog saves no pregnancy");
        let (_, back, _) = mob_from_nbt(&saved, &types, 3, None).unwrap();
        assert!(!is_pregnant(&back), "and does not come back pregnant");
    }

    /// `TryLaySpawnOnFluidNearLand`: the frogspawn is set, then
    /// `block_place` is posted from the frog at the new block, then the lay
    /// sound, and the pregnancy is erased.
    #[test]
    #[ignore = "daily"]
    fn laying_frogspawn_posts_block_place_from_the_frog() {
        let ran = crate::mobs::world::with_built_test_world(
            &[],
            |world, registry| {
                world.chunks.insert(
                    (0, 0),
                    std::sync::Arc::new(crate::chunk::Chunk::empty(0, 0)),
                );
                let water = registry.default_state("minecraft:water").unwrap();
                world.set(8, 63, 7, water).unwrap();
            },
            |w, _| {
                let mut m = frog();
                m.set_position(Vec3::new(8.5, 64.0, 8.5));
                m.base.flags.insert(BaseFlags::ON_GROUND);
                set_pregnant(&mut m, true);
                crate::mobs::animal_brain::init(&mut m.mob, 0);
                crate::mobs::animal_brain::mem(&mut m.mob).walk_target.set(
                    crate::mobs::animal_brain::WalkTarget {
                        target: crate::mobs::animal_brain::Tracker::Block([8, 63, 7]),
                        speed: 1.0,
                        close: 0,
                    },
                );
                let mut lr = crate::health::TestLevel::new(3);
                let mut events = Vec::new();
                let mut bx = crate::mobs::animal_brain::Bx {
                    w,
                    base: &mut m.base,
                    synced: &mut m.synced,
                    level: &mut lr.level(),
                    events: &mut events,
                    now: w.game_time,
                };
                let mut lay = crate::mobs::frog_brain::FrogBehavior::try_lay_spawn();
                assert!(lay.try_start(&mut m.mob, &mut bx));
                lay.tick_or_stop(&mut m.mob, &mut bx);
                let spawn = w.registry.default_state("minecraft:frogspawn").unwrap();
                assert!(
                    events
                        .iter()
                        .any(|e| matches!(e, MobEvent::SetBlock { pos: [8, 64, 7], state } if *state == spawn)),
                    "the frogspawn is set: {events:?}"
                );
                assert!(
                    events.iter().any(|e| matches!(
                        e,
                        MobEvent::GameEvent {
                            event: "minecraft:block_place",
                            at: [8.5, 64.5, 7.5],
                            source: 1,
                            state,
                        } if *state == spawn
                    )),
                    "the new frogspawn posts block_place from the frog: {events:?}"
                );
                assert!(!is_pregnant(&m), "laying erases the pregnancy");
            },
        );
        assert!(ran, "vanilla data is missing");
    }
}
