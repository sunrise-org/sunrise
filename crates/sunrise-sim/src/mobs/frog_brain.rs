//! `FrogAi`'s activities as brain behaviours: the shore search, the swim
//! fallback gate, croaking, the tongue, long jumps and laying spawn. Core
//! sinks and the shared stroll/look/temptation behaviours live in
//! `animal_brain`.
use super::{
    Mob, MobEvent, MobWorld, Who,
    animal_brain::{Bx, Tracker, WalkTarget, mem, mem_ref},
    brain::Timed,
    frog::{self, HORIZONTAL, LongJump, can_eat, jump_cooldown, manhattan_box, set_jump_cooldown},
    goals::{Cx, Goal},
    sync,
};
use crate::blocks::Fluid;
use crate::store::base::{BaseFlags, EntityBase};
use mod_api::SoundSource;
use sunrise_core::geometry::Direction;

/// A frog brain behaviour outside the shared `animal_brain` table.
#[derive(Clone, Debug)]
pub(super) enum FrogBehavior {
    /// `TryFindLand.create(range, speed)`.
    TryFindLand {
        running: bool,
        range: i32,
        speed: f32,
        next_ok: i64,
    },
    /// `TryFindLandNearLiquid.create(8, 1.0, FROG_TRIES_TO_FIND_LAND_NEAR)`.
    TryFindLandNearLiquid { running: bool, next_ok: i64 },
    /// `TryLaySpawnOnFluidNearLand.create(FROGSPAWN)`.
    TryLaySpawn { running: bool },
    /// `RandomStroll.swim(speed)`.
    SwimStroll { running: bool, speed: f32 },
    /// `Croak`.
    Croak {
        running: bool,
        t: Timed,
        counter: i32,
    },
    /// `StartAttacking.create(canAttack, NEAREST_ATTACKABLE)`.
    StartAttacking { running: bool },
    /// `StopAttackingIfTargetInvalid.create()`.
    StopAttacking { running: bool },
    /// `ShootTongue`.
    ShootTongue { running: bool, t: Timed },
    /// `LongJumpMidJump` and `LongJumpToPreferredBlock`.
    LongJump {
        running: bool,
        t: Timed,
        state: LongJump,
    },
    /// `CountDownCooldownTicks(LONG_JUMP_COOLDOWN_TICKS)`.
    CountDownLongJump { running: bool, t: Timed },
}

impl FrogBehavior {
    pub(super) fn try_find_land(range: i32, speed: f32) -> Self {
        Self::TryFindLand {
            running: false,
            range,
            speed,
            next_ok: 0,
        }
    }
    pub(super) fn try_find_land_near_liquid() -> Self {
        Self::TryFindLandNearLiquid {
            running: false,
            next_ok: 0,
        }
    }
    pub(super) fn try_lay_spawn() -> Self {
        Self::TryLaySpawn { running: false }
    }
    pub(super) fn swim_stroll(speed: f32) -> Self {
        Self::SwimStroll {
            running: false,
            speed,
        }
    }
    pub(super) fn croak() -> Self {
        Self::Croak {
            running: false,
            t: Timed::new(100, 100),
            counter: 0,
        }
    }
    pub(super) fn start_attacking() -> Self {
        Self::StartAttacking { running: false }
    }
    pub(super) fn stop_attacking() -> Self {
        Self::StopAttacking { running: false }
    }
    pub(super) fn shoot_tongue() -> Self {
        Self::ShootTongue {
            running: false,
            t: Timed::new(100, 100),
        }
    }
    pub(super) fn long_jump() -> Self {
        Self::LongJump {
            running: false,
            t: Timed::new(200, 200),
            state: LongJump::default(),
        }
    }
    pub(super) fn count_down_long_jump() -> Self {
        Self::CountDownLongJump {
            running: false,
            t: Timed::new(60, 60),
        }
    }

    pub(super) fn running(&self) -> bool {
        match self {
            Self::TryFindLand { running, .. }
            | Self::TryFindLandNearLiquid { running, .. }
            | Self::TryLaySpawn { running }
            | Self::SwimStroll { running, .. }
            | Self::Croak { running, .. }
            | Self::StartAttacking { running }
            | Self::StopAttacking { running }
            | Self::ShootTongue { running, .. }
            | Self::LongJump { running, .. }
            | Self::CountDownLongJump { running, .. } => *running,
        }
    }

    pub(super) fn reset(&mut self) {
        if let Self::LongJump { running, state, .. } = self {
            *state = LongJump::default();
            *running = false;
        } else {
            self.set_running(false);
        }
    }

