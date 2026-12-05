use super::actors::ActorRef;
use std::{collections::VecDeque, marker::PhantomData};
use sunrise_core::{
    LevelKey,
    geometry::Vec3,
    java_hash_set::JavaHashSet,
    nbt::{Compound, JavaString},
};
use sunrise_gameplay::teleport_transition::{Pose, Transition, absolute_pitch};

/// Why an actor asked to change level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::game) enum TransferCause {
    Portal,
    Command,
    Mod,
    End,
    Respawn,
}

/// A request raised inside a turn; it stages and admits nothing until the outer boundary drains it.
#[derive(Clone, Copy)]
pub(in crate::game) struct TransferIntent {
    pub(in crate::game) root: ActorRef,
    pub(in crate::game) to: LevelKey,
    pub(in crate::game) at: Transition,
    pub(in crate::game) cause: TransferCause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::game) enum TransferVetoResult {
    Allow,
    Vetoed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::game) enum TransferRefusal {
    StaleRoot,
    Vetoed,
    Canceled,
    UuidOccupied,
    NotCreatable,
    TransitRefused,
}

/// Scopes the owner of a turn still has open; a transfer drains only when both are zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::game) struct OpenScopes {
    pub(in crate::game) actor_scopes: u32,
    pub(in crate::game) edits: u32,
}

impl OpenScopes {
    pub(in crate::game) const fn is_closed(self) -> bool {
        self.actor_scopes == 0 && self.edits == 0
    }
}

/// Proof that every veto has fired; it holds no `Host`, so admission and commit cannot call back.
pub(in crate::game) struct AdmissionScope<'a> {
    _callback_free: PhantomData<&'a mut ()>,
}

impl AdmissionScope<'_> {
    fn open() -> Self {
        Self {
            _callback_free: PhantomData,
        }
    }
}

/// A passenger's offset and angle delta from its vehicle, as `Entity.calculatePassengerTransition` keeps them.
#[derive(Clone, Copy)]
pub(in crate::game) struct RelativePose {
    offset: Vec3,
    rotation: [f32; 2],
}

impl RelativePose {
    pub(in crate::game) fn capture(
        _scope: &AdmissionScope<'_>,
        vehicle: Pose,
        passenger: Pose,
    ) -> Self {
        Self {
            offset: Vec3::new(
                passenger.position.x - vehicle.position.x,
                passenger.position.y - vehicle.position.y,
                passenger.position.z - vehicle.position.z,
            ),
            rotation: [
                passenger.rotation[0] - vehicle.rotation[0],
                passenger.rotation[1] - vehicle.rotation[1],
            ],
        }
    }

    /// The passenger's pose once its vehicle stands at `vehicle`; the pitch is clamped on its own.
    pub(in crate::game) fn place(self, vehicle: Pose) -> Pose {
        let pitch = vehicle.rotation[1] + self.rotation[1];
        Pose {
            position: Vec3::new(
                vehicle.position.x + self.offset.x,
                vehicle.position.y + self.offset.y,
                vehicle.position.z + self.offset.z,
            ),
            rotation: [
                vehicle.rotation[0] + self.rotation[0],
                absolute_pitch(pitch).unwrap_or(vehicle.rotation[1]),
            ],
        }
    }
}

/// Vanilla `Entity.restoreFrom` on the tag set: the source's traversal order loaded into a fresh 16-bucket set, never a clone.
pub(in crate::game) fn rebuild_tags_for_restore_from(
    src: &JavaHashSet<JavaString>,
) -> JavaHashSet<JavaString> {
    let mut fresh = JavaHashSet::default();
    fresh.extend(src.iter().cloned());
    fresh
}

/// One entity's `saveWithoutId` payload and rebuilt tag set, taken only from the post-veto state.
pub(in crate::game) struct TransferredState {
    saved: Compound,
    tags: JavaHashSet<JavaString>,
}

impl TransferredState {
    pub(in crate::game) fn capture(
        _scope: &AdmissionScope<'_>,
        saved: Compound,
        source_tags: &JavaHashSet<JavaString>,
    ) -> Self {
        Self {
            saved,
            tags: rebuild_tags_for_restore_from(source_tags),
        }
    }

    pub(in crate::game) fn saved(&self) -> &Compound {
        &self.saved
    }

    pub(in crate::game) fn tags(&self) -> &JavaHashSet<JavaString> {
        &self.tags
    }

    pub(in crate::game) fn into_parts(self) -> (Compound, JavaHashSet<JavaString>) {
        (self.saved, self.tags)
    }
}

pub(in crate::game) enum NodeKind<T> {
    Entity,
    Player { transit: T },
}

pub(in crate::game) struct PlanNode<T> {
    pub(in crate::game) actor: ActorRef,
    pub(in crate::game) parent: Option<u16>,
    pub(in crate::game) seat: u16,
    pub(in crate::game) transition: Transition,
    pub(in crate::game) kind: NodeKind<T>,
}

/// A pre-order walk of one riding tree (node 0 is the root), staged with no effects and no captured state.
pub(in crate::game) struct TransferPlan<P, T> {
    pub(in crate::game) from: P,
    pub(in crate::game) to: P,
    pub(in crate::game) nodes: Vec<PlanNode<T>>,
    pub(in crate::game) excluded: Vec<(u16, TransferRefusal)>,
}

