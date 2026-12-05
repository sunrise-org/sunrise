use mod_api::{EntityId, ReplicaSerial};
use sunrise_sim::{fast_hash::FxHashMap, store::key::EntityKey};

/// An exact client replica: one wire id held by one replica, never a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplicaId {
    pub wire: EntityId,
    pub serial: ReplicaSerial,
}

/// The open view a registry is bound to: the own level or one of the viewed levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ViewRole {
    Active,
    Viewed(u8),
}

/// A set of view roles; the own level and up to 31 viewed ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RoleSet(u32);

impl RoleSet {
    pub const EMPTY: Self = Self(0);

    const fn bit(role: ViewRole) -> u32 {
        match role {
            ViewRole::Active => 1,
            ViewRole::Viewed(slot) => {
                assert!(slot < 31);
                1 << (slot as u32 + 1)
            }
        }
    }

    pub const fn of(roles: &[ViewRole]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < roles.len() {
            bits |= Self::bit(roles[i]);
            i += 1;
        }
        Self(bits)
    }

    pub const fn contains(self, role: ViewRole) -> bool {
        self.0 & Self::bit(role) != 0
    }

    pub const fn with(self, role: ViewRole) -> Self {
        Self(self.0 | Self::bit(role))
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The one tagged transition both sides derive scope from: retirement here, resend scope on the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewTransition {
    Swap { a: ViewRole, b: ViewRole },
    Reset,
    ReplaceSingle(ViewRole),
}

impl ViewTransition {
    /// The roles whose registries retire and rebuild; `open` bounds a `Reset`, and any other open view is kept.
    pub const fn rebuilt_roles(self, open: RoleSet) -> RoleSet {
        match self {
            Self::Swap { a, b } => RoleSet::of(&[a, b]).intersect(open),
            Self::Reset => open,
            Self::ReplaceSingle(role) => RoleSet::of(&[role]).intersect(open),
        }
    }

    pub const fn retires(self, role: ViewRole, open: RoleSet) -> bool {
        self.rebuilt_roles(open).contains(role)
    }
}

/// The session counter of replica serials; it outlives every registry.
#[derive(Clone, Copy, Debug)]
pub struct ReplicaSerials {
    next: Option<ReplicaSerial>,
}

impl Default for ReplicaSerials {
    fn default() -> Self {
        Self {
            next: Some(ReplicaSerial::FIRST),
        }
    }
}

impl ReplicaSerials {
    /// The next serial; panics only after `u64::MAX` replicas in one session.
    pub fn mint(&mut self) -> ReplicaSerial {
        let serial = self
            .next
            .expect("a session mints fewer than u64::MAX replicas");
        self.next = serial.next();
        serial
    }
}

/// The identity half of one view role's replica registry: wire id to exact replica.
#[derive(Debug)]
pub struct ReplicaRegistry {
    role: ViewRole,
    by_wire: FxHashMap<EntityId, (EntityKey, ReplicaSerial)>,
    local: Option<(EntityKey, ReplicaSerial)>,
}

impl ReplicaRegistry {
    pub fn new(role: ViewRole) -> Self {
        Self {
            role,
            by_wire: FxHashMap::default(),
            local: None,
        }
    }

    pub const fn role(&self) -> ViewRole {
        self.role
    }

    /// The exact handle of whatever replica holds `wire` now.
    pub fn mint_by_wire(&self, wire: EntityId) -> Option<ReplicaId> {
        let &(_, serial) = self.by_wire.get(&wire)?;
        Some(ReplicaId { wire, serial })
    }

    /// The storage key only while the same replica still holds the wire id.
    pub fn resolve_exact(&self, replica: ReplicaId) -> Option<EntityKey> {
        match self.by_wire.get(&replica.wire) {
            Some(&(key, serial)) if serial == replica.serial => Some(key),
            _ => None,
        }
    }

    /// `AddEntity`: binds a new replica under a new serial and returns the one it retired, if any.
    pub fn attach(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        let serial = serials.mint();
        let retired = self
            .by_wire
            .insert(wire, (key, serial))
            .map(|(_, old)| ReplicaId { wire, serial: old });
        (ReplicaId { wire, serial }, retired)
    }

    /// Retires the replica holding `wire`, if any.
    pub fn detach(&mut self, wire: EntityId) -> Option<ReplicaId> {
        let (_, serial) = self.by_wire.remove(&wire)?;
        Some(ReplicaId { wire, serial })
    }

    /// Respawn: the previous local replica retires and the new one mints a new serial.
    pub fn respawn_local(
        &mut self,
        serials: &mut ReplicaSerials,
        wire: EntityId,
        key: EntityKey,
    ) -> (ReplicaId, Option<ReplicaId>) {
        let (fresh, retired) = self.attach(serials, wire, key);
        self.local = Some((key, fresh.serial));
        (fresh, retired)
    }

    pub fn local(&self) -> Option<(EntityKey, ReplicaSerial)> {
        self.local
    }

    /// Retires every replica of this registry; the registry stays bound to its role.
    pub fn retire_all(&mut self) {
        self.by_wire.clear();
        self.local = None;
    }

    /// Retires everything when this registry's role is rebuilt by `transition`; any other registry is untouched.
    pub fn apply(&mut self, transition: ViewTransition, open: RoleSet) -> bool {
        let retires = transition.retires(self.role, open);
        if retires {
            self.retire_all();
        }
        retires
    }

    pub fn len(&self) -> usize {
        self.by_wire.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_wire.is_empty()
    }
}
