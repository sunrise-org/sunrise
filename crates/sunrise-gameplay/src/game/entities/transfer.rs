use super::actors::ActorRef;
use mod_api::EntityId;
use std::{
    collections::{HashSet, VecDeque},
    marker::PhantomData,
};
use sunrise_core::{
    geometry::{Aabb, Vec3},
    java_hash_set::JavaHashSet,
    nbt::{Compound, JavaString, Tag},
};
use sunrise_gameplay::teleport_transition::{Pose, Transition, absolute_pitch};
use sunrise_sim::{
    lan::player_record::PlayerBody,
    store::{
        base::{EntityBase, RemovalReason},
        cold::ColdBase,
        entity_store::{EntityStore, FamilyBody, PlayerSyncedBody},
        level_lifetime::{LevelLifetime, LevelLives, LevelPin},
        occupant::ServerOccupant,
        owner::{DirectoryEntry, ServerDirectory, ServerTarget},
        riding::{RideRules, RidingGraph},
        riding_authority::Side,
    },
};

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

/// Prepared player transit parameters evaluated before the callback-free admission pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct PlayerTransit {
    pub(in crate::game) dest_body: PlayerBody,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) can_admit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum NodeKind {
    Entity,
    Player { transit: PlayerTransit },
}

/// Staged exact occupant and riding-edge witness for one node in a transfer tree.
pub(in crate::game) struct PlanNode {
    pub(in crate::game) actor: ActorRef,
    pub(in crate::game) occupant: ServerOccupant,
    pub(in crate::game) parent: Option<u16>,
    pub(in crate::game) expected_seat: Option<(ServerOccupant, u16)>,
    pub(in crate::game) transition: Transition,
    pub(in crate::game) kind: NodeKind,
}

/// A pre-order walk of one riding tree (node 0 is the root), staged with exact seat witnesses and pins.
pub(in crate::game) struct TransferPlan {
    pub(in crate::game) from: LevelPin,
    pub(in crate::game) to: LevelPin,
    pub(in crate::game) nodes: Vec<PlanNode>,
    pub(in crate::game) excluded: Vec<(u16, TransferRefusal)>,
}

fn live_pose_of(source: &EntityStore<ServerOccupant>, occupant: ServerOccupant) -> Option<Pose> {
    match occupant {
        ServerOccupant::Entity(key) => {
            let base = source.base(key).filter(|b| !b.is_removed())?;
            Some(Pose {
                position: base.position(),
                rotation: [base.yaw, base.pitch],
            })
        }
        ServerOccupant::Player(body) => {
            let player = source.player_body(body)?;
            Some(Pose {
                position: player.position(),
                rotation: [player.yaw(), player.pitch()],
            })
        }
    }
}

impl TransferPlan {
    pub(in crate::game) fn new(from: LevelPin, to: LevelPin, nodes: Vec<PlanNode>) -> Self {
        Self {
            from,
            to,
            nodes,
            excluded: Vec::new(),
        }
    }

