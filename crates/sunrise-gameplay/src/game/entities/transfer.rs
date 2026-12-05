use super::actors::ActorRef;
use std::{collections::VecDeque, marker::PhantomData};
use sunrise_core::{
    geometry::Vec3,
    java_hash_set::JavaHashSet,
    nbt::{Compound, JavaString},
};
use sunrise_gameplay::teleport_transition::{Pose, Transition, absolute_pitch};
use sunrise_sim::store::level_lifetime::{LevelLifetime, LevelPin};

/// Why an actor asked to change level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::game) enum TransferCause {
    Portal,
    Command,
    Mod,
    End,
    Respawn,
}

/// A request raised inside a turn targeting an exact destination storage lifetime.
#[derive(Clone, Copy)]
pub(in crate::game) struct TransferIntent {
    pub(in crate::game) root: ActorRef,
    pub(in crate::game) to: LevelLifetime,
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
    LevelRetired,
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

/// Proof that every veto has fired; it holds no callback host, so admission and commit cannot reenter.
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

/// Vanilla `Entity.restoreFrom` on the tag set: source traversal order loaded into a fresh 16-bucket set.
pub(in crate::game) fn rebuild_tags_for_restore_from(
    src: &JavaHashSet<JavaString>,
) -> JavaHashSet<JavaString> {
    let mut fresh = JavaHashSet::default();
    fresh.extend(src.iter().cloned());
    fresh
}

/// One entity's `saveWithoutId` payload and rebuilt tag set, taken only from post-veto state.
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

/// One revalidated node ready for infallible commit, carrying its post-veto capture and reservation.
pub(in crate::game) struct AdmittedNode<T, R> {
    pub(in crate::game) plan_index: u16,
    pub(in crate::game) actor: ActorRef,
    pub(in crate::game) parent: Option<u16>,
    pub(in crate::game) seat: u16,
    pub(in crate::game) transition: Transition,
    pub(in crate::game) relative_pose: Option<RelativePose>,
    pub(in crate::game) state: Option<TransferredState>,
    pub(in crate::game) reservation: R,
    pub(in crate::game) kind: NodeKind<T>,
}

/// Owned post-veto admission holding exact level pins, captures and reservations; consumed by `commit`.
pub(in crate::game) struct AdmittedTransfer<T, R> {
    from: LevelPin,
    to: LevelPin,
    nodes: Vec<AdmittedNode<T, R>>,
    excluded: Vec<(u16, TransferRefusal)>,
}

impl<T, R> AdmittedTransfer<T, R> {
    pub(in crate::game) fn new(
        _scope: &AdmissionScope<'_>,
        from: LevelPin,
        to: LevelPin,
        nodes: Vec<AdmittedNode<T, R>>,
        excluded: Vec<(u16, TransferRefusal)>,
    ) -> Self {
        Self {
            from,
            to,
            nodes,
            excluded,
        }
    }

    #[allow(clippy::wrong_self_convention)]
    pub(in crate::game) fn from_pin(&self) -> &LevelPin {
        &self.from
    }

    pub(in crate::game) fn to_pin(&self) -> &LevelPin {
        &self.to
    }

    pub(in crate::game) fn nodes(&self) -> &[AdmittedNode<T, R>] {
        &self.nodes
    }

    pub(in crate::game) fn excluded(&self) -> &[(u16, TransferRefusal)] {
        &self.excluded
    }

    #[allow(clippy::type_complexity)]
    pub(in crate::game) fn into_parts(
        self,
    ) -> (
        LevelPin,
        LevelPin,
        Vec<AdmittedNode<T, R>>,
        Vec<(u16, TransferRefusal)>,
    ) {
        (self.from, self.to, self.nodes, self.excluded)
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

/// Queue handle for intents raised during veto or publication; writes strictly to `next_drain`.
pub(in crate::game) struct PublishQueue<'a> {
    next_drain: &'a mut VecDeque<TransferIntent>,
}

impl PublishQueue<'_> {
    pub(in crate::game) fn raise(&mut self, intent: TransferIntent) {
        push_intent(self.next_drain, intent);
    }

    pub(in crate::game) fn len(&self) -> usize {
        self.next_drain.len()
    }

    pub(in crate::game) fn is_empty(&self) -> bool {
        self.next_drain.is_empty()
    }
}

/// Callback-free host over only the pinned source and destination edits; never implements veto or publish.
pub(in crate::game) trait TransferCommitHost {
    type Transit;
    type Reservation;
    type Committed;

    /// Revalidates exact pins, captures post-veto state, and reserves destination entries in `AdmittedTransfer`.
    #[allow(clippy::type_complexity)]
    fn admit(
        &mut self,
        scope: &AdmissionScope<'_>,
        plan: TransferPlan<LevelPin, Self::Transit>,
    ) -> Result<
        AdmittedTransfer<Self::Transit, Self::Reservation>,
        (TransferPlan<LevelPin, Self::Transit>, TransferRefusal),
    >;

