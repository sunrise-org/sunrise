use super::actors::ActorRef;
use mod_api::{__private::entity_types as vt, EntityId};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    marker::PhantomData,
};
use sunrise_core::{
    geometry::{Aabb, Vec3},
    java_hash_set::JavaHashSet,
    nbt::{Compound, JavaString, Tag},
};
use sunrise_gameplay::teleport_transition::{Pose, Transition, absolute_pitch};
use sunrise_sim::{
    lan::{PlayerKey, player_record::PlayerBody, track::ConnIncarnation},
    store::{
        base::{EntityBase, RemovalReason},
        cold::ColdBase,
        departures::DepartureEvent,
        entity_store::{EntityStore, FamilyBody, Notice, PlayerSyncedBody, ServerTransferEdit},
        level_lifetime::{LevelInstance, LevelLifetime, LevelLives, LevelPin},
        occupant::ServerOccupant,
        owner::{DirectoryEntry, ServerDirectory, ServerTarget},
        riding::{RideRules, RidingGraph},
        riding_authority::Side,
    },
};

pub(in crate::game) const DRAGON_PART_COUNT: usize = 8;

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

/// One staged dimension-change packet bound to a connection incarnation until transfer publication.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) enum TransitPacket {
    RespawnDimension {
        from: LevelLifetime,
        to: LevelLifetime,
        dest_body: PlayerBody,
        position: Vec3,
        rotation: [f32; 2],
    },
}

/// Owned linear R-A admission ticket consumed once by `commit` to settle one exact player body.
#[derive(Debug, PartialEq)]
pub(in crate::game) struct PlayerTransitTicket {
    pub(in crate::game) source_body: PlayerBody,
    pub(in crate::game) dest_body: PlayerBody,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) from: LevelInstance,
    pub(in crate::game) to: LevelInstance,
    pub(in crate::game) conn: ConnIncarnation,
    pub(in crate::game) packets: Vec<TransitPacket>,
}

/// Connection-bound transit packets staged during commit and released at `publish`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct StagedTransitPackets {
    pub(in crate::game) conn: ConnIncarnation,
    pub(in crate::game) source_body: PlayerBody,
    pub(in crate::game) dest_body: PlayerBody,
    pub(in crate::game) packets: Vec<TransitPacket>,
}

/// Authoritative home of one live player record: its current level, active body, UUID and connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct PlayerRecordHome {
    pub(in crate::game) level: LevelInstance,
    pub(in crate::game) body: PlayerBody,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) conn: ConnIncarnation,
}

/// Reversal token for one player-record home and transit-outbox settlement before `commit` completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct PlayerTransitUndo {
    pub(in crate::game) key: PlayerKey,
    pub(in crate::game) prior_home: PlayerRecordHome,
    pub(in crate::game) staged_outbox_mark: usize,
}

/// Callback-free player-record home and transit contract consumed by `admit` and `commit`.
pub(in crate::game) trait PlayerRecordTransit {
    fn record_home(&self, key: PlayerKey) -> Option<PlayerRecordHome>;

    fn admit_player_transit(
        &mut self,
        source_body: PlayerBody,
        from: LevelLifetime,
        to: LevelLifetime,
        dest_pose: Pose,
    ) -> Option<PlayerTransitTicket>;

    fn settle_player_transit(&mut self, ticket: PlayerTransitTicket) -> PlayerTransitUndo;

    fn rollback_player_transit(&mut self, undo: PlayerTransitUndo);

    fn take_staged_transit_outbox(&mut self) -> Vec<StagedTransitPackets>;
}

/// Concrete player-record home authority and `ConnIncarnation` transit packet staging outbox.
#[derive(Default)]
pub(in crate::game) struct PlayerRecordHomes {
    homes: HashMap<PlayerKey, PlayerRecordHome>,
    staged_outbox: Vec<StagedTransitPackets>,
}

impl PlayerRecordHomes {
    pub(in crate::game) fn register(&mut self, home: PlayerRecordHome) {
        self.homes.insert(home.body.key, home);
    }

    pub(in crate::game) fn replace_body(
        &mut self,
        key: PlayerKey,
        level: LevelInstance,
        body: PlayerBody,
    ) {
        assert_eq!(
            body.key, key,
            "replacement body must preserve the exact PlayerKey"
        );
        if let Some(home) = self.homes.get_mut(&key) {
            home.level = level;
            home.body = body;
        }
    }