    /// Stages a live riding tree from `source` in pre-order with exact occupant and parent-seat witnesses.
    pub(in crate::game) fn stage_tree<F>(
        from: LevelPin,
        to: LevelPin,
        source: &EntityStore<ServerOccupant>,
        root_actor: ActorRef,
        root_occupant: ServerOccupant,
        root_transition: Transition,
        mut player_transit: F,
    ) -> Option<Self>
    where
        F: FnMut(PlayerBody) -> Option<PlayerTransit>,
    {
        let root_pose = live_pose_of(source, root_occupant)?;
        let root_kind = match root_occupant {
            ServerOccupant::Entity(_) => NodeKind::Entity,
            ServerOccupant::Player(body) => NodeKind::Player {
                transit: player_transit(body)?,
            },
        };
        let root_seat = source
            .riding()
            .vehicle_of(root_occupant)
            .zip(source.riding().seat_of(root_occupant));
        let mut nodes = vec![PlanNode {
            actor: root_actor,
            occupant: root_occupant,
            parent: None,
            expected_seat: root_seat,
            transition: root_transition,
            kind: root_kind,
        }];
        let mut stack: Vec<(u16, ServerOccupant, Pose, Transition)> =
            vec![(0, root_occupant, root_pose, root_transition)];
        while let Some((parent_idx, parent_occ, parent_pose, parent_tr)) = stack.pop() {
            let passengers = source.riding().passengers_of(parent_occ);
            let mut children = Vec::with_capacity(passengers.len());
            for (seat, &child_occ) in passengers.iter().enumerate() {
                let child_pose = live_pose_of(source, child_occ)?;
                let (child_actor, child_kind) = match child_occ {
                    ServerOccupant::Entity(key) => {
                        let base = source.base(key).filter(|b| !b.is_removed())?;
                        (ActorRef::Entity(base.id), NodeKind::Entity)
                    }
                    ServerOccupant::Player(body) => (
                        ActorRef::Player(body),
                        NodeKind::Player {
                            transit: player_transit(body)?,
                        },
                    ),
                };
                let child_tr = parent_tr.for_passenger(parent_pose, child_pose);
                let child_idx = u16::try_from(nodes.len()).ok()?;
                nodes.push(PlanNode {
                    actor: child_actor,
                    occupant: child_occ,
                    parent: Some(parent_idx),
                    expected_seat: Some((parent_occ, seat as u16)),
                    transition: child_tr,
                    kind: child_kind,
                });
                children.push((child_idx, child_occ, child_pose, child_tr));
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        Some(Self::new(from, to, nodes))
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

    pub(in crate::game) fn included(&self) -> impl Iterator<Item = (u16, &PlanNode)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (i as u16, node))
            .filter(|&(i, _)| self.is_included(i))
    }
}

pub(in crate::game) struct PreparedEntityBody {
    pub(in crate::game) base: EntityBase,
    pub(in crate::game) cold: ColdBase,
    pub(in crate::game) bounds: Aabb,
    pub(in crate::game) body: FamilyBody,
    pub(in crate::game) ticking: bool,
}

pub(in crate::game) struct PreparedPlayerBody {
    pub(in crate::game) source_body: PlayerBody,
    pub(in crate::game) dest_body: PlayerBody,
    pub(in crate::game) body: PlayerSyncedBody,
}

pub(in crate::game) enum PreparedNodeBody {
    Entity(PreparedEntityBody),
    Player(PreparedPlayerBody),
}

/// One revalidated node ready for infallible commit, carrying its post-veto capture and prepared body.
pub(in crate::game) struct AdmittedNode {
    pub(in crate::game) plan_index: u16,
    pub(in crate::game) actor: ActorRef,
    pub(in crate::game) source_occupant: ServerOccupant,
    pub(in crate::game) parent: Option<u16>,
    pub(in crate::game) seat: u16,
    pub(in crate::game) relative_pose: Option<RelativePose>,
    pub(in crate::game) dest_pose: Pose,
    pub(in crate::game) state: TransferredState,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) dest_id: Option<EntityId>,
    pub(in crate::game) prepared: PreparedNodeBody,
}

/// Owned post-veto admission holding exact level pins, captures and prepared bodies; consumed by `commit`.
pub(in crate::game) struct AdmittedTransfer {
    from: LevelPin,
    to: LevelPin,
    nodes: Vec<AdmittedNode>,
    excluded: Vec<(u16, TransferRefusal)>,
}

impl AdmittedTransfer {
    #[allow(clippy::wrong_self_convention)]
    pub(in crate::game) fn from_pin(&self) -> &LevelPin {
        &self.from
    }

    pub(in crate::game) fn to_pin(&self) -> &LevelPin {
        &self.to
    }

    pub(in crate::game) fn nodes(&self) -> &[AdmittedNode] {
        &self.nodes
    }

    pub(in crate::game) fn excluded(&self) -> &[(u16, TransferRefusal)] {
        &self.excluded
    }
}

/// One committed node transferred from `source_occupant` to `dest_occupant`.
pub(in crate::game) struct CommittedNode {
    pub(in crate::game) plan_index: u16,
    pub(in crate::game) source_actor: ActorRef,
    pub(in crate::game) source_occupant: ServerOccupant,
    pub(in crate::game) dest_occupant: ServerOccupant,
    pub(in crate::game) dest_id: Option<EntityId>,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) relative_pose: Option<RelativePose>,
    pub(in crate::game) dest_pose: Pose,
    pub(in crate::game) state: TransferredState,
}

/// Result of an infallible transfer commit; keeps both level pins alive until `publish` releases them.
pub(in crate::game) struct CommittedTransfer {
    from_pin: LevelPin,
    to_pin: LevelPin,
    nodes: Vec<CommittedNode>,
    excluded: Vec<(u16, TransferRefusal)>,
}

