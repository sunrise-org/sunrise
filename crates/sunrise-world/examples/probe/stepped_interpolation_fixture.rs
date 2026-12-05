//! The Rust side of tools/test_stepped_interpolation_parity.py: replays the
//! harness's events (VanillaSteppedInterpolationOracle's input format) on
//! `SteppedInterpolation` and writes the entity after each one.
use std::fmt::Write as _;
use sunrise_world::stepped_interpolation::{
    Path, PosRot, RemotePlayerMotion, Start, SteppedInterpolation, mob_motion,
};

// Shulker.setPos centres the non-passenger on its block.
fn shulker_position([x, y, z]: [f64; 3]) -> [f64; 3] {
    [x.floor() + 0.5, (y + 0.5).floor(), z.floor() + 0.5]
}

pub fn main() {
    let args: Vec<String> = crate::args().collect();
    let input = std::fs::read_to_string(&args[1]).expect("input");
    let mut out = String::new();
    let mut handler = SteppedInterpolation::new(0);
    let mut entity = PosRot::default();
    // A shulker's handler is `NO_OP`: its moves fall through to `setRot`.
    let mut shulker = false;
    let mut player = false;
    // `Entity.xo/yo/zo` and `yRotO/xRotO`.
    let mut previous = PosRot::default();
    // `Entity.deltaMovement` and another player's `lerpMotion` target.
    let mut velocity = [0.0f64; 3];
    let mut player_motion = RemotePlayerMotion::default();
    for line in input.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| f[i].parse::<f64>().expect("number");
        let what = match f[0] {
            "case" => {
                shulker = f.get(7).is_some_and(|kind| *kind == "shulker");
                player = f.get(7).is_some_and(|kind| *kind == "P");
                velocity = [0.0; 3];
                player_motion = RemotePlayerMotion::default();
                handler = SteppedInterpolation::new(f[1].parse().expect("steps"));
                entity = PosRot {
                    position: [num(2), num(3), num(4)],
                    yaw: f[5].parse().expect("yaw"),
                    pitch: f[6].parse().expect("pitch"),
                };
                if shulker {
                    entity.position = shulker_position(entity.position);
                }
                previous = PosRot::default();
                "c"
            }
            "move" => {
                let mut i = 2;
                let path = match f[1] {
                    "L" => {
                        i += 3;
                        Some(Path::Linear([num(2), num(3), num(4)]))
                    }
                    "S" => {
                        let n: usize = f[2].parse().expect("count");
                        i = 3;
                        let mut steps = Vec::new();
                        for _ in 0..n {
                            steps.push((
                                [num(i), num(i + 1), num(i + 2)],
                                f[i + 3].parse().expect("ticks"),
                            ));
                            i += 4;
                        }
                        Some(Path::Stepped(steps))
                    }
                    _ => None,
                };
                let rotation = (f[i] == "R").then(|| {
                    (
                        f[i + 1].parse().expect("yaw"),
                        f[i + 2].parse().expect("pitch"),
                    )
                });
                if shulker {
                    // moveOrInterpolateTo with NO_OP: setPos, then setRot.
                    if let Some(path) = &path {
                        entity.position = shulker_position(path.end());
                    }
                    if let Some((yaw, pitch)) = rotation {
                        entity.set_rot(yaw, pitch);
                    }
                    "s"
                } else {
                    match handler.interpolate_to(entity, path, rotation) {
                        Start::Snap(at) => {
                            // No steps: snapTo, no turn taken off.
                            entity.position = at.position;
                            entity.set_y_rot(at.yaw);
                            entity.set_x_rot(at.pitch);
                            previous = entity;
                            "s"
                        }
                        Start::Unchanged => "k",
                        Start::Interpolating => "i",
                    }
                }
            }
            "motion" => {
                // handleSetEntityMotion: Entity.lerpMotion.
                let v = [num(1), num(2), num(3)];
                if player {
                    // RemotePlayer.lerpMotion stores a target; the current motion stays.
                    player_motion.lerp_to(v);
                } else {
                    velocity = v;
                }
                "m"
            }
            "sync" => {
                // `handleEntityPositionSync`'s `snapTo`: the packet's angles, the interpolation keeps running.
                entity.position = [num(1), num(2), num(3)];
                entity.set_y_rot(f[4].parse().expect("yaw"));
                entity.set_x_rot(f[5].parse().expect("pitch"));
                previous = entity;
                if shulker {
                    entity.position = shulker_position(entity.position);
                }
                "y"
            }
            "tick" => {
                // commonTick: setOldPosAndRot, then the handler's step.
                previous = entity;
                let what = match handler.step(entity, |_| true) {
                    Some(at) => {
                        entity.position = at.position;
                        entity.set_rot(at.yaw, at.pitch);
                        handler.placed(entity);
                        "t"
                    }
                    None => "n",
                };
                // LivingEntity.aiStep's motion, after the tick's step.
                velocity = if player {
                    player_motion.step(velocity)
                } else {
                    mob_motion(velocity, handler.active())
                };
                what
            }
            other => panic!("unknown event {other}"),
        };
        let p = entity.position;
        let o = previous.position;
        writeln!(
            out,
            "{what} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x}",
            p[0].to_bits(),
            p[1].to_bits(),
            p[2].to_bits(),
            entity.yaw.to_bits(),
            entity.pitch.to_bits(),
            o[0].to_bits(),
            o[1].to_bits(),
            o[2].to_bits(),
            previous.yaw.to_bits(),
            previous.pitch.to_bits(),
            velocity[0].to_bits(),
            velocity[1].to_bits(),
            velocity[2].to_bits()
        )
        .expect("write");
    }
    std::fs::write(&args[2], out).expect("output");
}