    pub(in crate::game) fn home(&self, key: PlayerKey) -> Option<PlayerRecordHome> {
        self.homes.get(&key).copied()
    }

    pub(in crate::game) fn staged_outbox(&self) -> &[StagedTransitPackets] {
        &self.staged_outbox
    }
}

impl PlayerRecordTransit for PlayerRecordHomes {
    fn record_home(&self, key: PlayerKey) -> Option<PlayerRecordHome> {
        self.homes.get(&key).copied()
    }

    fn admit_player_transit(
        &mut self,
        source_body: PlayerBody,
        from: LevelLifetime,
        to: LevelLifetime,
        dest_pose: Pose,
    ) -> Option<PlayerTransitTicket> {
        let home = self.homes.get(&source_body.key).copied()?;
        if home.level != from.instance || home.body != source_body {
            return None;
        }
        let next_guard = source_body.guard.next()?;
        let dest_body = PlayerBody {
            key: source_body.key,
            guard: next_guard,
        };
        Some(PlayerTransitTicket {
            source_body,
            dest_body,
            uuid: home.uuid,
            from: from.instance,
            to: to.instance,
            conn: home.conn,
            packets: vec![TransitPacket::RespawnDimension {
                from,
                to,
                dest_body,
                position: dest_pose.position,
                rotation: dest_pose.rotation,
            }],
        })
    }

    fn settle_player_transit(&mut self, ticket: PlayerTransitTicket) -> PlayerTransitUndo {
        assert_eq!(
            ticket.dest_body.key, ticket.source_body.key,
            "settled player transit must preserve PlayerKey"
        );
        assert_ne!(
            ticket.dest_body, ticket.source_body,
            "settled player transit must advance BodyGuard"
        );
        let staged_outbox_mark = self.staged_outbox.len();
        let home = self
            .homes
            .get_mut(&ticket.source_body.key)
            .expect("admitted player record must exist at commit");
        assert_eq!(
            home.level, ticket.from,
            "admitted source level must match record home"
        );
        assert_eq!(
            home.body, ticket.source_body,
            "admitted source body must match record home"
        );
        assert_eq!(
            home.uuid, ticket.uuid,
            "admitted uuid must match record home"
        );
        assert_eq!(
            home.conn, ticket.conn,
            "admitted connection must match record home"
        );
        let prior_home = *home;
        home.level = ticket.to;
        home.body = ticket.dest_body;
        self.staged_outbox.push(StagedTransitPackets {
            conn: ticket.conn,
            source_body: ticket.source_body,
            dest_body: ticket.dest_body,
            packets: ticket.packets,
        });
        PlayerTransitUndo {
            key: ticket.source_body.key,
            prior_home,
            staged_outbox_mark,
        }
    }

    fn rollback_player_transit(&mut self, undo: PlayerTransitUndo) {
        self.homes.insert(undo.key, undo.prior_home);
        self.staged_outbox.truncate(undo.staged_outbox_mark);
    }

