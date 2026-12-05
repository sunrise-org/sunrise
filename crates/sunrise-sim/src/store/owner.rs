use super::occupant::ServerOccupant;
use crate::fast_hash::FxHashMap;
use mod_api::EntityId;
use sunrise_core::LevelKey;

/// An exact hit: the occupant and the id incarnation that held it when it was minted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OwnerHit {
    pub at: ServerOccupant,
    pub id: EntityId,
}

/// The two lookups an owner needs from the server's actor resolver.
pub trait OwnerLookup {
    fn still_holds(&self, level: LevelKey, hit: OwnerHit) -> bool;
    fn mint_by_uuid(&self, level: LevelKey, uuid: u128) -> Option<OwnerHit>;
}

/// Vanilla `EntityReference`: a UUID plus a cached exact hit, for entity and player owners alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityOwner {
    uuid: u128,
    cached: Option<OwnerHit>,
}

impl EntityOwner {
    pub const fn new(uuid: u128) -> Self {
        Self { uuid, cached: None }
    }

    pub const fn uuid(&self) -> u128 {
        self.uuid
    }

    pub const fn cached(&self) -> Option<OwnerHit> {
        self.cached
    }

    /// The cached hit when it still holds, else a re-mint by UUID; a miss clears the cache.
    pub fn resolve(&mut self, lookup: &impl OwnerLookup, level: LevelKey) -> Option<OwnerHit> {
        if let Some(hit) = self.cached
            && lookup.still_holds(level, hit)
        {
            return Some(hit);
        }
        self.cached = lookup.mint_by_uuid(level, self.uuid);
        self.cached
    }
}

/// One live directory row: an entity's wire id and UUID, and the exact occupant that holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DirectoryRow {
    pub id: EntityId,
    pub uuid: u128,
    pub at: ServerOccupant,
}

/// Which existing row an insert would have clashed with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectoryClash {
    Id(ServerOccupant),
    Uuid(ServerOccupant),
}

/// One level's UUID and wire-id lookups; the journal owns removal of a spawn's rows on abort.
#[derive(Clone, Debug, Default)]
pub struct EntityDirectory {
    by_id: FxHashMap<EntityId, ServerOccupant>,
    by_uuid: FxHashMap<u128, ServerOccupant>,
}

impl EntityDirectory {
    pub fn by_id(&self, id: EntityId) -> Option<ServerOccupant> {
        self.by_id.get(&id).copied()
    }

    pub fn by_uuid(&self, uuid: u128) -> Option<ServerOccupant> {
        self.by_uuid.get(&uuid).copied()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// Inserts both rows or neither: a clash leaves the directory untouched.
    pub fn insert(&mut self, row: DirectoryRow) -> Result<(), DirectoryClash> {
        if let Some(&held) = self.by_id.get(&row.id) {
            return Err(DirectoryClash::Id(held));
        }
        if let Some(&held) = self.by_uuid.get(&row.uuid) {
            return Err(DirectoryClash::Uuid(held));
        }
        self.by_id.insert(row.id, row.at);
        self.by_uuid.insert(row.uuid, row.at);
        Ok(())
    }

    /// Removes the rows only if both still name `row.at`, so a rollback never drops a successor's row.
    pub fn remove_exact(&mut self, row: DirectoryRow) -> bool {
        let holds = self.by_id.get(&row.id) == Some(&row.at)
            && self.by_uuid.get(&row.uuid) == Some(&row.at);
        if holds {
            self.by_id.remove(&row.id);
            self.by_uuid.remove(&row.uuid);
        }
        holds
    }

    /// Re-inserts a row a retirement removed; refuses when anything holds either key now.
    pub fn restore(&mut self, row: DirectoryRow) -> Result<(), DirectoryClash> {
        self.insert(row)
    }

    pub fn rows(&self) -> impl Iterator<Item = (EntityId, ServerOccupant)> + '_ {
        self.by_id.iter().map(|(&id, &at)| (id, at))
    }
}