impl CommittedTransfer {
    #[allow(clippy::wrong_self_convention)]
    pub(in crate::game) fn from_pin(&self) -> &LevelPin {
        &self.from_pin
    }

    pub(in crate::game) fn to_pin(&self) -> &LevelPin {
        &self.to_pin
    }

    pub(in crate::game) fn from(&self) -> LevelLifetime {
        self.from_pin.lifetime()
    }

    pub(in crate::game) fn to(&self) -> LevelLifetime {
        self.to_pin.lifetime()
    }

    pub(in crate::game) fn nodes(&self) -> &[CommittedNode] {
        &self.nodes
    }

    pub(in crate::game) fn excluded(&self) -> &[(u16, TransferRefusal)] {
        &self.excluded
    }

    /// Drops both level pins explicitly after publication completes and returns the committed records.
    pub(in crate::game) fn release_pins(self) -> (Vec<CommittedNode>, Vec<(u16, TransferRefusal)>) {
        drop(self.from_pin);
        drop(self.to_pin);
        (self.nodes, self.excluded)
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

/// Concrete callback-free operand over only source/dest stores, shared directory and level lives.
pub(in crate::game) struct TransferCommitOperand<'a> {
    pub(in crate::game) source: &'a mut EntityStore<ServerOccupant>,
    pub(in crate::game) dest: &'a mut EntityStore<ServerOccupant>,
    pub(in crate::game) directory: &'a mut ServerDirectory,
    pub(in crate::game) lives: &'a LevelLives,
    next_entity_id: &'a mut u32,
}

impl<'a> TransferCommitOperand<'a> {
    pub(in crate::game) fn new(
        source: &'a mut EntityStore<ServerOccupant>,
        dest: &'a mut EntityStore<ServerOccupant>,
        directory: &'a mut ServerDirectory,
        lives: &'a LevelLives,
        next_entity_id: &'a mut u32,
    ) -> Self {
        Self {
            source,
            dest,
            directory,
            lives,
            next_entity_id,
        }
    }

    fn alloc_entity_id(&mut self, reserved: &HashSet<EntityId>) -> EntityId {
        loop {
            let raw = (*self.next_entity_id).max(1);
            *self.next_entity_id = raw.wrapping_add(1).max(1);
            if let Some(id) = EntityId::new(raw)
                && self.directory.resolve(id).is_none()
                && !reserved.contains(&id)
            {
                return id;
            }
        }
    }
}

struct TransferReattachRules;

impl RideRules<ServerOccupant> for TransferReattachRules {
    fn side(&self) -> Side {
        Side::Server
    }

    fn is_player(&self, o: ServerOccupant) -> bool {
        o.player().is_some()
    }

    fn same_level(&self, _rider: ServerOccupant, _vehicle: ServerOccupant) -> bool {
        true
    }

    fn accepts_passengers(&self, _vehicle: ServerOccupant) -> bool {
        true
    }

    fn can_ride(&self, _rider: ServerOccupant, _vehicle: ServerOccupant) -> bool {
        true
    }