    fn set_running(&mut self, on: bool) {
        match self {
            Self::TryFindLand { running, .. }
            | Self::TryFindLandNearLiquid { running, .. }
            | Self::TryLaySpawn { running }
            | Self::SwimStroll { running, .. }
            | Self::Croak { running, .. }
            | Self::StartAttacking { running }
            | Self::StopAttacking { running }
            | Self::ShootTongue { running, .. }
            | Self::LongJump { running, .. }
            | Self::CountDownLongJump { running, .. } => *running = on,
        }
    }
}

fn as_cx<'b, 'w, 'l>(bx: &'b mut Bx<'_, 'w, 'l>) -> Cx<'b, 'w, 'l> {
    Cx {
        base: &mut *bx.base,
        synced: &mut *bx.synced,
        w: bx.w,
        level: &mut *bx.level,
        events: &mut *bx.events,
    }
}

fn block_of(base: &EntityBase) -> [i32; 3] {
    let p = base.position();
    [p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32]
}

fn tracker_entity(who: Who, eye: bool) -> Tracker {
    Tracker::Entity {
        who,
        eye,
        block_eye: false,
    }
}

/// `TryFindLand` / `TryFindLandNearLiquid`: the Manhattan scan stops at the
/// first standable cell, using the frog's own collision context, and keeps
/// its retry deadline while it cannot look for a target.
fn find_land_cell(
    m: &Mob,
    base: &EntityBase,
    w: &MobWorld,
    range: i32,
    near_liquid: bool,
) -> Option<[i32; 3]> {
    let at = block_of(base);
    manhattan_box(at, range).find(|&p| {
        if p[0] == at[0] && p[2] == at[2] {
            return false;
        }
        if w.collision_bounds_in_context(m, base, p).is_some()
            || w.fluid(p[0], p[1], p[2]) != Fluid::None
        {
            return false;
        }
        let below = [p[0], p[1] - 1, p[2]];
        if near_liquid {
            if w.collision_bounds_in_context(m, base, below).is_none() {
                return false;
            }
            HORIZONTAL.iter().any(|d| {
                let n = [p[0] + d[0], p[1], p[2] + d[1]];
                w.facts.is_air(w.world.block(n[0], n[1], n[2]))
                    && w.fluid(n[0], n[1] - 1, n[2]) == Fluid::Water
            })
        } else {
            w.facts
                .get(w.world.block(below[0], below[1], below[2]))
                .sturdy_full
                & (1 << Direction::Up as u8)
                != 0
        }
    })
}

