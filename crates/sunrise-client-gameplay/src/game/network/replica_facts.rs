use super::replicas::{ReplicaRegistry, ViewRole};
use mod_api::EntityTypeKey;
use sunrise_sim::{
    fast_hash::FxHashMap,
    store::{
        key::EntityKey,
        riding_authority::{BodyAvailability, ControlFacts, Membership, MoveFacts, TickFacts},
    },
};

/// Everything the resolvers ask of one replica, fed by packets so it exists before a motion body does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EndpointFact {
    pub kind: EntityTypeKey,
    pub is_player: bool,
    pub is_mob: bool,
    pub saddled: bool,
    pub no_ai: bool,
    pub dead_or_dying: bool,
    pub can_control_vehicle: bool,
    pub holding_carrot_on_a_stick: bool,
    pub holding_warped_fungus_on_a_stick: bool,
    pub wearing_body_armor: bool,
    pub on_still_timeout: bool,
    pub membership: Membership,
    pub body: BodyAvailability,
    pub removed: bool,
    pub frozen: bool,
}

impl EndpointFact {
    /// A listed, body-less, non-player replica of `kind` with every control fact off.
    pub const fn new(kind: EntityTypeKey) -> Self {
        Self {
            kind,
            is_player: false,
            is_mob: false,
            saddled: false,
            no_ai: false,
            dead_or_dying: false,
            can_control_vehicle: true,
            holding_carrot_on_a_stick: false,
            holding_warped_fungus_on_a_stick: false,
            wearing_body_armor: false,
            on_still_timeout: false,
            membership: Membership::Listed,
            body: BodyAvailability::Endpoint,
            removed: false,
            frozen: false,
        }
    }
}

/// The per-replica facts behind `ReplicaFacts`; the registry's identity half holds none of them.
pub trait ReplicaFactSource {
    /// `None` for a key no replica holds now.
    fn endpoint(&self, key: EntityKey) -> Option<EndpointFact>;
}

/// A packet-fed table of endpoint facts keyed by replica storage key.
#[derive(Default)]
pub struct EndpointFactTable {
    by_key: FxHashMap<EntityKey, EndpointFact>,
}

impl EndpointFactTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: EntityKey, fact: EndpointFact) -> Option<EndpointFact> {
        self.by_key.insert(key, fact)
    }

    pub fn remove(&mut self, key: EntityKey) -> Option<EndpointFact> {
        self.by_key.remove(&key)
    }

    pub fn get_mut(&mut self, key: EntityKey) -> Option<&mut EndpointFact> {
        self.by_key.get_mut(&key)
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

impl ReplicaFactSource for EndpointFactTable {
    fn endpoint(&self, key: EntityKey) -> Option<EndpointFact> {
        self.by_key.get(&key).copied()
    }
}

/// The client's facts over one view role's registry; every answer is for the one replica asked about.
pub struct ReplicaFacts<'a> {
    reg: &'a ReplicaRegistry,
    local: Option<EntityKey>,
    source: &'a dyn ReplicaFactSource,
}

impl<'a> ReplicaFacts<'a> {
    pub fn new(reg: &'a ReplicaRegistry, source: &'a dyn ReplicaFactSource) -> Self {
        Self {
            reg,
            local: reg.local().map(|(key, _)| key),
            source,
        }
    }

    fn fact(&self, o: EntityKey) -> Option<EndpointFact> {
        self.source.endpoint(o)
    }

    fn flag(&self, o: EntityKey, read: impl FnOnce(EndpointFact) -> bool) -> bool {
        self.fact(o).is_some_and(read)
    }
}

impl ControlFacts<EntityKey> for ReplicaFacts<'_> {
    fn kind(&self, o: EntityKey) -> EntityTypeKey {
        self.fact(o)
            .expect("kind is asked only about a replica the registry holds")
            .kind
    }

    fn is_player(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.is_player)
    }

    fn is_local_player(&self, o: EntityKey) -> bool {
        self.local == Some(o)
    }

    fn is_mob(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.is_mob)
    }

    fn saddled(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.saddled)
    }

    fn no_ai(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.no_ai)
    }

    fn can_control_vehicle(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.can_control_vehicle)
    }

    fn holding_carrot_on_a_stick(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.holding_carrot_on_a_stick)
    }

    fn holding_warped_fungus_on_a_stick(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.holding_warped_fungus_on_a_stick)
    }

    fn wearing_body_armor(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.wearing_body_armor)
    }

    fn on_still_timeout(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.on_still_timeout)
    }
}

impl MoveFacts<EntityKey> for ReplicaFacts<'_> {
    fn dead_or_dying(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.dead_or_dying)
    }
}

impl TickFacts<EntityKey> for ReplicaFacts<'_> {
    /// A viewed-level projection has no ticking set, so it never reports `Ticking`.
    fn membership(&self, o: EntityKey) -> Membership {
        match self.fact(o).map(|f| f.membership) {
            None => Membership::Gone,
            Some(Membership::Ticking) if matches!(self.reg.role(), ViewRole::Viewed(_)) => {
                Membership::Listed
            }
            Some(membership) => membership,
        }
    }

    fn body(&self, o: EntityKey) -> BodyAvailability {
        self.fact(o).map_or(BodyAvailability::Endpoint, |f| f.body)
    }

    fn removed(&self, o: EntityKey) -> bool {
        self.fact(o).is_none_or(|f| f.removed)
    }

    fn frozen(&self, o: EntityKey) -> bool {
        self.flag(o, |f| f.frozen)
    }
}