    fn take_staged_transit_outbox(&mut self) -> Vec<StagedTransitPackets> {
        std::mem::take(&mut self.staged_outbox)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum NodeKind {
    Entity,
    Player,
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
    pub(in crate::game) fn stage_tree(
        from: LevelPin,
        to: LevelPin,
        source: &EntityStore<ServerOccupant>,
        root_actor: ActorRef,
        root_occupant: ServerOccupant,
        root_transition: Transition,
    ) -> Option<Self> {
        let root_pose = live_pose_of(source, root_occupant)?;
        let root_kind = match root_occupant {
            ServerOccupant::Entity(_) => NodeKind::Entity,
            ServerOccupant::Player(_) => NodeKind::Player,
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
                    ServerOccupant::Player(body) => (ActorRef::Player(body), NodeKind::Player),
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
    pub(in crate::game) part_ids: Vec<EntityId>,
    pub(in crate::game) ticking: bool,
}

pub(in crate::game) struct PreparedPlayerBody {
    pub(in crate::game) ticket: PlayerTransitTicket,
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
    pub(in crate::game) dest_part_ids: Vec<EntityId>,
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

/// One node's execution entry in vanilla post-order commit sequence (passengers before vehicle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct CommitStep {
    pub(in crate::game) plan_index: u16,
    pub(in crate::game) source_occupant: ServerOccupant,
    pub(in crate::game) dest_occupant: ServerOccupant,
}

/// One committed node transferred from `source_occupant` to `dest_occupant`.
pub(in crate::game) struct CommittedNode {
    pub(in crate::game) plan_index: u16,
    pub(in crate::game) source_actor: ActorRef,
    pub(in crate::game) source_occupant: ServerOccupant,
    pub(in crate::game) dest_occupant: ServerOccupant,
    pub(in crate::game) dest_id: Option<EntityId>,
    pub(in crate::game) dest_part_ids: Vec<EntityId>,
    pub(in crate::game) uuid: u128,
    pub(in crate::game) relative_pose: Option<RelativePose>,
    pub(in crate::game) dest_pose: Pose,
    pub(in crate::game) state: TransferredState,
}

/// Ordered §6.5 transfer publication sink invoked while `CommittedTransfer` holds both level pins.
pub(in crate::game) trait TransferPublisher {
    fn deliver_transit_packets(&mut self, packets: &[StagedTransitPackets]);
    fn deliver_notices(
        &mut self,
        source: &[Notice<ServerOccupant>],
        dest: &[Notice<ServerOccupant>],
    );
    fn deliver_departures(&mut self, departures: &[DepartureEvent]);
    fn post_teleport(&mut self, committed: &[CommittedNode]);
}

/// Single recoverable publication record for one committed transfer with per-effect progress and pinned lifetimes.
pub(in crate::game) struct CommittedTransfer {
    from_lifetime: LevelLifetime,
    to_lifetime: LevelLifetime,
    from_pin: Option<LevelPin>,
    to_pin: Option<LevelPin>,
    nodes: Vec<CommittedNode>,
    commit_order: Vec<CommitStep>,
    excluded: Vec<(u16, TransferRefusal)>,
    source_notices: Vec<Notice<ServerOccupant>>,
    dest_notices: Vec<Notice<ServerOccupant>>,
    departures: Vec<DepartureEvent>,
    transit_outbox: Vec<StagedTransitPackets>,
    transit_cursor: usize,
    transit_phase_done: bool,
    source_notice_cursor: usize,
    dest_notice_cursor: usize,
    notices_phase_done: bool,
    departure_cursor: usize,
    departures_phase_done: bool,
    post_teleport_cursor: usize,
    post_teleport_phase_done: bool,
}

impl CommittedTransfer {
    #[allow(clippy::wrong_self_convention)]
    pub(in crate::game) fn from_pin(&self) -> Option<&LevelPin> {
        self.from_pin.as_ref()
    }

    pub(in crate::game) fn to_pin(&self) -> Option<&LevelPin> {
        self.to_pin.as_ref()
    }

    pub(in crate::game) fn from(&self) -> LevelLifetime {
        self.from_lifetime
    }

    pub(in crate::game) fn to(&self) -> LevelLifetime {
        self.to_lifetime
    }

    pub(in crate::game) fn nodes(&self) -> &[CommittedNode] {
        &self.nodes
    }

    pub(in crate::game) fn commit_order(&self) -> &[CommitStep] {
        &self.commit_order
    }

    pub(in crate::game) fn excluded(&self) -> &[(u16, TransferRefusal)] {
        &self.excluded
    }

    pub(in crate::game) fn source_notices(&self) -> &[Notice<ServerOccupant>] {
        &self.source_notices[self.source_notice_cursor..]
    }

    pub(in crate::game) fn dest_notices(&self) -> &[Notice<ServerOccupant>] {
        &self.dest_notices[self.dest_notice_cursor..]
    }

    pub(in crate::game) fn departures(&self) -> &[DepartureEvent] {
        &self.departures[self.departure_cursor..]
    }

    pub(in crate::game) fn transit_outbox(&self) -> &[StagedTransitPackets] {
        &self.transit_outbox[self.transit_cursor..]
    }

    pub(in crate::game) fn is_drained(&self) -> bool {
        self.transit_phase_done
            && self.notices_phase_done
            && self.departures_phase_done
            && self.post_teleport_phase_done
    }

    fn release_pins_if_drained(&mut self) {
        if self.is_drained() {
            self.from_pin = None;
            self.to_pin = None;
        }
    }

    /// Runs §6.5 publication recording progress per effect; pins stay held across faults until every effect drains.
    pub(in crate::game) fn publish<P: TransferPublisher>(&mut self, publisher: &mut P) {
        if !self.transit_phase_done {
            if self.transit_outbox.is_empty() {
                self.transit_phase_done = true;
                publisher.deliver_transit_packets(&[]);
            } else {
                while self.transit_cursor < self.transit_outbox.len() {
                    let idx = self.transit_cursor;
                    self.transit_cursor += 1;
                    if self.transit_cursor == self.transit_outbox.len() {
                        self.transit_phase_done = true;
                    }
                    publisher.deliver_transit_packets(&self.transit_outbox[idx..idx + 1]);
                }
            }
        }
        if !self.notices_phase_done {
            if self.source_notices.is_empty() && self.dest_notices.is_empty() {
                self.notices_phase_done = true;
                publisher.deliver_notices(&[], &[]);
            } else {
                while self.source_notice_cursor < self.source_notices.len() {
                    let idx = self.source_notice_cursor;
                    self.source_notice_cursor += 1;
                    if self.source_notice_cursor == self.source_notices.len()
                        && self.dest_notice_cursor == self.dest_notices.len()
                    {
                        self.notices_phase_done = true;
                    }
                    publisher.deliver_notices(&self.source_notices[idx..idx + 1], &[]);
                }
                while self.dest_notice_cursor < self.dest_notices.len() {
                    let idx = self.dest_notice_cursor;
                    self.dest_notice_cursor += 1;
                    if self.dest_notice_cursor == self.dest_notices.len() {
                        self.notices_phase_done = true;
                    }
                    publisher.deliver_notices(&[], &self.dest_notices[idx..idx + 1]);
                }
            }
        }
        if !self.departures_phase_done {
            if self.departures.is_empty() {
                self.departures_phase_done = true;
                publisher.deliver_departures(&[]);
            } else {
                while self.departure_cursor < self.departures.len() {
                    let idx = self.departure_cursor;
                    self.departure_cursor += 1;
                    if self.departure_cursor == self.departures.len() {
                        self.departures_phase_done = true;
                    }
                    publisher.deliver_departures(&self.departures[idx..idx + 1]);
                }
            }
        }
        if !self.post_teleport_phase_done {
            if self.nodes.is_empty() {
                self.post_teleport_phase_done = true;
                publisher.post_teleport(&[]);
            } else {
                while self.post_teleport_cursor < self.nodes.len() {
                    let idx = self.post_teleport_cursor;
                    self.post_teleport_cursor += 1;
                    if self.post_teleport_cursor == self.nodes.len() {
                        self.post_teleport_phase_done = true;
                    }
                    publisher.post_teleport(&self.nodes[idx..idx + 1]);
                }
            }
        }
        self.release_pins_if_drained();
    }

    /// Drains owed departures for this transfer's exact source lifetime, recording per-departure progress.
    pub(in crate::game) fn drain_owed_departures(&mut self, mut sink: impl FnMut(&DepartureEvent)) {
        if self.departures_phase_done {
            return;
        }
        while self.departure_cursor < self.departures.len() {
            let idx = self.departure_cursor;
            self.departure_cursor += 1;
            if self.departure_cursor == self.departures.len() {
                self.departures_phase_done = true;
            }
            sink(&self.departures[idx]);
        }
        self.departures_phase_done = true;
        self.release_pins_if_drained();
    }
}

/// Fault-resumable ledger of committed transfers awaiting ordered publication and pin release.
#[derive(Default)]
pub(in crate::game) struct TransferPublicationLedger {
    pending: VecDeque<CommittedTransfer>,
}

impl TransferPublicationLedger {
    pub(in crate::game) fn push(&mut self, committed: CommittedTransfer) {
        self.pending.push_back(committed);
    }

    pub(in crate::game) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(in crate::game) fn len(&self) -> usize {
        self.pending.len()
    }

    pub(in crate::game) fn front(&self) -> Option<&CommittedTransfer> {
        self.pending.front()
    }

    pub(in crate::game) fn front_mut(&mut self) -> Option<&mut CommittedTransfer> {
        self.pending.front_mut()
    }

    pub(in crate::game) fn pop_if_drained(&mut self) -> Option<CommittedTransfer> {
        if self
            .pending
            .front()
            .is_some_and(CommittedTransfer::is_drained)
        {
            self.pending.pop_front()
        } else {
            None
        }
    }

    /// Publishes every pending transfer in order, keeping an entry pinned in the ledger if a hook unwinds.
    pub(in crate::game) fn publish_all<P: TransferPublisher>(&mut self, publisher: &mut P) {
        while let Some(front) = self.pending.front_mut() {
            front.publish(publisher);
            if front.is_drained() {
                self.pending.pop_front();
            } else {
                break;
            }
        }
    }

    /// Returns every unattempted departure owed under the exact source `LevelLifetime`.
    pub(in crate::game) fn owed_departures_for(
        &self,
        source: LevelLifetime,
    ) -> Vec<&DepartureEvent> {
        self.pending
            .iter()
            .filter(|entry| entry.from() == source)
            .flat_map(|entry| entry.departures().iter())
            .collect()
    }

    /// Resumes owed departures for the exact source `LevelLifetime`, preserving progress across faults.
    pub(in crate::game) fn drain_departures_for(
        &mut self,
        source: LevelLifetime,
        mut sink: impl FnMut(&DepartureEvent),
    ) {
        for entry in &mut self.pending {
            if entry.from() == source {
                entry.drain_owed_departures(&mut sink);
            }
        }
        self.pending.retain(|entry| !entry.is_drained());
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

/// Concrete callback-free operand over source/dest stores, shared directory, level lives and record homes.
pub(in crate::game) struct TransferCommitOperand<'a> {
    pub(in crate::game) source: &'a mut EntityStore<ServerOccupant>,
    pub(in crate::game) dest: &'a mut EntityStore<ServerOccupant>,
    pub(in crate::game) directory: &'a mut ServerDirectory,
    pub(in crate::game) lives: &'a LevelLives,
    pub(in crate::game) transit: &'a mut dyn PlayerRecordTransit,
    next_entity_id: &'a mut u32,
}

impl<'a> TransferCommitOperand<'a> {
    pub(in crate::game) fn new(
        source: &'a mut EntityStore<ServerOccupant>,
        dest: &'a mut EntityStore<ServerOccupant>,
        directory: &'a mut ServerDirectory,
        lives: &'a LevelLives,
        transit: &'a mut dyn PlayerRecordTransit,
        next_entity_id: &'a mut u32,
    ) -> Self {
        Self {
            source,
            dest,
            directory,
            lives,
            transit,
            next_entity_id,
        }
    }

    fn alloc_contiguous_entity_ids(
        &mut self,
        count: usize,
        reserved: &HashSet<EntityId>,
    ) -> Vec<EntityId> {
        let span = u32::try_from(count).expect("entity id span fits u32");
        let mut start = (*self.next_entity_id).max(1);
        loop {
            let mut ids = Vec::with_capacity(count);
            let mut ok = true;
            for offset in 0..span {
                let Some(raw) = start.checked_add(offset) else {
                    start = 1;
                    ok = false;
                    break;
                };
                let Some(id) = EntityId::new(raw) else {
                    ok = false;
                    break;
                };
                if self.directory.resolve(id).is_some()
                    || self.dest.directory().by_id(id).is_some()
                    || reserved.contains(&id)
                {
                    start = raw.wrapping_add(1).max(1);
                    ok = false;
                    break;
                }
                ids.push(id);
            }
            if ok {
                *self.next_entity_id = start.wrapping_add(span).max(1);
                return ids;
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

/// Revalidates every staged node and seat edge, captures post-veto state, and certifies destination membership.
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
    let mut reserved_player_bodies: HashSet<PlayerBody> = HashSet::new();
    let mut reserved_player_keys: HashSet<PlayerKey> = HashSet::new();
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
                    || operand.dest.directory().by_uuid(uuid).is_some()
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
                let part_count = if src_base.kind == vt::ENDER_DRAGON {
                    operand
                        .source
                        .part_aliases(key)
                        .len()
                        .max(DRAGON_PART_COUNT)
                } else {
                    operand.source.part_aliases(key).len()
                };
                let mut alloc_ids =
                    operand.alloc_contiguous_entity_ids(1 + part_count, &reserved_ids);
                let dest_id = alloc_ids.remove(0);
                let part_ids = alloc_ids;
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
                for &part_id in &part_ids {
                    reserved_ids.insert(part_id);
                }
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
                    dest_part_ids: part_ids.clone(),
                    prepared: PreparedNodeBody::Entity(PreparedEntityBody {
                        base: dest_base,
                        cold: dest_cold,
                        bounds: dest_bounds,
                        body: dest_body,
                        part_ids,
                        ticking,
                    }),
                });
            }
            NodeKind::Player => {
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
                let Some((src_pose, src_air, src_health, src_score, src_tags, src_name, src_nbt)) =
                    operand.source.player_body(source_body).map(|src_player| {
                        (
                            Pose {
                                position: src_player.position(),
                                rotation: [src_player.yaw(), src_player.pitch()],
                            },
                            src_player.synced_base().air,
                            src_player.health(),
                            src_player.score(),
                            src_player.cold().tags().clone(),
                            src_player.cold().custom_name.clone(),
                            src_player.cold().unknown_nbt.clone(),
                        )
                    })
                else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::Canceled));
                    }
                    plan.exclude(plan_index, TransferRefusal::Canceled);
                    continue;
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
                let Some(home) = operand.transit.record_home(source_body.key) else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::TransitRefused));
                    }
                    plan.exclude(plan_index, TransferRefusal::TransitRefused);
                    continue;
                };
                if home.level != from_lt.instance || home.body != source_body {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::TransitRefused));
                    }
                    plan.exclude(plan_index, TransferRefusal::TransitRefused);
                    continue;
                }
                let Some(ticket) =
                    operand
                        .transit
                        .admit_player_transit(source_body, from_lt, to_lt, dest_pose)
                else {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::TransitRefused));
                    }
                    plan.exclude(plan_index, TransferRefusal::TransitRefused);
                    continue;
                };
                if ticket.source_body != source_body
                    || ticket.dest_body.key != ticket.source_body.key
                    || ticket.dest_body == ticket.source_body
                    || ticket.from != from_lt.instance
                    || ticket.to != to_lt.instance
                    || ticket.uuid != home.uuid
                    || ticket.conn != home.conn
                    || operand.dest.player_body(ticket.dest_body).is_some()
                    || reserved_player_bodies.contains(&ticket.dest_body)
                    || reserved_player_keys.contains(&source_body.key)
                {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::TransitRefused));
                    }
                    plan.exclude(plan_index, TransferRefusal::TransitRefused);
                    continue;
                }
                if operand
                    .directory
                    .by_uuid(to_lt.instance, ticket.uuid)
                    .is_some()
                    || operand.dest.directory().by_uuid(ticket.uuid).is_some()
                    || reserved_uuids.contains(&ticket.uuid)
                {
                    if plan_index == 0 {
                        return Err((plan, TransferRefusal::UuidOccupied));
                    }
                    plan.exclude(plan_index, TransferRefusal::UuidOccupied);
                    continue;
                }
                let mut saved = Compound::new();
                saved.insert(JavaString::from("Air"), Tag::Int(src_air));
                saved.insert(JavaString::from("Health"), Tag::Float(src_health.to_bits()));
                saved.insert(JavaString::from("Score"), Tag::Int(src_score));
                let state = TransferredState::capture(scope, saved, &src_tags);
                let mut dest_cold = ColdBase::with_tags(state.tags().clone());
                dest_cold.custom_name = src_name;
                dest_cold.unknown_nbt = src_nbt;
                let dest_player = PlayerSyncedBody::with_health_and_cold(src_health, dest_cold)
                    .with_pose(
                        dest_pose.position,
                        dest_pose.rotation[0],
                        dest_pose.rotation[1],
                    );

                let uuid = ticket.uuid;
                reserved_uuids.insert(uuid);
                reserved_player_bodies.insert(ticket.dest_body);
                reserved_player_keys.insert(source_body.key);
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
                    dest_id: None,
                    dest_part_ids: Vec::new(),
                    prepared: PreparedNodeBody::Player(PreparedPlayerBody {
                        ticket,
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

/// Single reversible settlement boundary over both entity stores and the player-record authority.
struct TransferSettlement<'a, 't> {
    tx: Option<ServerTransferEdit<'a>>,
    transit: &'a mut (dyn PlayerRecordTransit + 't),
    player_undos: Vec<PlayerTransitUndo>,
}

impl<'a, 't> TransferSettlement<'a, 't> {
    fn open(
        source: &'a mut EntityStore<ServerOccupant>,
        dest: &'a mut EntityStore<ServerOccupant>,
        directory: &'a mut ServerDirectory,
        from_pin: LevelPin,
        to_pin: LevelPin,
        transit: &'a mut (dyn PlayerRecordTransit + 't),
    ) -> Self {
        Self {
            tx: Some(ServerTransferEdit::open(
                source, dest, directory, from_pin, to_pin,
            )),
            transit,
            player_undos: Vec::new(),
        }
    }

    fn tx(&mut self) -> &mut ServerTransferEdit<'a> {
        self.tx.as_mut().expect("settlement still open")
    }

    fn settle_player(&mut self, ticket: PlayerTransitTicket) {
        let undo = self.transit.settle_player_transit(ticket);
        self.player_undos.push(undo);
    }

    fn commit(
        mut self,
    ) -> (
        sunrise_sim::store::entity_store::TransferCommitEffects,
        Vec<StagedTransitPackets>,
    ) {
        let tx = self.tx.take().expect("settlement commits once");
        let effects = tx.commit();
        self.player_undos.clear();
        let transit_outbox = self.transit.take_staged_transit_outbox();
        (effects, transit_outbox)
    }
}

