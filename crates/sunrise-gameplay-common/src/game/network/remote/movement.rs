use sunrise_world::stepped_interpolation::{Path, PosRot, Start, SteppedInterpolation};

/// The packet a living entity's move came in.
#[derive(Clone, Copy, PartialEq)]
pub enum MovePacket {
    /// `handleMoveEntity`: always interpolated.
    Move,
    /// `handleEntityPositionSync` for a ticking entity.
    PositionSync,
    /// `handleEntityPositionSync` for a non-ticking entity (`snapTo` unconditionally).
    PositionSyncSnap,
    /// `handleTeleportEntity` (`setValuesFromPositionPacket`).
    Teleport,
}

/// A teleport's change (`ClientboundTeleportEntityPacket.change`) and the `Relative` bits that
/// count its position and rotation from an entity's own.
#[derive(Clone, Copy, Debug)]
pub struct PositionChange {
    pub change: PosRot,
    pub relatives: i32,
}

impl PositionChange {
    /// `PositionMoveRotation.calculateAbsolute`'s position and rotation counted from `origin`.
    pub fn resolve(&self, origin: PosRot) -> PosRot {
        use sunrise_protocol::packets::play::relative;
        let from = |bit: i32, origin: f64, change: f64| {
            if self.relatives & bit != 0 {
                origin + change
            } else {
                change
            }
        };
        let turn = |bit: i32, origin: f32, change: f32| {
            if self.relatives & bit != 0 {
                origin + change
            } else {
                change
            }
        };
        let (o, c) = (origin.position, self.change.position);
        PosRot {
            position: [
                from(relative::X, o[0], c[0]),
                from(relative::Y, o[1], c[1]),
                from(relative::Z, o[2], c[2]),
            ],
            yaw: turn(relative::Y_ROT, origin.yaw, self.change.yaw),
            pitch: turn(relative::X_ROT, origin.pitch, self.change.pitch).clamp(-90.0, 90.0),
        }
    }
}

/// A move `packet` to `to` for a living entity at `entity` through its handler (`interpolateTo`): where a snap puts it, which leaves the handler running.
pub fn stepped_move(
    handler: &mut SteppedInterpolation,
    packet: MovePacket,
    entity: PosRot,
    to: [f64; 3],
    path: Option<Path>,
    rotation: Option<(f32, f32)>,
) -> Option<PosRot> {
    if packet.snaps(handler, entity, to) {
        let (yaw, pitch) = rotation.unwrap_or((entity.yaw, entity.pitch));
        return Some(PosRot {
            position: to,
            yaw,
            pitch,
        });
    }
    match handler.interpolate_to(entity, path, rotation) {
        Start::Snap(at) => Some(at),
        Start::Interpolating | Start::Unchanged => None,
    }
}

impl MovePacket {
    /// `tooBigToInterpolate`: over 64 blocks snaps, measured from the entity for a sync and from where it is headed for a teleport.
    pub fn snaps(self, handler: &SteppedInterpolation, entity: PosRot, to: [f64; 3]) -> bool {
        let from = match self {
            MovePacket::Move => return false,
            MovePacket::PositionSyncSnap => return true,
            MovePacket::PositionSync => entity.position,
            MovePacket::Teleport => handler.heading(entity).position,
        };
        let d = [0, 1, 2].map(|i| to[i] - from[i]);
        d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > 4096.0
    }
}