impl FrogBehavior {
    pub(super) fn try_start(&mut self, m: &mut Mob, cx: &mut Bx) -> bool {
        if self.running() {
            return false;
        }
        match self {
            Self::TryFindLand {
                running,
                range,
                speed,
                next_ok,
            } => {
                if mem(m).attack_target.present() || mem(m).walk_target.present() {
                    return false;
                }
                let at = block_of(cx.base);
                if cx.w.fluid(at[0], at[1], at[2]) != Fluid::Water {
                    return false;
                }
                let now = cx.now;
                if now < *next_ok {
                    *next_ok = now + 60;
                    *running = true;
                    return true;
                }
                if let Some(pos) = find_land_cell(m, cx.base, cx.w, *range, false) {
                    mem(m).look_target.set(Tracker::Block(pos));
                    mem(m).walk_target.set(WalkTarget {
                        target: Tracker::Block(pos),
                        speed: *speed,
                        close: 1,
                    });
                }
                *next_ok = now + 60;
                *running = true;
                true
            }
            Self::TryFindLandNearLiquid { running, next_ok } => {
                if mem(m).attack_target.present() || mem(m).walk_target.present() {
                    return false;
                }
                let at = block_of(cx.base);
                if cx.w.fluid(at[0], at[1], at[2]) == Fluid::Water {
                    return false;
                }
                let now = cx.now;
                if now < *next_ok {
                    *next_ok = now + 40;
                    *running = true;
                    return true;
                }
                if let Some(pos) = find_land_cell(m, cx.base, cx.w, 8, true) {
                    mem(m).look_target.set(Tracker::Block(pos));
                    mem(m).walk_target.set(WalkTarget {
                        target: Tracker::Block(pos),
                        speed: 1.0,
                        close: 0,
                    });
                }
                *next_ok = now + 40;
                *running = true;
                true
            }
            Self::TryLaySpawn { running } => {
                let mm = mem_ref(m);
                if mm.is_some_and(|mm| mm.attack_target.present() || !mm.walk_target.present())
                    || !frog::is_pregnant(m)
                {
                    return false;
                }
                if !cx.base.flags.contains(BaseFlags::IN_WATER)
                    && cx.base.flags.contains(BaseFlags::ON_GROUND)
                {
                    let below = block_of(cx.base);
                    let below = [below[0], below[1] - 1, below[2]];
                    for d in HORIZONTAL {
                        let rel = [below[0] + d[0], below[1], below[2] + d[1]];
                        let open_top =
                            cx.w.collision_bounds(rel)
                                .is_none_or(|b| b.max_position().y < 1.0);
                        let supports = cx.w.fluid(rel[0], rel[1], rel[2]) == Fluid::Water
                            || cx.w.has_tag(
                                "minecraft:supports_frogspawn",
                                cx.w.block_name(rel[0], rel[1], rel[2]),
                            );
                        let spawn = [rel[0], rel[1] + 1, rel[2]];
                        if open_top
                            && supports
                            && cx
                                .w
                                .facts
                                .is_air(cx.w.world.block(spawn[0], spawn[1], spawn[2]))
                        {
                            if let Some(state) = cx.w.registry.default_state("minecraft:frogspawn")
                            {
                                cx.events.push(MobEvent::SetBlock { pos: spawn, state });
                                cx.events.push(MobEvent::GameEvent {
                                    event: "minecraft:block_place",
                                    at: [
                                        f64::from(spawn[0]) + 0.5,
                                        f64::from(spawn[1]) + 0.5,
                                        f64::from(spawn[2]) + 0.5,
                                    ],
                                    source: cx.base.id.get(),
                                    state,
                                });
                            }
                            cx.events.push(MobEvent::bound_sound(
                                cx.base,
                                "entity.frog.lay_spawn",
                                SoundSource::Blocks,
                                1.0,
                                1.0,
                            ));
                            frog::set_pregnant(m, false);
                            *running = true;
                            return true;
                        }
                    }
                    *running = true;
                    return true;
                }
                false
            }
            Self::SwimStroll { running, speed } => {
                if mem(m).walk_target.present() || !cx.base.flags.contains(BaseFlags::IN_WATER) {
                    return false;
                }
                let target = super::animal_brain::swim_stroll_target(m, cx.base, cx.w);
                let point = target.map(|p| WalkTarget {
                    target: Tracker::Block([
                        p.x.floor() as i32,
                        p.y.floor() as i32,
                        p.z.floor() as i32,
                    ]),
                    speed: *speed,
                    close: 0,
                });
                mem(m).walk_target.set_opt(point);
                *running = true;
                true
            }
            Self::Croak {
                running,
                t,
                counter,
            } => {
                if mem(m).walk_target.present() || m.extra.pose != sync::STANDING {
                    return false;
                }
                if !cx.begin(t) {
                    return false;
                }
                if !cx.base.flags.contains(BaseFlags::IN_WATER)
                    && !cx.base.flags.contains(BaseFlags::IN_LAVA)
                {
                    frog::set_pose(m, cx.base, sync::CROAKING);
                    *counter = 0;
                }
                *running = true;
                true
            }
            Self::StartAttacking { running } => {
                if mem(m).attack_target.present() || mem(m).breed_target.present() {
                    return false;
                }
                let Some(target) = mem(m).nearest_attackable.value() else {
                    return false;
                };
                if !start_attacking(m, cx, target) {
                    return false;
                }
                *running = true;
                true
            }
            Self::StopAttacking { running } => {
                let Some(target) = mem(m).attack_target.value() else {
                    return false;
                };
                let valid = match target {
                    Who::Mob(id) => cx.w.seen(id).is_some_and(|s| s.alive && s.seen_as_enemy()),
                    Who::Player => {
                        cx.w.selected_player()
                            .is_some_and(|p| p.alive && !p.spectator && !p.creative)
                    }
                } && mem(m)
                    .cant_reach_walk_target_since
                    .value()
                    .is_none_or(|since| cx.now - since <= 200);
                if !valid {
                    mem(m).attack_target.clear();
                    m.extra.frog.target = None;
                }
                *running = true;
                true
            }
            Self::ShootTongue { running, t } => {
                let mm = mem_ref(m);
                if mm.is_none_or(|mm| {
                    mm.walk_target.present()
                        || !mm.attack_target.present()
                        || mm.is_panicking.present()
                }) {
                    return false;
                }
                let Some(target) = mem(m).attack_target.value() else {
                    return false;
                };
                let Who::Mob(id) = target else { return false };
                let Some(t_seen) = cx.w.seen(id).filter(|s| s.alive) else {
                    return false;
                };
                let at = [t_seen.position.x, t_seen.position.y, t_seen.position.z];
                let can_reach = m
                    .create_path_to_entity(cx.base, cx.synced.read(), cx.w, at, 0)
                    .is_some_and(|p| f64::from(p.dist_to_target) < frog::EATING_DISTANCE);
                if !can_reach {
                    mem(m).attack_target.clear();
                    m.extra.frog.target = None;
                    add_unreachable_target(m, Who::Mob(id));
                    return false;
                }
                let pose = m.extra.pose;
                if pose == sync::CROAKING || !can_eat(t_seen.species, t_seen.size) {
                    return false;
                }
                if !cx.begin(t) {
                    return false;
                }
                mem(m).look_target.set(tracker_entity(Who::Mob(id), true));
                if let Some(s) = cx.synced.species_mut() {
                    s.set_tongue_target(Some(id));
                }
                mem(m).walk_target.set(WalkTarget {
                    target: Tracker::Block([
                        t_seen.position.x.floor() as i32,
                        t_seen.position.y.floor() as i32,
                        t_seen.position.z.floor() as i32,
                    ]),
                    speed: 2.0,
                    close: 0,
                });
                let f = &mut m.extra.frog;
                f.path_counter = 10;
                f.time = 0;
                f.phase = frog::Phase::MoveToTarget;
                *running = true;
                true
            }
            Self::LongJump {
                running, t, state, ..
            } => {
                let mut c = as_cx(cx);
                if !state.can_use(m, &mut c) {
                    return false;
                }
                if !cx.begin(t) {
                    return false;
                }
                let mut c = as_cx(cx);
                state.start(m, &mut c);
                mem(m).long_jump_mid_jump.clear();
                *running = true;
                true
            }
            Self::CountDownLongJump { running, t } => {
                if jump_cooldown(m).is_none() {
                    return false;
                }
                if !cx.begin(t) {
                    return false;
                }
                *running = true;
                true
            }
        }
    }

