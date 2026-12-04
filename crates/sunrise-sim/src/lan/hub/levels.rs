//! The hub's per-level rows: one per level it has met, addressed by `HubLevelId`, never swapped.

use super::{LevelSync, Waiters};
use crate::chunk::LevelShape;
use crate::lan::entity::{Entities, EntityState};

/// A level's row in the hub, stable while the hub lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HubLevelId(u32);

/// What the hub keeps per level: what it last told that level's players and what it tracks there.
#[expect(dead_code, reason = "the hub does not register or read these rows yet")]
pub struct HubLevel {
    pub key: sunrise_core::level_key::LevelKey,
    dimension_type: i32,
    shape: LevelShape,
    sync: LevelSync,
    clock: Option<(String, i64, f32)>,
    entities: Entities,
    held: Waiters,
    joined: (u64, Vec<EntityState>),
    fresh_joined: Vec<EntityState>,
}