    /// Consumes `AdmittedTransfer` by value; infallible and callback-free.
    fn commit(
        &mut self,
        scope: &AdmissionScope<'_>,
        admitted: AdmittedTransfer<Self::Transit, Self::Reservation>,
    ) -> Self::Committed;
}

/// Executes admission and commit inside one callback-free scope with no intervening callbacks.
#[allow(clippy::type_complexity)]
pub(in crate::game) fn admit_and_commit<H: TransferCommitHost>(
    host: &mut H,
    plan: TransferPlan<LevelPin, H::Transit>,
) -> Result<H::Committed, (TransferPlan<LevelPin, H::Transit>, TransferRefusal)> {
    let scope = AdmissionScope::open();
    let admitted = host.admit(&scope, plan)?;
    Ok(host.commit(&scope, admitted))
}

/// Outer turn host: stages, runs vetoes, lends a callback-free commit host, and publishes.
pub(in crate::game) trait TransferOuterSteps {
    type Transit;
    type Reservation;
    type Committed;
    type CommitHost<'h>: TransferCommitHost<
            Transit = Self::Transit,
            Reservation = Self::Reservation,
            Committed = Self::Committed,
        >
    where
        Self: 'h;

    fn open_scopes(&self) -> OpenScopes;

    /// Resolves the root exactly and pins both exact level lifetimes; `None` drops a stale root or retired level.
    fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan<LevelPin, Self::Transit>>;

    /// Fires every veto with no borrows; intents raised here wait for the next drain pass.
    fn veto(
        &mut self,
        plan: &mut TransferPlan<LevelPin, Self::Transit>,
        queue: &mut PublishQueue<'_>,
    ) -> TransferVetoResult;

    /// Lends a callback-free commit host holding only the pinned source and destination edits.
    fn commit_host(&mut self, from: LevelLifetime, to: LevelLifetime) -> Self::CommitHost<'_>;

    /// Transit packets, notices and departures; intents raised here go strictly to `next_drain`.
    fn publish(&mut self, committed: Self::Committed, queue: &mut PublishQueue<'_>);

    /// A refused plan: source stays untouched and pins release.
    fn release(&mut self, plan: TransferPlan<LevelPin, Self::Transit>, why: TransferRefusal);
}

fn push_intent(queue: &mut VecDeque<TransferIntent>, intent: TransferIntent) {
    match queue.iter_mut().find(|p| p.root == intent.root) {
        Some(slot) => *slot = intent,
        None => queue.push_back(intent),
    }
}

/// The outermost turn's split transfer queue: `current_drain` runs now, `next_drain` waits for the next pass.
#[derive(Default)]
pub(in crate::game) struct TransferBoundary {
    current_drain: VecDeque<TransferIntent>,
    next_drain: VecDeque<TransferIntent>,
}

impl TransferBoundary {
    /// Appends an intent for the current drain; a pending intent for the same root is replaced in place.
    pub(in crate::game) fn raise(&mut self, intent: TransferIntent) {
        push_intent(&mut self.current_drain, intent);
    }

    /// Appends an intent strictly for the next drain pass.
    pub(in crate::game) fn raise_for_next_drain(&mut self, intent: TransferIntent) {
        push_intent(&mut self.next_drain, intent);
    }

    pub(in crate::game) fn is_empty(&self) -> bool {
        self.current_drain.is_empty() && self.next_drain.is_empty()
    }

    pub(in crate::game) fn len(&self) -> usize {
        self.current_drain.len() + self.next_drain.len()
    }

    pub(in crate::game) fn current_len(&self) -> usize {
        self.current_drain.len()
    }

    pub(in crate::game) fn next_len(&self) -> usize {
        self.next_drain.len()
    }

    /// Drains only the pending batch once no scope is open; intents raised during veto or publish wait in `next_drain`.
    pub(in crate::game) fn drain_at_outer_boundary<S: TransferOuterSteps>(
        &mut self,
        steps: &mut S,
    ) -> Vec<TransferOutcome> {
        assert!(
            steps.open_scopes().is_closed(),
            "transfers drain only with no ActorScope or Edit open"
        );
        let mut active = std::mem::take(&mut self.next_drain);
        for intent in self.current_drain.drain(..) {
            push_intent(&mut active, intent);
        }
        let mut outcomes = Vec::new();
        while let Some(intent) = active.pop_front() {
            outcomes.push(self.drain_one(intent, steps));
        }
        outcomes
    }

    fn drain_one<S: TransferOuterSteps>(
        &mut self,
        intent: TransferIntent,
        steps: &mut S,
    ) -> TransferOutcome {
        let root = intent.root;
        let Some(mut plan) = steps.stage(&intent) else {
            return TransferOutcome::Dropped { root };
        };
        {
            let mut queue = PublishQueue {
                next_drain: &mut self.next_drain,
            };
            if steps.veto(&mut plan, &mut queue) == TransferVetoResult::Vetoed {
                steps.release(plan, TransferRefusal::Vetoed);
                return TransferOutcome::Refused {
                    root,
                    why: TransferRefusal::Vetoed,
                };
            }
        }
        let from = plan.from.lifetime();
        let to = plan.to.lifetime();
        let result = {
            let mut host = steps.commit_host(from, to);
            admit_and_commit(&mut host, plan)
        };
        let committed = match result {
            Ok(committed) => committed,
            Err((plan, why)) => {
                steps.release(plan, why);
                return TransferOutcome::Refused { root, why };
            }
        };
        let mut queue = PublishQueue {
            next_drain: &mut self.next_drain,
        };
        steps.publish(committed, &mut queue);
        TransferOutcome::Completed { root }
    }
}