    fn can_add_passenger(
        &self,
        _graph: &RidingGraph<ServerOccupant>,
        _vehicle: ServerOccupant,
        _rider: ServerOccupant,
    ) -> bool {
        true
    }
}

/// Revalidates every staged node and seat edge, captures post-veto state, and prepares destination bodies.
pub(in crate::game) fn admit(
    operand: &mut TransferCommitOperand<'_>,
    scope: &AdmissionScope<'_>,
    mut plan: TransferPlan,
) -> Result<AdmittedTransfer, (TransferPlan, TransferRefusal)> {
    let from_lt = plan.from.lifetime();
    let to_lt = plan.to.lifetime();
    if from_lt != operand.source.lifetime()
        || to_lt != operand.dest.lifetime()
        || from_lt.instance == to_lt.instance
        || operand.lives.lifetime(from_lt.instance) != Some(from_lt)
        || operand.lives.lifetime(to_lt.instance) != Some(to_lt)
    {
        return Err((plan, TransferRefusal::LevelRetired));
    }
    if plan.nodes.is_empty() {
        return Err((plan, TransferRefusal::StaleRoot));
    }
    if let Some(why) = plan.root_refusal() {
        return Err((plan, why));
    }

    let node_count = plan.nodes.len();
    let mut reserved_uuids: HashSet<u128> = HashSet::new();
    let mut reserved_ids: HashSet<EntityId> = HashSet::new();
    let mut source_poses: Vec<Option<Pose>> = vec![None; node_count];
    let mut dest_poses: Vec<Option<Pose>> = vec![None; node_count];
    let mut admitted: Vec<AdmittedNode> = Vec::with_capacity(node_count);

    for index in 0..node_count {
        let plan_index = index as u16;
        if !plan.is_included(plan_index) {
            continue;
        }
        let (actor, occupant, parent, expected_seat, transition, kind) = {
            let node = &plan.nodes[index];
            (
                node.actor,
                node.occupant,
                node.parent,
                node.expected_seat,
                node.transition,
                node.kind,
            )
        };
        let actual_edge = operand
            .source
            .riding()
            .vehicle_of(occupant)
            .zip(operand.source.riding().seat_of(occupant));
        if actual_edge != expected_seat {
            if plan_index == 0 {
                return Err((plan, TransferRefusal::Canceled));
            }
            plan.exclude(plan_index, TransferRefusal::Canceled);
            continue;
        }
        let seat = expected_seat.map_or(0, |(_, s)| s);

        match kind {
            NodeKind::Entity => {
                let (ServerOccupant::Entity(key), ActorRef::Entity(expected_id)) =
                    (occupant, actor)
                else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                let Some(src_base) = operand
                    .source
                    .base(key)
                    .filter(|b| !b.is_removed() && b.id == expected_id)
                    .copied()
                else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                let expected_entry = ServerTarget::Entity(DirectoryEntry {
                    level: from_lt.instance,
                    occupant,
                });
                if operand.directory.resolve_in(from_lt.instance, expected_id)
                    != Some(expected_entry)
                {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                }
                let uuid = src_base.uuid_u128();
                if operand.directory.by_uuid(to_lt.instance, uuid).is_some()
                    || reserved_uuids.contains(&uuid)
                {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::UuidOccupied));
                    }
                    plan.exclude(plan_index, TransferRefusal::UuidOccupied);
                    continue;
                }
                let Some(src_cold) = operand.source.cold(key) else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                let Some(src_bounds) = operand.source.bounds(key) else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                let Some(src_body) = operand.source.body(key) else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                let src_pose = Pose {
                    position: src_base.position(),
                    rotation: [src_base.yaw, src_base.pitch],
                };
                let (relative_pose, dest_pose) = match parent {
                    Some(parent_idx) => {
                        let parent_src = source_poses[usize::from(parent_idx)]
                            .expect("admitted parent precedes passenger");
                        let parent_dst = dest_poses[usize::from(parent_idx)]
                            .expect("admitted parent precedes passenger");
                        let rel = RelativePose::capture(scope, parent_src, src_pose);
                        (Some(rel), rel.place(parent_dst))
                    }
                    None => (
                        None,
                        Pose {
                            position: transition.position_for(src_pose.position),
                            rotation: transition
                                .rotation_for(src_pose.rotation)
                                .unwrap_or(src_pose.rotation),
                        },
                    ),
                };
                let mut saved = Compound::new();
                saved.insert(JavaString::from("Air"), Tag::Int(src_base.synced().air));
                if let Some(health) = src_body.health() {
                    saved.insert(JavaString::from("Health"), Tag::Float(health.to_bits()));
                }
                let state = TransferredState::capture(scope, saved, src_cold.tags());
                let mut dest_cold = ColdBase::with_tags(state.tags().clone());
                dest_cold.custom_name = src_cold.custom_name.clone();
                dest_cold.unknown_nbt = src_cold.unknown_nbt.clone();
                let delta = src_pose.position.vector_to(dest_pose.position);
                let dest_bounds = Aabb::new(
                    src_bounds.min_position().add_vector(delta),
                    src_bounds.max_position().add_vector(delta),
                );
                let dest_body = src_body.clone();
                let ticking = operand.source.view().is_ticking(occupant);
                let dest_id = operand.alloc_entity_id(&reserved_ids);
                let mut dest_base = EntityBase::new(
                    dest_id,
                    src_base.kind,
                    src_base.uuid,
                    dest_pose.position,
                    src_base.synced().air,
                );
                dest_base.velocity = transition.velocity_for(src_base.velocity);
                dest_base.yaw = dest_pose.rotation[0];
                dest_base.pitch = dest_pose.rotation[1];
                dest_base.fall_distance = src_base.fall_distance;
                dest_base.fire_ticks = src_base.fire_ticks;
                dest_base.portal_cooldown = src_base.portal_cooldown;
                dest_base.tick_count = src_base.tick_count;
                dest_base.flags = src_base.flags;

                reserved_uuids.insert(uuid);
                reserved_ids.insert(dest_id);
                source_poses[index] = Some(src_pose);
                dest_poses[index] = Some(dest_pose);
                admitted.push(AdmittedNode {
                    plan_index,
                    actor,
                    source_occupant: occupant,
                    parent,
                    seat,
                    relative_pose,
                    dest_pose,
                    state,
                    uuid,
                    dest_id: Some(dest_id),
                    prepared: PreparedNodeBody::Entity(PreparedEntityBody {
                        base: dest_base,
                        cold: dest_cold,
                        bounds: dest_bounds,
                        body: dest_body,
                        ticking,
                    }),
                });
            }
            NodeKind::Player { transit } => {
                let (ServerOccupant::Player(source_body), ActorRef::Player(actor_body)) =
                    (occupant, actor)
                else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                if actor_body != source_body {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                }
                let Some(src_player) = operand.source.player_body(source_body) else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
                };
                if !transit.can_admit {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::TransitRefused));
                    }
                    plan.exclude(plan_index, TransferRefusal::TransitRefused);
                    continue;
                }
                if operand
                    .directory
                    .by_uuid(to_lt.instance, transit.uuid)
                    .is_some()
                    || reserved_uuids.contains(&transit.uuid)
                {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::UuidOccupied));
                    }
                    plan.exclude(plan_index, TransferRefusal::UuidOccupied);
                    continue;
                }
                let src_pose = Pose {
                    position: src_player.position(),
                    rotation: [src_player.yaw(), src_player.pitch()],
                };
                let (relative_pose, dest_pose) = match parent {
                    Some(parent_idx) => {
                        let parent_src = source_poses[usize::from(parent_idx)]
                            .expect("admitted parent precedes passenger");
                        let parent_dst = dest_poses[usize::from(parent_idx)]
                            .expect("admitted parent precedes passenger");
                        let rel = RelativePose::capture(scope, parent_src, src_pose);
                        (Some(rel), rel.place(parent_dst))
                    }
                    None => (
                        None,
                        Pose {
                            position: transition.position_for(src_pose.position),
                            rotation: transition
                                .rotation_for(src_pose.rotation)
                                .unwrap_or(src_pose.rotation),
                        },
                    ),
                };
                let mut saved = Compound::new();
                saved.insert(
                    JavaString::from("Air"),
                    Tag::Int(src_player.synced_base().air),
                );
                saved.insert(
                    JavaString::from("Health"),
                    Tag::Float(src_player.health().to_bits()),
                );
                saved.insert(JavaString::from("Score"), Tag::Int(src_player.score()));
                let state = TransferredState::capture(scope, saved, src_player.cold().tags());
                let mut dest_cold = ColdBase::with_tags(state.tags().clone());
                dest_cold.custom_name = src_player.cold().custom_name.clone();
                dest_cold.unknown_nbt = src_player.cold().unknown_nbt.clone();
                let dest_player =
                    PlayerSyncedBody::with_health_and_cold(src_player.health(), dest_cold)
                        .with_pose(
                            dest_pose.position,
                            dest_pose.rotation[0],
                            dest_pose.rotation[1],
                        );

                reserved_uuids.insert(transit.uuid);
                source_poses[index] = Some(src_pose);
                dest_poses[index] = Some(dest_pose);
                admitted.push(AdmittedNode {
                    plan_index,
                    actor,
                    source_occupant: occupant,
                    parent,
                    seat,
                    relative_pose,
                    dest_pose,
                    state,
                    uuid: transit.uuid,
                    dest_id: None,
                    prepared: PreparedNodeBody::Player(PreparedPlayerBody {
                        source_body,
                        dest_body: transit.dest_body,
                        body: dest_player,
                    }),
                });
            }
        }
    }

    Ok(AdmittedTransfer {
        from: plan.from,
        to: plan.to,
        nodes: admitted,
        excluded: plan.excluded,
    })
}