    pub(super) fn tick_or_stop(&mut self, m: &mut Mob, cx: &mut Bx) {
        let now = cx.now;
        match self {
            Self::TryFindLand { running, .. }
            | Self::TryFindLandNearLiquid { running, .. }
            | Self::TryLaySpawn { running }
            | Self::SwimStroll { running, .. }
            | Self::StartAttacking { running }
            | Self::StopAttacking { running } => {
                *running = false;
            }
            Self::Croak {
                running,
                t,
                counter,
            } => {
                if *running && (t.timed_out(now) || *counter >= frog::CROAK_TICKS) {
                    self.do_stop(m, cx);
                } else if *running {
                    *counter += 1;
                }
            }
            Self::ShootTongue { running, t } => {
                let still = mem_ref(m)
                    .is_some_and(|mm| mm.attack_target.present() && !mm.is_panicking.present())
                    && m.extra.frog.phase != frog::Phase::Done;
                if *running && (t.timed_out(now) || !still) {
                    self.do_stop(m, cx);
                } else if *running {
                    shoot_tongue_tick(m, cx);
                }
            }
            Self::LongJump {
                running, t, state, ..
            } => {
                let cont = if *running && !t.timed_out(now) {
                    let mut c = as_cx(cx);
                    state.can_continue(m, &mut c)
                } else {
                    false
                };
                if *running && !cont {
                    self.do_stop(m, cx);
                } else if *running {
                    let mut c = as_cx(cx);
                    state.tick(m, &mut c);
                    if state.mid_jump() {
                        mem(m).long_jump_mid_jump.set(());
                    }
                }
            }
            Self::CountDownLongJump { running, .. } => {
                if !*running {
                    return;
                }
                match jump_cooldown(m) {
                    Some(v) if v > 0 => set_jump_cooldown(m, Some(v - 1)),
                    _ => self.do_stop(m, cx),
                }
            }
        }
    }

    pub(super) fn do_stop(&mut self, m: &mut Mob, cx: &mut Bx) {
        match self {
            Self::Croak { running, .. } => {
                *running = false;
                frog::set_pose(m, cx.base, sync::STANDING);
            }
            Self::ShootTongue { running, .. } => {
                *running = false;
                mem(m).attack_target.clear();
                m.extra.frog.target = None;
                if let Some(s) = cx.synced.species_mut() {
                    s.set_tongue_target(None);
                }
                m.extra.frog.phase = frog::Phase::Done;
                frog::set_pose(m, cx.base, sync::STANDING);
            }
            Self::LongJump { running, state, .. } => {
                *running = false;
                let mut c = as_cx(cx);
                state.stop(m, &mut c);
                mem(m).long_jump_mid_jump.clear();
            }
            Self::CountDownLongJump { running, .. } => {
                *running = false;
                set_jump_cooldown(m, None);
            }
            _ => self.set_running(false),
        }
    }
}

