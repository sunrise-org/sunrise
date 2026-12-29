//! How a client moves a living entity it doesn't simulate along the
//! positions its server sends (vanilla `SteppedInterpolationHandler`, which
//! `LivingEntity.createInterpolationHandler` gives every living entity on a
//! client): each position is a step weighted by the ticks it took, and every
//! packet has the entity reach the last of them in the handler's interpolation
//! steps (3 ticks for most mobs), however many wait. A stepped path that starts
//! immediately (the server's `needsSync`) drops the steps still waiting.

use std::collections::VecDeque;
use sunrise_core::mth;

/// A position and rotation (`PositionAndRotation`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PosRot {
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
}

impl PosRot {
    /// `PositionAndRotation.is`: the same rotation and `Vec3.equals`
    /// position (`Double.compare`, so -0.0 is not 0.0).
    pub(crate) fn is(&self, position: [f64; 3], yaw: f32, pitch: f32) -> bool {
        self.yaw == yaw && self.pitch == pitch && same_position(self.position, position)
    }
}

/// `Vec3.equals`.
fn same_position(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| a[i].to_bits() == b[i].to_bits())
}

/// `PositionPath`: where a move packet puts an entity, either straight
/// there or through the positions the server stepped it through, each
/// with the ticks it took, and whether it starts immediately
/// (`startImmediately`) in place of what the entity was still walking.
#[derive(Clone, Debug, PartialEq)]
pub enum Path {
    Linear([f64; 3]),
    Stepped(Vec<([f64; 3], i32)>, bool),
}

impl Path {
    pub fn end(&self) -> [f64; 3] {
        match self {
            Path::Linear(p) => *p,
            Path::Stepped(steps, _) => steps.last().map_or([0.0; 3], |s| s.0),
        }
    }
}

/// What the client does with the entity when a packet arrives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    /// Moves on to it over the coming ticks.
    Interpolating,
    /// Already headed there: nothing changes.
    Unchanged,
    /// Is put there at once (`snapTo`): types with no update interval.
    Snap(PosRot),
}

/// `SteppedInterpolationHandler` and its `InterpolationData`.
#[derive(Clone, Debug)]
pub struct SteppedInterpolation {
    /// `AbstractInterpolationHandler.interpolationSteps`: the ticks a packet
    /// takes to show.
    steps: i32,
    /// `updateInterval`: the weight of a position sent without its own ticks.
    update_interval: i32,
    /// The data's own position and rotation: where the last packet said.
    target: PosRot,
    /// `currentStepPosRot`: where the walk is now.
    current: PosRot,
    /// Each step left and its weight.
    remaining: VecDeque<(PosRot, f32)>,
    remaining_ticks: f32,
    total_weight: f32,
    /// `AbstractInterpolationHandler.lastPositionAndRotation`: where the
    /// handler last left the entity.
    placed: PosRot,
}

/// `Mth.lerp(float, float, float)`.
fn lerp(a: f32, from: f32, to: f32) -> f32 {
    from + a * (to - from)
}

