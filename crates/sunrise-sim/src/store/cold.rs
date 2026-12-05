use std::fmt;

use mod_api::EntityId;
use sunrise_core::{
    java_hash_set::JavaHashSet,
    nbt::{JavaString, Tag},
    random::EntityRandom,
};

use super::codec::RetainedBranch;

pub type CustomName = Tag;

pub fn fresh_entity_random() -> EntityRandom {
    EntityRandom::own(sunrise_level::random_source::entity())
}

pub struct ColdBase {
    pub tags: JavaHashSet<JavaString>,
    pub custom_name: Option<Box<CustomName>>,
    pub unknown_nbt: Vec<(String, Tag)>,
    pub retained: Vec<RetainedBranch<EntityId>>,
    pub random: EntityRandom,
}

impl Default for ColdBase {
    fn default() -> Self {
        Self::new()
    }
}

impl ColdBase {
    pub fn new() -> Self {
        Self::with_random(fresh_entity_random())
    }

    pub fn with_random(random: EntityRandom) -> Self {
        Self {
            tags: JavaHashSet::default(),
            custom_name: None,
            unknown_nbt: Vec::new(),
            retained: Vec::new(),
            random,
        }
    }

    pub fn custom_name(&self) -> Option<&CustomName> {
        self.custom_name.as_deref()
    }

    pub fn set_custom_name_raw(
        &mut self,
        name: Option<Box<CustomName>>,
    ) -> Option<Box<CustomName>> {
        std::mem::replace(&mut self.custom_name, name)
    }

    pub fn clear_unknown_nbt(&mut self) {
        self.unknown_nbt.clear();
    }
}

impl fmt::Debug for ColdBase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColdBase")
            .field("tags", &self.tags)
            .field("custom_name", &self.custom_name)
            .field("unknown_nbt_len", &self.unknown_nbt.len())
            .field("retained_len", &self.retained.len())
            .field("random", &self.random)
            .finish()
    }
}