impl Drop for TransferSettlement<'_, '_> {
    fn drop(&mut self) {
        if self.tx.is_some() {
            while let Some(undo) = self.player_undos.pop() {
                self.transit.rollback_player_transit(undo);
            }
            let _ = self.tx.take();
        }
    }
}

struct CommitCtx<'a, 't> {
    settlement: TransferSettlement<'a, 't>,
    pending: Vec<Option<AdmittedNode>>,
    children_of: Vec<Vec<usize>>,
    committed: Vec<Option<CommittedNode>>,
    commit_order: Vec<CommitStep>,
}

fn commit_subtree(slot: usize, ctx: &mut CommitCtx<'_, '_>) -> ServerOccupant {
    let source_occupant = ctx.pending[slot]
        .as_ref()
        .expect("admitted node present")
        .source_occupant;
    ctx.settlement
        .tx()
        .source_edit()
        .eject_passengers(source_occupant);

    let child_slots = ctx.children_of[slot].clone();
    let mut committed_children = Vec::with_capacity(child_slots.len());
    for child_slot in child_slots {
        committed_children.push(commit_subtree(child_slot, ctx));
    }

    let node = ctx.pending[slot]
        .take()
        .expect("admitted node committed once");
    let dest_occupant = match node.prepared {
        PreparedNodeBody::Entity(prepared) => {
            let ServerOccupant::Entity(src_key) = node.source_occupant else {
                unreachable!("entity node carries entity occupant");
            };
            ctx.settlement
                .tx()
                .source_edit()
                .remove(src_key, RemovalReason::ChangedDimension)
                .expect("admitted live source entity must exist");
            let new_key = ctx
                .settlement
                .tx()
                .dest_edit()
                .spawn_with_body_and_parts(
                    prepared.base,
                    prepared.cold,
                    prepared.bounds,
                    prepared.body,
                    &prepared.part_ids,
                    prepared.ticking,
                )
                .expect("certified destination entity spawn cannot clash");
            ServerOccupant::Entity(new_key)
        }
        PreparedNodeBody::Player(prepared) => {
            let ticket = prepared.ticket;
            let src_body = ticket.source_body;
            let dst_body = ticket.dest_body;
            {
                let mut src_edit = ctx.settlement.tx().source_edit();
                src_edit.stop_riding(ServerOccupant::Player(src_body));
                src_edit
                    .unregister_player_body(src_body)
                    .expect("admitted source player body must exist");
            }
            ctx.settlement
                .tx()
                .dest_edit()
                .register_player_body(dst_body, prepared.body)
                .expect("certified destination player body cannot clash");
            ctx.settlement.settle_player(ticket);
            ServerOccupant::Player(dst_body)
        }
    };

    for child_dest in committed_children {
        ctx.settlement
            .tx()
            .dest_edit()
            .start_riding(child_dest, dest_occupant, true, &TransferReattachRules)
            .expect("forced re-attachment of admitted subtree cannot refuse");
    }

    ctx.commit_order.push(CommitStep {
        plan_index: node.plan_index,
        source_occupant: node.source_occupant,
        dest_occupant,
    });
    ctx.committed[slot] = Some(CommittedNode {
        plan_index: node.plan_index,
        source_actor: node.actor,
        source_occupant: node.source_occupant,
        dest_occupant,
        dest_id: node.dest_id,
        dest_part_ids: node.dest_part_ids,
        uuid: node.uuid,
        relative_pose: node.relative_pose,
        dest_pose: node.dest_pose,
        state: node.state,
    });
    dest_occupant
}

