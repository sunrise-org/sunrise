use super::id::{EntityId, Incarnation, PlayerRecord};
use crate::WorldEpoch;

/// An exact entity handle: the same incarnation of the same id in one world epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityRef {
    pub(crate) epoch: WorldEpoch,
    pub(crate) id: EntityId,
    pub(crate) inc: Incarnation,
}

impl EntityRef {
    /// Create a handle for the game, from a minted id and incarnation.
    #[doc(hidden)]
    pub fn new(epoch: WorldEpoch, id: EntityId, inc: Incarnation) -> Self {
        Self { epoch, id, inc }
    }

    /// The id as the Java `int` packets carry.
    pub fn wire_id(self) -> i32 {
        self.id.wire()
    }

    /// The open of the world the handle belongs to.
    pub fn epoch(self) -> WorldEpoch {
        self.epoch
    }

    /// The entity's id.
    pub fn id(self) -> EntityId {
        self.id
    }

    /// The incarnation holding the id when the handle was minted.
    pub fn incarnation(self) -> Incarnation {
        self.inc
    }
}

/// An exact player-record handle: it survives respawn and dimension change and expires at record removal.
#[derive(Clone, Copy, Debug)]
pub struct PlayerRef {
    pub(crate) epoch: WorldEpoch,
    pub(crate) record: PlayerRecord,
    pub(crate) uuid: u128,
}

impl PlayerRef {
    /// Create a handle for the game, from the record's key at a minting site.
    #[doc(hidden)]
    pub fn new(epoch: WorldEpoch, record: PlayerRecord, uuid: u128) -> Self {
        Self {
            epoch,
            record,
            uuid,
        }
    }

    /// The record this handle names.
    pub fn record(self) -> PlayerRecord {
        self.record
    }

    /// The record's immutable profile UUID, cached for reads.
    pub fn uuid(self) -> u128 {
        self.uuid
    }

    /// The open of the world the handle belongs to.
    pub fn epoch(self) -> WorldEpoch {
        self.epoch
    }
}

impl PartialEq for PlayerRef {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch && self.record == other.record
    }
}

impl Eq for PlayerRef {}

impl std::hash::Hash for PlayerRef {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.epoch.hash(state);
        self.record.hash(state);
    }
}

/// An exact player-body handle: one body of one record; a respawn makes it stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlayerBodyRef {
    pub(crate) player: PlayerRef,
    pub(crate) id: EntityId,
    pub(crate) inc: Incarnation,
}

impl PlayerBodyRef {
    /// Create a handle for the game, from the record's handle and its current body.
    #[doc(hidden)]
    pub const fn new(player: PlayerRef, id: EntityId, inc: Incarnation) -> Self {
        Self { player, id, inc }
    }

    /// The body as an exact entity handle.
    pub const fn entity(self) -> EntityRef {
        EntityRef {
            epoch: self.player.epoch,
            id: self.id,
            inc: self.inc,
        }
    }

    /// The record handle this body was minted from, returned without a lookup.
    pub const fn player(self) -> PlayerRef {
        self.player
    }

    /// The record this body was minted from; the record has no `entity()` alias.
    pub const fn record(self) -> PlayerRecord {
        self.player.record
    }

    /// The record's immutable profile UUID, cached at minting.
    pub const fn uuid(self) -> u128 {
        self.player.uuid
    }

    /// The open of the world the handle belongs to.
    pub const fn epoch(self) -> WorldEpoch {
        self.player.epoch
    }

    /// The body's entity id.
    pub const fn id(self) -> EntityId {
        self.id
    }

    /// The incarnation holding the id when the body was minted.
    pub const fn incarnation(self) -> Incarnation {
        self.inc
    }
}