impl SteppedInterpolation {
    /// The handler of an entity type whose update interval is `steps` ticks.
    pub fn new(steps: i32) -> Self {
        Self::with_steps(steps, steps)
    }
    /// `create(entity, interpolationSteps)`: a handler that shows a packet in
    /// `steps` ticks whatever the type's `update_interval` (a player's).
    pub fn with_steps(steps: i32, update_interval: i32) -> Self {
        Self {
            steps,
            update_interval,
            target: PosRot::default(),
            current: PosRot::default(),
            remaining: VecDeque::new(),
            remaining_ticks: 0.0,
            total_weight: 0.0,
            placed: PosRot::default(),
        }
    }
    /// `hasActiveInterpolation`.
    pub fn active(&self) -> bool {
        self.remaining_ticks > 0.0
    }
    /// Where the entity is headed: the last packet's position and rotation
    /// while interpolating (`AbstractInterpolationHandler.interpolateTo`'s
    /// `current`), else where it is.
    pub fn heading(&self, entity: PosRot) -> PosRot {
        if self.active() { self.target } else { entity }
    }
    /// `AbstractInterpolationHandler.interpolateTo(path, yRot, xRot,
    /// hasRotation)` for an entity at `entity`: a packet without a position
    /// (`path` None) keeps the one it is headed for, one without a rotation
    /// the rotation.
    pub fn interpolate_to(
        &mut self,
        entity: PosRot,
        path: Option<Path>,
        rotation: Option<(f32, f32)>,
    ) -> Start {
        let current = self.heading(entity);
        let path = path.unwrap_or(Path::Linear(current.position));
        let (yaw, pitch) = rotation.unwrap_or((current.yaw, current.pitch));
        let end = path.end();
        if self.steps == 0 {
            self.cancel();
            return Start::Snap(PosRot {
                position: end,
                yaw,
                pitch,
            });
        }
        if self.active() && self.target.is(end, yaw, pitch) {
            return Start::Unchanged;
        }
        // SteppedInterpolationHandler.startInterpolating.
        if matches!(path, Path::Stepped(_, true)) {
            self.cancel();
        }
        if !self.active() {
            self.current = entity;
        }
        if same_position(end, self.target.position) {
            self.add_step(
                PosRot {
                    position: end,
                    yaw,
                    pitch,
                },
                self.update_interval,
            );
        } else {
            self.add_steps(&path, yaw, pitch);
        }
        self.target = PosRot {
            position: end,
            yaw,
            pitch,
        };
        self.remaining_ticks = self.steps as f32;
        // setLastPositionAndRotation.
        self.placed = entity;
        Start::Interpolating
    }
    /// `cancel` (`InterpolationData.reset`).
    pub fn cancel(&mut self) {
        self.remaining.clear();
        self.remaining_ticks = 0.0;
        self.total_weight = 0.0;
    }
    /// `AbstractInterpolationHandler.interpolate`, once a client tick: where
    /// the entity is put, or None when there is nothing to walk (and the
    /// handler resets). An entity the client moves only this way needs
    /// nothing before it; one it also moves itself (the mount it drives) has
    /// [`Self::follow`] first.
    pub fn interpolate(&mut self) -> Option<PosRot> {
        if !self.active() {
            self.cancel();
            return None;
        }
        // doInterpolate: advance by the level's relative tick speed (1 at the normal tick rate).
        self.advance(1.0);
        let at = self.current;
        // setLastPositionAndRotation: the rotation setRot applied (setXRot clamps the
        // pitch), so only the entity's own turns move the steps later.
        self.placed = PosRot {
            yaw: at.yaw % 360.0,
            pitch: (at.pitch % 360.0).clamp(-90.0, 90.0),
            ..at
        };
        Some(at)
    }
    /// `adjustInterpolationTargetFromDeltas`, at the start of `interpolate`:
    /// what the entity, now at `entity`, moved and turned by itself since the
    /// handler last put it carries the target and its steps along, the move
    /// only where `fits` says the entity fits at the moved target
    /// (`adjustInterpolationPosition`'s `noCollision`).
    pub fn follow(&mut self, entity: PosRot, fits: impl FnOnce([f64; 3]) -> bool) {
        if !self.active() {
            return;
        }
        let moved: [f64; 3] = [0, 1, 2].map(|i| entity.position[i] - self.placed.position[i]);
        if moved.iter().map(|d| d * d).sum::<f64>() > f64::from(1.0e-5_f32) {
            let to = [0, 1, 2].map(|i| self.target.position[i] + moved[i]);
            if fits(to) {
                self.add_delta(moved);
            }
        }
        // The client's yaw may be a whole turn from the handler's.
        self.add_rotation(
            mth::wrap_degrees_f32(entity.yaw - self.placed.yaw),
            entity.pitch - self.placed.pitch,
        );
    }
    /// `InterpolationData.addDelta`: the target, every step left and the
    /// place the walk is at move by `delta`.
    fn add_delta(&mut self, delta: [f64; 3]) {
        let shift = |p: &mut PosRot| {
            for (axis, d) in p.position.iter_mut().zip(delta) {
                *axis += d;
            }
        };
        shift(&mut self.target);
        self.remaining.iter_mut().for_each(|(step, _)| shift(step));
        shift(&mut self.current);
    }
    /// `InterpolationData.addRotation`: the same for a turn.
    fn add_rotation(&mut self, yaw: f32, pitch: f32) {
        let turn = |p: &mut PosRot| {
            p.yaw += yaw;
            p.pitch += pitch;
        };
        turn(&mut self.target);
        self.remaining.iter_mut().for_each(|(step, _)| turn(step));
        turn(&mut self.current);
    }
    /// `InterpolationData.addStep`.
    fn add_step(&mut self, step: PosRot, weight: i32) {
        self.remaining.push_back((step, weight as f32));
        self.total_weight += weight as f32;
    }
    /// `InterpolationData.addSteps`: a stepped path's steps take their own
    /// ticks, turning by the share of the path each one ends.
    fn add_steps(&mut self, path: &Path, yaw: f32, pitch: f32) {
        match path {
            Path::Linear(p) => self.add_step(
                PosRot {
                    position: *p,
                    yaw,
                    pitch,
                },
                self.update_interval,
            ),
            Path::Stepped(steps, _) => {
                if yaw == self.target.yaw && pitch == self.target.pitch {
                    for (p, ticks) in steps {
                        self.add_step(
                            PosRot {
                                position: *p,
                                yaw,
                                pitch,
                            },
                            *ticks,
                        );
                    }
                    return;
                }
                let total = steps.iter().fold(0_i32, |sum, s| sum.wrapping_add(s.1));
                let mut offset = 0_i32;
                let (from_yaw, from_pitch) = (self.target.yaw, self.target.pitch);
                for (p, ticks) in steps {
                    offset = offset.wrapping_add(*ticks);
                    let a = offset as f32 / total as f32;
                    let step = PosRot {
                        position: *p,
                        yaw: mth::rot_lerp_f32(a, from_yaw, yaw),
                        pitch: lerp(a, from_pitch, pitch),
                    };
                    self.add_step(step, *ticks);
                }
            }
        }
    }
    /// `InterpolationData.advance`: this tick's share of the weight left.
    fn advance(&mut self, ticks: f32) {
        let weight = ticks * self.total_weight / self.remaining_ticks;
        self.total_weight -= weight;
        self.remaining_ticks -= ticks;
        if !self.advance_to_next_step(weight) {
            self.cancel();
        }
    }
    /// `InterpolationData.advanceToNextStep`: whether a step is left to walk.
    fn advance_to_next_step(&mut self, mut advance: f32) -> bool {
        while let Some((step, weight)) = self.remaining.front_mut() {
            if advance < *weight {
                let a = advance / *weight;
                if a > 0.0 {
                    let t = f64::from(a);
                    let (from, to) = (self.current.position, step.position);
                    self.current = PosRot {
                        position: [0, 1, 2].map(|i| from[i] + t * (to[i] - from[i])),
                        yaw: mth::rot_lerp_f32(a, self.current.yaw, step.yaw),
                        pitch: lerp(a, self.current.pitch, step.pitch),
                    };
                }
                *weight -= advance;
                return true;
            }
            advance -= *weight;
            self.current = *step;
            self.remaining.pop_front();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64) -> PosRot {
        PosRot {
            position: [x, 0.0, 0.0],
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    #[test]
    fn a_position_takes_the_update_interval_to_reach() {
        let mut h = SteppedInterpolation::new(3);
        let mut entity = at(0.0);
        h.interpolate_to(entity, Some(Path::Linear([0.3, 0.0, 0.0])), None);
        let mut seen = Vec::new();
        while let Some(p) = h.interpolate() {
            entity = p;
            seen.push((p.position[0] * 1000.0).round() / 1000.0);
        }
        assert_eq!(seen, [0.1, 0.2, 0.3]);
        assert!(!h.active());
        assert_eq!(entity.position[0], 0.3);
    }

    /// adjustInterpolationTargetFromDeltas: a move the entity makes by itself between
    /// steps carries the target along where the entity fits there, and stays out
    /// where it doesn't.
    #[test]
    fn the_entitys_own_move_carries_the_target_where_it_fits() {
        for (fits, target, second) in [(true, 3.5, 2.5), (false, 3.0, 2.0)] {
            let mut h = SteppedInterpolation::new(3);
            h.interpolate_to(at(0.0), Some(Path::Linear([3.0, 0.0, 0.0])), None);
            let first = h.interpolate().unwrap();
            assert!((first.position[0] - 1.0).abs() < 1e-6);
            h.follow(at(1.5), |_| fits);
            assert!((h.heading(at(1.5)).position[0] - target).abs() < 1e-6);
            let next = h.interpolate().unwrap();
            assert!((next.position[0] - second).abs() < 1e-6, "{fits}: {next:?}");
        }
    }

    fn walk(h: &mut SteppedInterpolation) -> Vec<f64> {
        std::iter::from_fn(|| h.interpolate())
            .map(|p| (p.position[0] * 1000.0).round() / 1000.0)
            .collect()
    }

    /// `remainingTicks = interpolationSteps`: the last packet shows in 3 ticks
    /// however many steps wait, each taking its share of the weight.
    #[test]
    fn steps_that_pile_up_end_with_the_last_packet() {
        let mut h = SteppedInterpolation::new(3);
        for k in 1..=4 {
            h.interpolate_to(at(0.0), Some(Path::Linear([f64::from(k), 0.0, 0.0])), None);
        }
        assert_eq!(walk(&mut h), [1.333, 2.667, 4.0]);
        assert!(!h.active());
    }

    /// A player's packet shows in 3 ticks though its type updates every 2.
    #[test]
    fn a_player_takes_three_steps_over_its_two_tick_interval() {
        let mut h = SteppedInterpolation::with_steps(3, 2);
        h.interpolate_to(at(0.0), Some(Path::Linear([3.0, 0.0, 0.0])), None);
        assert_eq!(walk(&mut h), [1.0, 2.0, 3.0]);
    }

    /// `startImmediately` drops the steps still waiting and walks the path from
    /// where the entity is; without it the path queues behind them.
    #[test]
    fn a_path_that_starts_immediately_drops_the_waiting_steps() {
        for (start_immediately, expected) in [(false, [6.0, 9.0, 0.0]), (true, [2.0, 1.0, 0.0])] {
            let mut h = SteppedInterpolation::new(3);
            h.interpolate_to(at(0.0), Some(Path::Linear([9.0, 0.0, 0.0])), None);
            let first = h.interpolate().unwrap();
            assert!((first.position[0] - 3.0).abs() < 1e-6);
            let path = Path::Stepped(vec![([0.0; 3], 1)], start_immediately);
            h.interpolate_to(first, Some(path), None);
            assert_eq!(walk(&mut h), expected, "{start_immediately}");
        }
    }

    #[test]
    fn no_update_interval_snaps() {
        let mut h = SteppedInterpolation::new(0);
        let start = h.interpolate_to(
            at(0.0),
            Some(Path::Linear([2.0, 0.0, 0.0])),
            Some((90.0, 0.0)),
        );
        assert_eq!(
            start,
            Start::Snap(PosRot {
                position: [2.0, 0.0, 0.0],
                yaw: 90.0,
                pitch: 0.0
            })
        );
    }
}
