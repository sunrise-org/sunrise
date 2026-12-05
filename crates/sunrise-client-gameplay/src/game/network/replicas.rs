use mod_api::{EntityId, ReplicaSerial};
use std::fmt;
use sunrise_sim::{
    fast_hash::FxHashMap,
    lan::view_transition::{InvalidTransition, RoleBinding, ViewEpoch, ViewRole, ViewTransition},
    store::key::EntityKey,
};

/// An exact client replica: one wire id held by one replica, never a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplicaId {
    pub wire: EntityId,
    pub serial: ReplicaSerial,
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

/// Why a registry refused a transition; a refusal leaves the registry untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionRefused {
    Invalid(InvalidTransition),
    /// The incoming binding of this registry's role is not later than the one it holds.
    Stale {
        role: ViewRole,
        held: ViewEpoch,
        incoming: ViewEpoch,
    },
}

impl fmt::Display for TransitionRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(invalid) => fmt::Display::fmt(invalid, f),
            Self::Stale {
                role,
                held,
                incoming,
            } => write!(
                f,
                "view role {role:?} holds epoch {} and cannot rebind to epoch {}",
                held.get(),
                incoming.get()
            ),
        }
    }
}

impl std::error::Error for TransitionRefused {}

/// The identity half of one view role's replica registry: wire id to exact replica.
#[derive(Debug)]
pub struct ReplicaRegistry {
    binding: RoleBinding,
    by_wire: FxHashMap<EntityId, (EntityKey, ReplicaSerial)>,
    local: Option<(EntityKey, ReplicaSerial)>,
}

impl ReplicaRegistry {
    pub fn new(binding: RoleBinding) -> Self {
        Self {
            binding,
            by_wire: FxHashMap::default(),
            local: None,
        }
    }

    pub const fn binding(&self) -> RoleBinding {
        self.binding
    }

    pub const fn role(&self) -> ViewRole {
        self.binding.role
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

    /// Retires and rebinds when `transition` rebuilds this registry's role; any other registry is untouched.
    pub fn apply(&mut self, transition: &ViewTransition) -> Result<bool, TransitionRefused> {
        transition.validate().map_err(TransitionRefused::Invalid)?;
        if !transition.retires(self.binding.role) {
            return Ok(false);
        }
        if let Some(incoming) = transition.binding_for(self.binding.role) {
            if incoming.epoch <= self.binding.epoch {
                return Err(TransitionRefused::Stale {
                    role: self.binding.role,
                    held: self.binding.epoch,
                    incoming: incoming.epoch,
                });
            }
            self.binding = incoming;
        }
        self.retire_all();
        Ok(true)
    }

    pub fn len(&self) -> usize {
        self.by_wire.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_wire.is_empty()
    }
}
