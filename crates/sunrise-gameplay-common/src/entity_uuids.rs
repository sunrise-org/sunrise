//! Saved UUIDs by runtime ID.
use std::{collections::HashMap, ops::Deref};

#[derive(Default)]
pub struct EntityUuids {
    by_id: HashMap<u32, [i32; 4]>,
}

impl EntityUuids {
    pub fn insert(&mut self, id: u32, uuid: [i32; 4]) -> Option<[i32; 4]> {
        self.by_id.insert(id, uuid)
    }

    pub fn get_or_insert_with(&mut self, id: u32, make: impl FnOnce() -> [i32; 4]) -> [i32; 4] {
        *self.by_id.entry(id).or_insert_with(make)
    }

    pub fn remove(&mut self, id: &u32) -> Option<[i32; 4]> {
        self.by_id.remove(id)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&u32, &[i32; 4]) -> bool) {
        self.by_id.retain(|id, uuid| keep(id, uuid));
    }
}

impl Deref for EntityUuids {
    type Target = HashMap<u32, [i32; 4]>;

    fn deref(&self) -> &Self::Target {
        &self.by_id
    }
}