/// Applies real source removals, destination spawns and riding-graph re-attachment inside pinned server edits.
pub(in crate::game) fn commit(
    operand: &mut TransferCommitOperand<'_>,
    _scope: &AdmissionScope<'_>,
    admitted: AdmittedTransfer,
) -> CommittedTransfer {
    let AdmittedTransfer {
        from: from_pin,
        to: to_pin,
        nodes,
        excluded,
    } = admitted;

    {
        let mut src_edit = operand
            .source
            .edit_server(operand.directory, from_pin.clone());
        for node in nodes.iter().rev() {
            src_edit.eject_passengers(node.source_occupant);
            match node.source_occupant {
                ServerOccupant::Entity(key) => {
                    src_edit.remove(key, RemovalReason::ChangedDimension);
                }
                ServerOccupant::Player(body) => {
                    src_edit.stop_riding(ServerOccupant::Player(body));
                    src_edit.unregister_player_body(body);
                }
            }
        }
        src_edit.commit().expect("source transfer edit commits");
    }

    let mut committed_nodes = Vec::with_capacity(nodes.len());
    let mut dest_by_plan: Vec<Option<ServerOccupant>> = Vec::new();
    {
        let mut dst_edit = operand.dest.edit_server(operand.directory, to_pin.clone());
        for node in nodes {
            let dest_occupant = match node.prepared {
                PreparedNodeBody::Entity(prepared) => {
                    let new_key = dst_edit
                        .spawn_with_body(
                            prepared.base,
                            prepared.cold,
                            prepared.bounds,
                            prepared.body,
                            prepared.ticking,
                        )
                        .expect("admitted entity reservation cannot clash");
                    ServerOccupant::Entity(new_key)
                }
                PreparedNodeBody::Player(prepared) => {
                    dst_edit.register_player_body(prepared.dest_body, prepared.body);
                    ServerOccupant::Player(prepared.dest_body)
                }
            };
            let idx = usize::from(node.plan_index);
            if dest_by_plan.len() <= idx {
                dest_by_plan.resize(idx + 1, None);
            }
            dest_by_plan[idx] = Some(dest_occupant);
            if let Some(parent_idx) = node.parent {
                let parent_dest = dest_by_plan[usize::from(parent_idx)]
                    .expect("admitted parent spawns before passenger");
                dst_edit
                    .start_riding(dest_occupant, parent_dest, true, &TransferReattachRules)
                    .expect("forced re-attachment of admitted tree cannot refuse");
            }
            committed_nodes.push(CommittedNode {
                plan_index: node.plan_index,
                source_actor: node.actor,
                source_occupant: node.source_occupant,
                dest_occupant,
                dest_id: node.dest_id,
                uuid: node.uuid,
                relative_pose: node.relative_pose,
                dest_pose: node.dest_pose,
                state: node.state,
            });
        }
        dst_edit
            .commit()
            .expect("destination transfer edit commits");
    }

    CommittedTransfer {
        from_pin,
        to_pin,
        nodes: committed_nodes,
        excluded,
    }
}

