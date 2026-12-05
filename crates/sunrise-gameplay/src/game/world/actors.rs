use mod_api::{EntityId, PlayerRecord};
use sunrise_sim::{
    lan::{PlayerKey, player_record::PlayerBody},
    store::{level_lifetime::LevelInstance, occupant::ServerOccupant},
};

/// An exact server actor: it resolves only while the same incarnation still holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActorRef {
    Entity(EntityId),
    Player(PlayerBody),
    Part { dragon: EntityId, part: u8 },
}

/// Where an exact actor lives now, bound to the exact opened level storage instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Located {
    pub level: LevelInstance,
    pub at: ServerOccupant,
    pub part: Option<u8>,
}

/// Why a handle no longer names anything: vanilla's removed `Entity` object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActorResolveError {
    UnknownWire,
    Removed,
    Replaced,
    BodyReplaced,
    RecordExpired,
    LevelClosed,
}

/// The server's minting and exact-resolution seam; a wire id or UUID is looked up only at ingress.
pub trait Actors {
    /// The exact handle of whatever holds `id` now: directory, then part table, then player bodies.
    fn mint_by_wire(&self, id: EntityId) -> Option<ActorRef>;

    /// The exact handle of the entity or player body in `level` with this UUID.
    fn mint_by_uuid(&self, level: LevelInstance, uuid: u128) -> Option<ActorRef>;

    /// `Err` for a removed entity (tentative included), a body with another guard, or a closed level.
    fn resolve_exact(&self, actor: ActorRef) -> Result<Located, ActorResolveError>;

    /// The live key of an exact record; `Err(RecordExpired)` once that slot generation is gone.
    fn resolve_player_record(&self, record: PlayerRecord) -> Result<PlayerKey, ActorResolveError>;

    /// The record's current body, with its current guard.
    fn mint_player_body(&self, key: PlayerKey) -> Option<PlayerBody>;
}