impl<P, T> TransferPlan<P, T> {
    pub(in crate::game) fn new(from: P, to: P, nodes: Vec<PlanNode<T>>) -> Self {
        Self {
            from,
            to,
            nodes,
            excluded: Vec::new(),
        }
    }

    /// A node stays in the plan only while neither it nor an ancestor is excluded.
    pub(in crate::game) fn is_included(&self, node: u16) -> bool {
        let mut cur = Some(node);
        while let Some(i) = cur {
            if self.excluded.iter().any(|&(n, _)| n == i) {
                return false;
            }
            cur = self.nodes.get(usize::from(i)).and_then(|n| n.parent);
        }
        true
    }

    /// Excludes `node` with its subtree; a node already outside the plan keeps its first reason.
    pub(in crate::game) fn exclude(&mut self, node: u16, why: TransferRefusal) {
        if self.is_included(node) {
            self.excluded.push((node, why));
        }
    }

    /// The refusal of the root, which refuses the whole plan.
    pub(in crate::game) fn root_refusal(&self) -> Option<TransferRefusal> {
        self.excluded
            .iter()
            .find(|&&(n, _)| n == 0)
            .map(|&(_, why)| why)
    }

    pub(in crate::game) fn included(&self) -> impl Iterator<Item = (u16, &PlanNode<T>)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (i as u16, node))
            .filter(|&(i, _)| self.is_included(i))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum TransferOutcome {
    Dropped {
        root: ActorRef,
    },
    Refused {
        root: ActorRef,
        why: TransferRefusal,
    },
    Completed {
        root: ActorRef,
    },
}

/// The five steps of one transfer; the boundary calls them in this order and never from inside a scope.
pub(in crate::game) trait TransferSteps {
    type Pin;
    type Transit;
    type Admission;
    type Committed;

    fn open_scopes(&self) -> OpenScopes;

    /// Resolves the root exactly and walks its tree; `None` drops a stale root. No effects, no captured state.
    fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan<Self::Pin, Self::Transit>>;

    /// Fires every veto with no borrows; a refused descendant is excluded in `plan`, a refused root returns `Vetoed`.
    fn veto(
        &mut self,
        plan: &mut TransferPlan<Self::Pin, Self::Transit>,
        boundary: &mut TransferBoundary,
    ) -> TransferVetoResult;

    /// Revalidates, captures post-veto state, reserves and constructs; after `Ok` nothing can refuse.
    fn admit(
        &mut self,
        scope: &AdmissionScope<'_>,
        plan: &mut TransferPlan<Self::Pin, Self::Transit>,
    ) -> Result<Self::Admission, TransferRefusal>;

    fn commit(
        &mut self,
        scope: &AdmissionScope<'_>,
        plan: TransferPlan<Self::Pin, Self::Transit>,
        admission: Self::Admission,
    ) -> Self::Committed;

    /// Transit packets, notices and departures; intents it raises wait for the next drain.
    fn publish(&mut self, committed: Self::Committed, boundary: &mut TransferBoundary);

    /// A refused or dropped plan: the source stays untouched and the pins and reservations release.
    fn release(&mut self, plan: TransferPlan<Self::Pin, Self::Transit>, why: TransferRefusal);
}

/// The outermost turn's queue of transfer intents.
#[derive(Default)]
pub(in crate::game) struct TransferBoundary {
    pending: VecDeque<TransferIntent>,
}

impl TransferBoundary {
    /// Appends an intent; a pending intent for the same root is replaced in place, as the last teleport of a tick wins.
    pub(in crate::game) fn raise(&mut self, intent: TransferIntent) {
        match self.pending.iter_mut().find(|p| p.root == intent.root) {
            Some(slot) => *slot = intent,
            None => self.pending.push_back(intent),
        }
    }

    pub(in crate::game) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(in crate::game) fn len(&self) -> usize {
        self.pending.len()
    }

    /// Drains every intent, including those raised by vetoes and publication, once no scope is open.
    pub(in crate::game) fn drain_at_outer_boundary<S: TransferSteps>(
        &mut self,
        steps: &mut S,
    ) -> Vec<TransferOutcome> {
        assert!(
            steps.open_scopes().is_closed(),
            "transfers drain only with no ActorScope or Edit open"
        );
        let mut outcomes = Vec::new();
        while let Some(intent) = self.pending.pop_front() {
            outcomes.push(self.drain_one(intent, steps));
        }
        outcomes
    }

    fn drain_one<S: TransferSteps>(
        &mut self,
        intent: TransferIntent,
        steps: &mut S,
    ) -> TransferOutcome {
        let root = intent.root;
        let Some(mut plan) = steps.stage(&intent) else {
            return TransferOutcome::Dropped { root };
        };
        if steps.veto(&mut plan, self) == TransferVetoResult::Vetoed {
            steps.release(plan, TransferRefusal::Vetoed);
            return TransferOutcome::Refused {
                root,
                why: TransferRefusal::Vetoed,
            };
        }
        let committed = {
            let scope = AdmissionScope::open();
            let admission = match steps.admit(&scope, &mut plan) {
                Ok(admission) => admission,
                Err(why) => {
                    steps.release(plan, why);
                    return TransferOutcome::Refused { root, why };
                }
            };
            steps.commit(&scope, plan, admission)
        };
        steps.publish(committed, self);
        TransferOutcome::Completed { root }
    }
}
