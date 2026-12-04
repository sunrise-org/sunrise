//! The Rust side of tools/test_stepped_interpolation_parity.py: replays the
//! harness's events (VanillaSteppedInterpolationOracle's input format) on
//! `SteppedInterpolation` and writes the entity after each one.
use std::fmt::Write as _;
use sunrise_world::stepped_interpolation::{Path, PosRot, Start, SteppedInterpolation};

// Shulker.setPos centres the non-passenger on its block, including when
// snapTo reapplies the position after recording the raw packet pose as old.
fn shulker_position([x, y, z]: [f64; 3]) -> [f64; 3] {
    [x.floor() + 0.5, (y + 0.5).floor(), z.floor() + 0.5]
}

pub fn main() {
    let args: Vec<String> = crate::args().collect();
    let input = std::fs::read_to_string(&args[1]).expect("input");
    let mut out = String::new();
    let mut handler = SteppedInterpolation::new(0);
    let mut entity = PosRot::default();
    // A shulker's `createInterpolationHandler` is `NO_OP`: its moves fall
    // through `moveOrInterpolateTo` to `setRot`, and only a packet snap is a
    // `snapTo`.
    let mut shulker = false;
    // `Entity.xo/yo/zo` and `yRotO/xRotO`: set by `setOldPosAndRot` each tick,
    // and by `snapTo`.
    let mut previous = PosRot::default();
    for line in input.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| f[i].parse::<f64>().expect("number");
        let what = match f[0] {
            "case" => {
                shulker = f.get(7).is_some_and(|kind| *kind == "shulker");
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
                            // A handler with no steps calls snapTo: setYRot and
                            // setXRot, no turn taken off.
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
            "sync" => {
                // `handleEntityPositionSync`'s `entity.snapTo`: setPosRaw,
                // setYRot, setXRot and setOldPosAndRot keep the packet's
                // angles; an interpolation it had running is not cancelled.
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
                // adjustInterpolationTargetFromDeltas: the entity's own move and
                // turn since the handler last placed it carry the target.
                handler.follow(entity, |_| true);
                match handler.interpolate() {
                    Some(at) => {
                        entity.position = at.position;
                        entity.set_rot(at.yaw, at.pitch);
                        "t"
                    }
                    None => "n",
                }
            }
            other => panic!("unknown event {other}"),
        };
        let p = entity.position;
        let o = previous.position;
        writeln!(
            out,
            "{what} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x}",
            p[0].to_bits(),
            p[1].to_bits(),
            p[2].to_bits(),
            entity.yaw.to_bits(),
            entity.pitch.to_bits(),
            o[0].to_bits(),
            o[1].to_bits(),
            o[2].to_bits(),
            previous.yaw.to_bits(),
            previous.pitch.to_bits()
        )
        .expect("write");
    }
    std::fs::write(&args[2], out).expect("output");
}