/// Applies the certified mixed-tree commit atomically in vanilla post-order across one two-level boundary.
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

    let count = nodes.len();
    let max_plan = nodes
        .iter()
        .map(|n| usize::from(n.plan_index))
        .max()
        .unwrap_or(0);
    let mut slot_by_plan: Vec<Option<usize>> = vec![None; max_plan + 1];
    for (slot, node) in nodes.iter().enumerate() {
        slot_by_plan[usize::from(node.plan_index)] = Some(slot);
    }
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (slot, node) in nodes.iter().enumerate() {
        if let Some(parent_plan) = node.parent {
            let parent_slot = slot_by_plan[usize::from(parent_plan)]
                .expect("admitted passenger has an admitted parent");
            children_of[parent_slot].push(slot);
        }
    }
    for siblings in &mut children_of {
        siblings.sort_by_key(|&child| nodes[child].seat);
    }

    let settlement = TransferSettlement::open(
        operand.source,
        operand.dest,
        operand.directory,
        from_pin.clone(),
        to_pin.clone(),
        operand.transit,
    );
    let mut ctx = CommitCtx {
        settlement,
        pending: nodes.into_iter().map(Some).collect(),
        children_of,
        committed: (0..count).map(|_| None).collect(),
        commit_order: Vec::with_capacity(count),
    };
    if count > 0 {
        commit_subtree(0, &mut ctx);
    }
    let (effects, transit_outbox) = ctx.settlement.commit();
    let committed_nodes: Vec<CommittedNode> = ctx
        .committed
        .into_iter()
        .map(|slot| slot.expect("every admitted node commits"))
        .collect();

    let from_lifetime = from_pin.lifetime();
    let to_lifetime = to_pin.lifetime();
    CommittedTransfer {
        from_lifetime,
        to_lifetime,
        from_pin: Some(from_pin),
        to_pin: Some(to_pin),
        nodes: committed_nodes,
        commit_order: ctx.commit_order,
        excluded,
        source_notices: effects.source_notices,
        dest_notices: effects.dest_notices,
        departures: effects.departures,
        transit_outbox,
        transit_cursor: 0,
        transit_phase_done: false,
        source_notice_cursor: 0,
        dest_notice_cursor: 0,
        notices_phase_done: false,
        departure_cursor: 0,
        departures_phase_done: false,
        post_teleport_cursor: 0,
        post_teleport_phase_done: false,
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

    /// Transit packets, notices, departures and callbacks; the ledger keeps `committed` pinned across faults.
    fn publish(&mut self, committed: &mut CommittedTransfer, queue: &mut PublishQueue<'_>);

    /// A refused plan: source stays untouched and pins release.
    fn release(&mut self, plan: TransferPlan, why: TransferRefusal);
}

fn push_intent(queue: &mut VecDeque<TransferIntent>, intent: TransferIntent) {
    match queue.iter_mut().find(|p| p.root == intent.root) {
        Some(slot) => *slot = intent,
        None => queue.push_back(intent),
    }
}

/// The outermost turn's split transfer queue and recoverable publication ledger.
#[derive(Default)]
pub(in crate::game) struct TransferBoundary {
    current_drain: VecDeque<TransferIntent>,
    next_drain: VecDeque<TransferIntent>,
    publications: TransferPublicationLedger,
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
        self.current_drain.is_empty() && self.next_drain.is_empty() && self.publications.is_empty()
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

    pub(in crate::game) fn publications(&self) -> &TransferPublicationLedger {
        &self.publications
    }

    pub(in crate::game) fn publications_mut(&mut self) -> &mut TransferPublicationLedger {
        &mut self.publications
    }

    fn drain_publications<S: TransferOuterSteps>(&mut self, steps: &mut S) {
        while let Some(front) = self.publications.front_mut() {
            let mut queue = PublishQueue {
                next_drain: &mut self.next_drain,
            };
            steps.publish(front, &mut queue);
            if self.publications.pop_if_drained().is_none() {
                break;
            }
        }
    }

    /// Resumes any faulted publications first, then drains the pending batch once no scope is open.
    pub(in crate::game) fn drain_at_outer_boundary<S: TransferOuterSteps>(
        &mut self,
        steps: &mut S,
    ) -> Vec<TransferOutcome> {
        assert!(
            steps.open_scopes().is_closed(),
            "transfers drain only with no ActorScope or Edit open"
        );
        self.drain_publications(steps);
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
        self.publications.push(committed);
        self.drain_publications(steps);
        TransferOutcome::Completed { root }
    }
}
