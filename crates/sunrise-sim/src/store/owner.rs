use super::level_lifetime::LevelInstance;
use super::occupant::ServerOccupant;
use crate::fast_hash::FxHashMap;
use mod_api::EntityId;

/// An exact hit: the occupant and id, and the level instance that held them when it was minted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OwnerHit {
    pub at: ServerOccupant,
    pub id: EntityId,
    pub level: LevelInstance,
}

/// The two lookups an owner needs from the server's actor resolver.
pub trait OwnerLookup {
    fn still_holds(&self, hit: OwnerHit) -> bool;
    fn mint_by_uuid(&self, level: LevelInstance, uuid: u128) -> Option<OwnerHit>;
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

    /// The cached hit when it is from `level` and still holds, else a re-mint by UUID; a miss clears the cache.
    pub fn resolve(&mut self, lookup: &impl OwnerLookup, level: LevelInstance) -> Option<OwnerHit> {
        if let Some(hit) = self.cached
            && hit.level == level
            && lookup.still_holds(hit)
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

/// What a server-wide wire id names: the exact level instance holding it and its occupant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DirectoryEntry {
    pub level: LevelInstance,
    pub occupant: ServerOccupant,
}

/// A dragon part's own wire id: it resolves to the dragon's exact occupant and the part index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PartAlias {
    pub level: LevelInstance,
    pub dragon: EntityId,
    pub dragon_occupant: ServerOccupant,
    pub part: u8,
}

/// What one wire id resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServerTarget {
    Entity(DirectoryEntry),
    Part(PartAlias),
}

/// Why a server directory insert was refused; a refusal leaves the directory untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerClash {
    Id(DirectoryEntry),
    Part(PartAlias),
    Uuid(ServerOccupant),
    /// The alias names a dragon row that is not present with that level and occupant.
    DragonAbsent,
}

/// The server-wide wire-id lookup: one id space across levels, each id bound to its exact level instance.
#[derive(Clone, Debug, Default)]
pub struct ServerDirectory {
    by_id: FxHashMap<EntityId, DirectoryEntry>,
    parts: FxHashMap<EntityId, PartAlias>,
    by_uuid: FxHashMap<(LevelInstance, u128), ServerOccupant>,
}

impl ServerDirectory {
    pub fn entry(&self, id: EntityId) -> Option<DirectoryEntry> {
        self.by_id.get(&id).copied()
    }

    pub fn part(&self, id: EntityId) -> Option<PartAlias> {
        self.parts.get(&id).copied()
    }

    /// What `id` names now, in whichever level holds it.
    pub fn resolve(&self, id: EntityId) -> Option<ServerTarget> {
        if let Some(&entry) = self.by_id.get(&id) {
            return Some(ServerTarget::Entity(entry));
        }
        self.parts.get(&id).map(|&alias| ServerTarget::Part(alias))
    }

    /// What `id` names only while it is held by `level`: a closed or reopened instance misses.
    pub fn resolve_in(&self, level: LevelInstance, id: EntityId) -> Option<ServerTarget> {
        self.resolve(id).filter(|target| match target {
            ServerTarget::Entity(entry) => entry.level == level,
            ServerTarget::Part(alias) => alias.level == level,
        })
    }

    pub fn by_uuid(&self, level: LevelInstance, uuid: u128) -> Option<ServerOccupant> {
        self.by_uuid.get(&(level, uuid)).copied()
    }

    /// Entity rows only; part aliases are counted by `part_len`.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn part_len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty() && self.parts.is_empty()
    }

    /// Inserts the id row and the level's UUID row or neither: a clash leaves the directory untouched.
    pub fn insert(&mut self, level: LevelInstance, row: DirectoryRow) -> Result<(), ServerClash> {
        if let Some(&held) = self.by_id.get(&row.id) {
            return Err(ServerClash::Id(held));
        }
        if let Some(&held) = self.parts.get(&row.id) {
            return Err(ServerClash::Part(held));
        }
        if let Some(&held) = self.by_uuid.get(&(level, row.uuid)) {
            return Err(ServerClash::Uuid(held));
        }
        self.by_id.insert(
            row.id,
            DirectoryEntry {
                level,
                occupant: row.at,
            },
        );
        self.by_uuid.insert((level, row.uuid), row.at);
        Ok(())
    }

    /// Binds a part's wire id to a dragon row that must already be present under the same level and occupant.
    pub fn insert_part(&mut self, part_id: EntityId, alias: PartAlias) -> Result<(), ServerClash> {
        if let Some(&held) = self.by_id.get(&part_id) {
            return Err(ServerClash::Id(held));
        }
        if let Some(&held) = self.parts.get(&part_id) {
            return Err(ServerClash::Part(held));
        }
        let dragon = DirectoryEntry {
            level: alias.level,
            occupant: alias.dragon_occupant,
        };
        if self.by_id.get(&alias.dragon) != Some(&dragon) {
            return Err(ServerClash::DragonAbsent);
        }
        self.parts.insert(part_id, alias);
        Ok(())
    }

    /// Removes the rows only if all still name `level` and `row.at` and no part alias names the row.
    pub fn remove_exact(&mut self, level: LevelInstance, row: DirectoryRow) -> bool {
        let entry = DirectoryEntry {
            level,
            occupant: row.at,
        };
        let holds = self.by_id.get(&row.id) == Some(&entry)
            && self.by_uuid.get(&(level, row.uuid)) == Some(&row.at)
            && !self.parts.values().any(|alias| alias.dragon == row.id);
        if holds {
            self.by_id.remove(&row.id);
            self.by_uuid.remove(&(level, row.uuid));
        }
        holds
    }

    /// Removes the alias only if `part_id` still names exactly `alias`.
    pub fn remove_part_exact(&mut self, part_id: EntityId, alias: PartAlias) -> bool {
        let holds = self.parts.get(&part_id) == Some(&alias);
        if holds {
            self.parts.remove(&part_id);
        }
        holds
    }

    /// Re-inserts a row a retirement removed; refuses when anything holds either key now.
    pub fn restore(&mut self, level: LevelInstance, row: DirectoryRow) -> Result<(), ServerClash> {
        self.insert(level, row)
    }

    /// Drops every row, alias and UUID of a closed level instance and returns how many ids went.
    pub fn retire_level(&mut self, level: LevelInstance) -> usize {
        let before = self.by_id.len() + self.parts.len();
        self.by_id.retain(|_, entry| entry.level != level);
        self.parts.retain(|_, alias| alias.level != level);
        self.by_uuid.retain(|&(held, _), _| held != level);
        before - self.by_id.len() - self.parts.len()
    }

    pub fn rows(&self) -> impl Iterator<Item = (EntityId, DirectoryEntry)> + '_ {
        self.by_id.iter().map(|(&id, &entry)| (id, entry))
    }
}