fn add_unreachable_target(m: &mut Mob, target: Who) {
    let mut list = mem_ref(m)
        .and_then(|mm| mm.unreachable_tongue_targets.value())
        .unwrap_or_default();
    if !list.contains(&target) {
        if list.len() == 5 {
            list.remove(0);
        }
        list.push(target);
    }
    mem(m).unreachable_tongue_targets.set_ttl(list, 100);
}

fn start_attacking(m: &mut Mob, cx: &mut Bx, target: Who) -> bool {
    let Who::Mob(id) = target else { return false };
    let Some(t) = cx.w.seen(id).filter(|s| s.alive && s.seen_as_enemy()) else {
        return false;
    };
    let change = if cx.w.mob_hooks.is_none() {
        super::TargetChange::Set(Some(Who::Mob(t.id)))
    } else {
        let mut target_world = cx.w.clone();
        target_world.player = cx.w.selected_player().cloned();
        target_world.player_identity = cx.w.selected_player_identity();
        target_world.player_selection = None;
        target_world.change_target(m, cx.base, cx.synced.read(), true, Some(Who::Mob(t.id)))
    };
    let super::TargetChange::Set(Some(Who::Mob(id))) = change else {
        return false;
    };
    if !cx
        .w
        .seen(id)
        .is_some_and(|t| t.alive && can_eat(t.species, t.size))
    {
        return false;
    }
    mem(m).attack_target.set(Who::Mob(id));
    mem(m).cant_reach_walk_target_since.clear();
    m.extra.frog.target = Some(id);
    true
}

fn shoot_tongue_tick(m: &mut Mob, cx: &mut Bx) {
    let Some(target) = mem(m).attack_target.value() else {
        return;
    };
    let Who::Mob(id) = target else { return };
    let Some(t) = cx.w.seen(id) else { return };
    let pos = t.position;
    if let Some(s) = cx.synced.species_mut() {
        s.set_tongue_target(Some(id));
    }
    m.extra.frog.time += 1;
    match m.extra.frog.phase {
        frog::Phase::MoveToTarget => {
            if pos.distance_squared(cx.base.position())
                < frog::EATING_DISTANCE * frog::EATING_DISTANCE
            {
                cx.events.push(MobEvent::bound_sound(
                    cx.base,
                    "entity.frog.tongue",
                    SoundSource::Neutral,
                    2.0,
                    1.0,
                ));
                frog::set_pose(m, cx.base, sync::USING_TONGUE);
                let pull = cx.base.position().subtract(pos).normalize().scale(0.75);
                cx.events.push(MobEvent::SetVelocity {
                    target: Who::Mob(id),
                    velocity: [pull.x, pull.y, pull.z],
                });
                let f = &mut m.extra.frog;
                f.eat_timer = 0;
                f.phase = frog::Phase::CatchAnimation;
            } else if m.extra.frog.path_counter <= 0 {
                mem(m).walk_target.set(WalkTarget {
                    target: Tracker::Block([
                        pos.x.floor() as i32,
                        pos.y.floor() as i32,
                        pos.z.floor() as i32,
                    ]),
                    speed: 2.0,
                    close: 0,
                });
                m.extra.frog.path_counter = 10;
            } else {
                m.extra.frog.path_counter -= 1;
            }
        }
        frog::Phase::CatchAnimation => {
            let eat = m.extra.frog.eat_timer;
            m.extra.frog.eat_timer += 1;
            if eat >= 6 {
                m.extra.frog.phase = frog::Phase::EatAnimation;
                cx.events.push(MobEvent::bound_sound(
                    cx.base,
                    "entity.frog.eat",
                    SoundSource::Neutral,
                    2.0,
                    1.0,
                ));
                let mut c = as_cx(cx);
                super::ai::do_hurt_target(m, Who::Mob(id), &mut c);
                cx.events.push(MobEvent::RemoveKilled { target: id });
            }
        }
        frog::Phase::EatAnimation => {
            if m.extra.frog.eat_timer >= 10 {
                m.extra.frog.phase = frog::Phase::Done;
            } else {
                m.extra.frog.eat_timer += 1;
            }
        }
        frog::Phase::Done => {}
    }
}