/// Executes admission and commit inside one callback-free scope with no intervening callbacks.
pub(in crate::game) fn admit_and_commit(
    operand: &mut TransferCommitOperand<'_>,
    plan: TransferPlan,
) -> Result<CommittedTransfer, (TransferPlan, TransferRefusal)> {
    let scope = AdmissionScope::open();
    let admitted = admit(operand, &scope, plan)?;
    Ok(commit(operand, &scope, admitted))
}

/// Outer turn host: stages, runs vetoes, lends a concrete callback-free commit operand, and publishes.
pub(in crate::game) trait TransferOuterSteps {
    fn open_scopes(&self) -> OpenScopes;

    /// Resolves the root exactly and pins both exact level lifetimes; `None` drops a stale root or retired level.
    fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan>;

    /// Fires every veto with no borrows; intents raised here wait for the next drain pass.
    fn veto(&mut self, plan: &mut TransferPlan, queue: &mut PublishQueue<'_>)
    -> TransferVetoResult;

    /// Lends the concrete callback-free commit operand over only source, dest, directory and lives.
    fn commit_operand(
        &mut self,
        from: LevelLifetime,
        to: LevelLifetime,
    ) -> Option<TransferCommitOperand<'_>>;

    /// Transit packets, notices and departures; pins stay held inside `CommittedTransfer` until dropped.
    fn publish(&mut self, committed: CommittedTransfer, queue: &mut PublishQueue<'_>);

    /// A refused plan: source stays untouched and pins release.
    fn release(&mut self, plan: TransferPlan, why: TransferRefusal);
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
        let result = match steps.commit_operand(from, to) {
            Some(mut operand) => admit_and_commit(&mut operand, plan),
            None => Err((plan, TransferRefusal::LevelRetired)),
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
