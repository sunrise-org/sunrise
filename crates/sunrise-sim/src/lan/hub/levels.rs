//! The hub's per-level rows: one per level it has met, addressed by `HubLevelId`, never swapped.

use super::{LevelSync, Waiters};
use crate::chunk::LevelShape;
use crate::lan::entity::{Entities, EntityState};

/// A level's row in the hub, stable while the hub lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HubLevelId(u32);

impl HubLevelId {
    pub(super) fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("hub level table overflow"))
    }

    pub(in crate::lan) fn index(self) -> usize {
        self.0 as usize
    }
}

/// What the hub keeps per level: what it last told that level's players and what it tracks there.
pub struct HubLevel {
    pub key: sunrise_core::level_key::LevelKey,
    pub(in crate::lan) dimension_type: i32,
    pub(in crate::lan) shape: LevelShape,
    pub(in crate::lan) sync: LevelSync,
    /// The `minecraft:world_clock` id this level follows when it is not the Overworld's.
    pub(in crate::lan) clock: Option<i32>,
    pub(in crate::lan) entities: Entities,
    pub(in crate::lan) held: Waiters,
    pub(in crate::lan) joined: (u64, Vec<EntityState>),
    pub(in crate::lan) fresh_joined: Vec<EntityState>,
}

impl HubLevel {
    pub(super) fn new(
        key: sunrise_core::level_key::LevelKey,
        dimension_type: i32,
        shape: LevelShape,
    ) -> Self {
        Self {
            key,
            dimension_type,
            shape,
            sync: LevelSync::default(),
            clock: None,
            entities: Entities::default(),
            held: Waiters::default(),
            joined: (0, Vec::new()),
            fresh_joined: Vec::new(),
        }
    }

    pub fn shape(&self) -> LevelShape {
        self.shape
    }

    pub fn dimension_type(&self) -> i32 {
        self.dimension_type
    }
}
