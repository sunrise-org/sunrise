use super::Dim;
use super::actors::ActorRef;
use super::nether_portal::{ArrivalMotion, PortalLevelState, rotate_y};
use super::server_travel::TravelCause;
use crate::game::ServerGame;
use crate::game::entity_initialization::TransferredEntityState;
use crate::game::server_side::ServerTurn;
use crate::game::server_side::levels::{LevelId, Levels};
use mod_api::{__private::entity_types as vt, EntityId};
use smallvec::SmallVec;
use std::{collections::VecDeque, marker::PhantomData};
use sunrise_core::{
    fast_hash::{FxHashMap, FxHashSet},
    geometry::{Aabb, Vec3},
    java_hash_set::JavaHashSet,
    nbt::{Compound, JavaString, Tag},
};
use sunrise_gameplay::teleport_transition::{Pose, Transition, absolute_pitch};
use sunrise_gameplay_common::game::entity_initialization_common::EntityInitializationCommonGameExt1 as _;
use sunrise_gameplay_common::game::native_entity_refs_common::{store_family, store_kind_id};
use sunrise_gameplay_common::game::resident_state::LevelBodies;
use sunrise_sim::{
    lan::{PlayerKey, player_record::PlayerBody, track::ConnIncarnation},
    store::{
        base::{EntityBase, RemovalReason, SyncedBase},
        classes_generated::{EntityC, PlayerC},
        codec::{Anchor, RetainedBranch, SiblingMark},
        cold::ColdBase,
        departures::DepartureEvent,
        entity_store::{
            EntityStore, FamilyBody, Notice, PlayerSyncedBody, ServerEdit, ServerTransferEdit,
        },
        family::Family,
        key::EntityKey,
        level_lifetime::{LevelInstance, LevelLifetime, LevelLives, LevelPin},
        occupant::ServerOccupant,
        owner::{DirectoryEntry, ServerDirectory, ServerTarget},
        riding::{RideRules, RidingGraph},
        riding_authority::Side,
        synced::types::SlotPose,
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
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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
    src: &JavaHashSet<JavaString>, // ORDER: Entity.tags
) -> JavaHashSet<JavaString> {
    let mut fresh = JavaHashSet::default(); // ORDER: Entity.tags
    fresh.extend(src.iter().cloned()); // ORDER: Entity.tags
    fresh
}

/// One entity's `saveWithoutId` payload and rebuilt tag set, taken only from post-veto state.
pub(in crate::game) struct TransferredState {
    #[allow(dead_code)]
    saved: Compound,
    tags: JavaHashSet<JavaString>, // ORDER: Entity.tags
}

impl TransferredState {
    pub(in crate::game) fn capture(
        _scope: &AdmissionScope<'_>,
        saved: Compound,
        source_tags: &JavaHashSet<JavaString>, // ORDER: Entity.tags
    ) -> Self {
        Self {
            saved,
            tags: rebuild_tags_for_restore_from(source_tags),
        }
    }

    #[allow(dead_code)]
    pub(in crate::game) fn saved(&self) -> &Compound {
        &self.saved
    }

    pub(in crate::game) fn tags(&self) -> &JavaHashSet<JavaString> {
        &self.tags
    }

    #[allow(dead_code)]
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

/// Reversal token for one player-record home settlement captured before mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct PlayerTransitUndo {
    pub(in crate::game) key: PlayerKey,
    pub(in crate::game) prior_home: PlayerRecordHome,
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

    fn settle_player_transit(&mut self, ticket: PlayerTransitTicket);

    fn rollback_player_transit(&mut self, undo: PlayerTransitUndo);
}

/// Concrete player-record home authority consumed by `admit` and `commit`.
#[derive(Default)]
pub(in crate::game) struct PlayerRecordHomes {
    homes: FxHashMap<PlayerKey, PlayerRecordHome>, // LOOKUP
}

impl PlayerRecordHomes {
    #[allow(dead_code)]
    pub(in crate::game) fn register(&mut self, home: PlayerRecordHome) {
        self.homes.insert(home.body.key, home);
    }

    #[allow(dead_code)]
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

    /// Forgets a retired record's home; its body has already left every store.
    #[allow(dead_code)]
    pub(in crate::game) fn remove(&mut self, key: PlayerKey) -> Option<PlayerRecordHome> {
        self.homes.remove(&key)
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

    fn settle_player_transit(&mut self, ticket: PlayerTransitTicket) {
        assert_eq!(
            ticket.dest_body.key, ticket.source_body.key,
            "settled player transit must preserve PlayerKey"
        );
        assert_ne!(
            ticket.dest_body, ticket.source_body,
            "settled player transit must advance BodyGuard"
        );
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
        home.level = ticket.to;
        home.body = ticket.dest_body;
    }

    fn rollback_player_transit(&mut self, undo: PlayerTransitUndo) {
        self.homes.insert(undo.key, undo.prior_home);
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

/// One node of a [`RidingTree`]: its live pose and vanilla `calculatePassengerTransition` result.
#[derive(Clone, Copy)]
pub(in crate::game) struct TreeNode {
    pub(in crate::game) occupant: ServerOccupant,
    pub(in crate::game) parent: Option<u16>,
    /// Index among the parent's passengers; 0 for the root, which has no parent in the tree.
    pub(in crate::game) seat: u16,
    pub(in crate::game) pose: Pose,
    pub(in crate::game) transition: Transition,
}

/// A pin-free pre-order walk of one riding tree with vanilla `calculatePassengerTransition` per node.
pub(in crate::game) struct RidingTree {
    nodes: SmallVec<[TreeNode; 4]>,
}

impl RidingTree {
    /// Walks the live tree under `root` (node 0); `None` if any node is gone or the tree outgrows `u16`.
    pub(in crate::game) fn walk(
        source: &EntityStore<ServerOccupant>,
        root: ServerOccupant,
        root_transition: Transition,
    ) -> Option<Self> {
        let mut nodes: SmallVec<[TreeNode; 4]> = SmallVec::new();
        nodes.push(TreeNode {
            occupant: root,
            parent: None,
            seat: 0,
            pose: live_pose_of(source, root)?,
            transition: root_transition,
        });
        let mut stack: SmallVec<[u16; 4]> = SmallVec::new();
        stack.push(0);
        while let Some(parent) = stack.pop() {
            let TreeNode {
                occupant: parent_occ,
                pose: parent_pose,
                transition: parent_tr,
                ..
            } = nodes[usize::from(parent)];
            let first = nodes.len();
            for (seat, &occupant) in source.riding().passengers_of(parent_occ).iter().enumerate() {
                let pose = live_pose_of(source, occupant)?;
                if nodes.len() > usize::from(u16::MAX) {
                    return None;
                }
                nodes.push(TreeNode {
                    occupant,
                    parent: Some(parent),
                    seat: seat as u16,
                    pose,
                    transition: parent_tr.for_passenger(parent_pose, pose),
                });
            }
            stack.extend((first..nodes.len()).rev().map(|i| i as u16));
        }
        Some(Self { nodes })
    }

    /// Vanilla `teleportSameDimension` recursion order: each passenger's subtree, in seat order, before its vehicle.
    pub(in crate::game) fn post_order(&self) -> impl Iterator<Item = &TreeNode> {
        let mut stack: SmallVec<[(u16, usize); 4]> = SmallVec::new();
        if !self.nodes.is_empty() {
            stack.push((0, 1));
        }
        PostOrder {
            nodes: &self.nodes,
            stack,
        }
    }

    pub(in crate::game) fn nodes(&self) -> &[TreeNode] {
        &self.nodes
    }
}

/// Lazy post-order over a [`RidingTree`]; each frame is a node and the index its next child scan starts at.
struct PostOrder<'a> {
    nodes: &'a [TreeNode],
    stack: SmallVec<[(u16, usize); 4]>,
}

impl<'a> Iterator for PostOrder<'a> {
    type Item = &'a TreeNode;

    fn next(&mut self) -> Option<&'a TreeNode> {
        loop {
            let (top, cursor) = self.stack.last_mut()?;
            let top = *top;
            let child = self.nodes[*cursor..]
                .iter()
                .position(|n| n.parent == Some(top))
                .map(|at| *cursor + at);
            match child {
                Some(child) => {
                    *cursor = child + 1;
                    self.stack.push((child as u16, child + 1));
                }
                None => {
                    self.stack.pop();
                    return Some(&self.nodes[usize::from(top)]);
                }
            }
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
        let tree = RidingTree::walk(source, root_occupant, root_transition)?;
        let tree_nodes = tree.nodes();
        let mut nodes = Vec::with_capacity(tree_nodes.len());
        for node in tree_nodes {
            let (actor, kind) = match (node.parent, node.occupant) {
                (None, ServerOccupant::Entity(_)) => (root_actor, NodeKind::Entity),
                (None, ServerOccupant::Player(_)) => (root_actor, NodeKind::Player),
                (Some(_), ServerOccupant::Entity(key)) => {
                    (ActorRef::Entity(source.base(key)?.id), NodeKind::Entity)
                }
                (Some(_), ServerOccupant::Player(body)) => {
                    (ActorRef::Player(body), NodeKind::Player)
                }
            };
            let expected_seat = match node.parent {
                None => source
                    .riding()
                    .vehicle_of(node.occupant)
                    .zip(source.riding().seat_of(node.occupant)),
                Some(parent) => Some((tree_nodes[usize::from(parent)].occupant, node.seat)),
            };
            nodes.push(PlanNode {
                actor,
                occupant: node.occupant,
                parent: node.parent,
                expected_seat,
                transition: node.transition,
                kind,
            });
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

    #[allow(dead_code)]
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
    pub(in crate::game) synced: SyncedBase,
    pub(in crate::game) cold: ColdBase,
    pub(in crate::game) bounds: Aabb,
    pub(in crate::game) body: FamilyBody,
    pub(in crate::game) part_ids: Vec<EntityId>,
    pub(in crate::game) ticking: bool,
}

pub(in crate::game) struct PreparedPlayerBody {
    pub(in crate::game) ticket: PlayerTransitTicket,
    pub(in crate::game) body: PlayerSyncedBody,
    pub(in crate::game) synced: SyncedBase,
    pub(in crate::game) score: i32,
    pub(in crate::game) portal_cooldown: i32,
}

fn clone_retained_branch(
    branch: &RetainedBranch<EntityId>,
    remap: Option<(EntityId, EntityId)>,
) -> RetainedBranch<EntityId> {
    let anchor = match (branch.anchor, remap) {
        (Anchor::Live(id), Some((from, to))) if id == from => Anchor::Live(to),
        (anchor, _) => anchor,
    };
    let after = match (branch.after, remap) {
        (Some(SiblingMark::Live(id)), Some((from, to))) if id == from => {
            Some(SiblingMark::Live(to))
        }
        (after, _) => after,
    };
    RetainedBranch {
        id: branch.id,
        anchor,
        after,
        ordinal: branch.ordinal,
        tag: branch.tag.clone(),
        intake: branch.intake.clone(),
    }
}

fn apply_synced_base(edit: &mut ServerEdit<'_>, at: ServerOccupant, synced: SyncedBase) {
    let Some(mut slots) = edit.synced(at) else {
        return;
    };
    let Some(mut view) = slots.view::<EntityC>() else {
        return;
    };
    let _ = view.set(EntityC::DATA_SHARED_FLAGS_ID, synced.shared_flags as i8);
    let _ = view.set(EntityC::DATA_AIR_SUPPLY_ID, synced.air);
    let _ = view.set(
        EntityC::DATA_CUSTOM_NAME_VISIBLE,
        synced.custom_name_visible(),
    );
    let _ = view.set(EntityC::DATA_SILENT, synced.silent());
    let _ = view.set(EntityC::DATA_NO_GRAVITY, synced.no_gravity());
    let _ = view.set(EntityC::DATA_POSE, SlotPose(synced.pose.id()));
    let _ = view.set(EntityC::DATA_TICKS_FROZEN, synced.ticks_frozen);
}

fn sync_settled_body_shadows(
    bodies: &mut LevelBodies,
    family: Family,
    dst: EntityKey,
    base: &EntityBase,
) {
    let pos = base.position();
    let vel = base.velocity;
    let (yaw, pitch) = (base.yaw, base.pitch);
    let id = base.id.get();
    let block_pos = [
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    ];
    match family {
        Family::Mob => {
            if let Some(m) = bodies.mobs.get_mut(dst) {
                m.previous = pos;
                m.yaw = yaw;
                m.previous_yaw = yaw;
                m.body_yaw = yaw;
                m.previous_body_yaw = yaw;
                m.head_yaw = yaw;
                m.previous_head_yaw = yaw;
                m.head_pitch = pitch;
                m.previous_head_pitch = pitch;
            }
        }
        Family::Item => {
            if let Some(item) = bodies.items.get_mut(dst) {
                item.previous = pos;
            }
        }
        Family::Orb => {
            if let Some(orb) = bodies.orbs.get_mut(dst) {
                orb.previous = pos;
            }
        }
        Family::Projectile => {
            if let Some(p) = bodies.projectiles.get_mut(dst) {
                p.previous = pos;
                p.yaw = yaw;
                p.pitch = pitch;
                p.previous_yaw = yaw;
                p.previous_pitch = pitch;
            }
        }
        Family::Trident => {
            if let Some(t) = bodies.tridents.get_mut(dst) {
                t.previous = pos;
                t.yaw = yaw;
                t.pitch = pitch;
                t.previous_yaw = yaw;
                t.previous_pitch = pitch;
            }
        }
        Family::Rocket => {
            if let Some(r) = bodies.rockets.get_mut(dst) {
                r.previous = pos;
                r.rotation = [yaw, pitch];
                r.previous_rotation = [yaw, pitch];
            }
        }
        Family::Tnt => {
            if let Some(t) = bodies.tnts.get_mut(dst) {
                t.previous = pos;
                t.rotation = [yaw, pitch];
            }
        }
        Family::Falling => {
            if let Some(f) = bodies.falling.get_mut(dst) {
                f.previous = pos;
                f.rotation = [yaw, pitch];
            }
        }
        Family::Boat => {
            if let Some(b) = bodies.boats.get_mut(dst) {
                b.previous = pos;
                b.yaw = yaw;
                b.previous_yaw = yaw;
                b.pitch = pitch;
            }
        }
        Family::Cart => {
            if let Some(c) = bodies.carts.get_mut(dst) {
                c.previous = pos;
                c.yaw = yaw;
                c.previous_yaw = yaw;
                c.pitch = pitch;
                c.previous_pitch = pitch;
            }
        }
        Family::ArmorStand => {
            if let Some(a) = bodies.armor_stands.get_mut(dst) {
                a.previous = pos;
                a.previous_yaw = yaw;
                a.body_yaw = yaw;
                a.previous_body_yaw = yaw;
                a.head_yaw = yaw;
                a.previous_head_yaw = yaw;
                a.previous_pitch = pitch;
            }
        }
        Family::ItemFrame => {
            if let Some(f) = bodies.item_frames.get_mut(dst) {
                f.pos = block_pos;
            }
        }
        Family::Painting => {
            if let Some(p) = bodies.paintings.get_mut(dst) {
                p.pos = block_pos;
            }
        }
        Family::Cushion => {
            if let Some(c) = bodies.cushions.get_mut(dst) {
                c.pos = block_pos;
                c.yaw = yaw;
            }
        }
        Family::Knot => {
            if let Some(k) = bodies.knots.get_mut(dst) {
                k.fence = block_pos;
            }
        }
        Family::Hook => {
            if let Some(h) = bodies.hooks.get_mut(dst) {
                h.previous = pos;
                h.yaw = yaw;
                h.pitch = pitch;
                h.previous_yaw = yaw;
                h.previous_pitch = pitch;
            }
        }
        Family::Crystal => {
            if let Some(c) = bodies.crystals.get_mut(dst) {
                c.id = id;
                c.position = pos;
                c.previous = pos;
                c.rotation = [yaw, pitch];
            }
        }
        Family::Cloud => {
            if let Some(c) = bodies.clouds.get_mut(dst) {
                c.at = [pos.x, pos.y, pos.z];
                c.motion = [vel.x, vel.y, vel.z];
            }
        }
        Family::Dragon => {
            if let Some(d) = bodies.dragons.get_mut(dst) {
                d.id = id;
                d.position = pos;
                d.previous = pos;
                d.velocity = vel;
                d.yaw = yaw;
                d.previous_yaw = yaw;
                d.body_yaw = yaw;
                d.head_yaw = yaw;
                d.pitch = pitch;
            }
        }
        Family::Other => {
            if let Some(o) = bodies.others.get_mut(dst) {
                o.id = id;
                o.position = pos;
                o.yaw = yaw;
                o.pitch = pitch;
            }
        }
        Family::General => {
            if let Some(row) = bodies.general.get_mut(dst) {
                let rotation = [yaw, pitch];
                row.rotation = rotation;
                row.previous_rotation = rotation;
                row.previous = pos;
            }
        }
        Family::EyeOfEnder | Family::Bolt | Family::Fangs | Family::OminousSpawner => {}
    }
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
    #[allow(dead_code)]
    pub(in crate::game) fn from_pin(&self) -> &LevelPin {
        &self.from
    }

    #[allow(dead_code)]
    pub(in crate::game) fn to_pin(&self) -> &LevelPin {
        &self.to
    }

    #[allow(dead_code)]
    pub(in crate::game) fn nodes(&self) -> &[AdmittedNode] {
        &self.nodes
    }

    #[allow(dead_code)]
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
    #[allow(dead_code)]
    pub(in crate::game) dest_part_ids: Vec<EntityId>,
    #[allow(dead_code)]
    pub(in crate::game) uuid: u128,
    #[allow(dead_code)]
    pub(in crate::game) relative_pose: Option<RelativePose>,
    pub(in crate::game) dest_pose: Pose,
    #[allow(dead_code)]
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
    #[allow(dead_code)]
    commit_order: Vec<CommitStep>,
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub(in crate::game) fn commit_order(&self) -> &[CommitStep] {
        &self.commit_order
    }

    #[allow(dead_code)]
    pub(in crate::game) fn excluded(&self) -> &[(u16, TransferRefusal)] {
        &self.excluded
    }

    #[allow(dead_code)]
    pub(in crate::game) fn source_notices(&self) -> &[Notice<ServerOccupant>] {
        &self.source_notices[self.source_notice_cursor..]
    }

    #[allow(dead_code)]
    pub(in crate::game) fn dest_notices(&self) -> &[Notice<ServerOccupant>] {
        &self.dest_notices[self.dest_notice_cursor..]
    }

    #[allow(dead_code)]
    pub(in crate::game) fn departures(&self) -> &[DepartureEvent] {
        &self.departures[self.departure_cursor..]
    }

    #[allow(dead_code)]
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
}

/// Fault-resumable ledger of committed transfers awaiting ordered publication and pin release.
#[derive(Default)]
pub(in crate::game) struct TransferPublicationLedger {
    pending: VecDeque<CommittedTransfer>,
}

impl TransferPublicationLedger {
    pub(in crate::game) fn reserve(&mut self, additional: usize) {
        self.pending.reserve(additional);
    }

    pub(in crate::game) fn push(&mut self, committed: CommittedTransfer) {
        self.pending.push_back(committed);
    }

    pub(in crate::game) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    #[allow(dead_code)]
    pub(in crate::game) fn len(&self) -> usize {
        self.pending.len()
    }

    #[allow(dead_code)]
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

    /// Advances every pending transfer in strict §6.5 order, keeping an entry pinned if a hook unwinds.
    #[allow(dead_code)]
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

    /// Close/stop recovery: advances every pending transfer holding `level` through the same §6.5 order and releases its pins once drained.
    #[allow(dead_code)]
    pub(in crate::game) fn recover_for_level<P: TransferPublisher>(
        &mut self,
        level: LevelLifetime,
        publisher: &mut P,
    ) {
        let mut idx = 0;
        while idx < self.pending.len() {
            let touches = self.pending[idx].from() == level || self.pending[idx].to() == level;
            if touches {
                self.pending[idx].publish(publisher);
                if self.pending[idx].is_drained() {
                    self.pending.remove(idx);
                    continue;
                }
            }
            idx += 1;
        }
    }

    /// Returns every unattempted departure owed under the exact source `LevelLifetime`.
    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub(in crate::game) fn len(&self) -> usize {
        self.next_drain.len()
    }

    #[allow(dead_code)]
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
        reserved: &FxHashSet<EntityId>, // LOOKUP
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
    let mut reserved_uuids: FxHashSet<u128> = FxHashSet::default(); // LOOKUP
    let mut reserved_ids: FxHashSet<EntityId> = FxHashSet::default(); // LOOKUP
    let mut reserved_player_bodies: FxHashSet<PlayerBody> = FxHashSet::default(); // LOOKUP
    let mut reserved_player_keys: FxHashSet<PlayerKey> = FxHashSet::default(); // LOOKUP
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
                let mut dest_cold = match src_cold.random.clone() {
                    Some(random) => ColdBase::with_random_and_tags(random, state.tags().clone()),
                    None => ColdBase::with_tags(state.tags().clone()),
                };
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
                if let Some(src_cold) = operand.source.cold(key) {
                    dest_cold.retained = src_cold
                        .retained
                        .iter()
                        .map(|branch| clone_retained_branch(branch, Some((src_base.id, dest_id))))
                        .collect();
                }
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
                        synced: *src_base.synced(),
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
                let Some((
                    src_pose,
                    src_synced,
                    src_health,
                    src_score,
                    src_portal_cooldown,
                    src_tags,
                    src_name,
                    src_nbt,
                    src_retained,
                )) = operand.source.player_body(source_body).map(|src_player| {
                    (
                        Pose {
                            position: src_player.position(),
                            rotation: [src_player.yaw(), src_player.pitch()],
                        },
                        *src_player.synced_base(),
                        src_player.health(),
                        src_player.score(),
                        src_player.portal_cooldown(),
                        src_player.cold().tags().clone(),
                        src_player.cold().custom_name.clone(),
                        src_player.cold().unknown_nbt.clone(),
                        src_player
                            .cold()
                            .retained
                            .iter()
                            .map(|branch| clone_retained_branch(branch, None))
                            .collect::<Vec<_>>(),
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
                saved.insert(JavaString::from("Air"), Tag::Int(src_synced.air));
                saved.insert(JavaString::from("Health"), Tag::Float(src_health.to_bits()));
                saved.insert(JavaString::from("Score"), Tag::Int(src_score));
                let state = TransferredState::capture(scope, saved, &src_tags);
                let mut dest_cold = ColdBase::for_player();
                dest_cold.load_initial_tags(state.tags().iter().cloned());
                dest_cold.custom_name = src_name;
                dest_cold.unknown_nbt = src_nbt;
                dest_cold.retained = src_retained;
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
                        synced: src_synced,
                        score: src_score,
                        portal_cooldown: src_portal_cooldown,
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

/// Single reversible settlement boundary over both entity stores, player-record homes, and staged transit packets.
struct TransferSettlement<'a, 't> {
    tx: Option<ServerTransferEdit<'a>>,
    transit: &'a mut (dyn PlayerRecordTransit + 't),
    player_undos: Vec<PlayerTransitUndo>,
    staged_outbox: Vec<StagedTransitPackets>,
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
            staged_outbox: Vec::new(),
        }
    }

    fn tx(&mut self) -> &mut ServerTransferEdit<'a> {
        self.tx.as_mut().expect("settlement still open")
    }

    fn settle_player(&mut self, mut ticket: PlayerTransitTicket) {
        let prior_home = self
            .transit
            .record_home(ticket.source_body.key)
            .expect("admitted player record must exist before settlement");
        let packets = std::mem::take(&mut ticket.packets);
        self.staged_outbox.push(StagedTransitPackets {
            conn: ticket.conn,
            source_body: ticket.source_body,
            dest_body: ticket.dest_body,
            packets,
        });
        self.player_undos.push(PlayerTransitUndo {
            key: ticket.source_body.key,
            prior_home,
        });
        self.transit.settle_player_transit(ticket);
    }

    fn commit_into(
        mut self,
        ledger: &mut TransferPublicationLedger,
        from_pin: LevelPin,
        to_pin: LevelPin,
        nodes: Vec<CommittedNode>,
        commit_order: Vec<CommitStep>,
        excluded: Vec<(u16, TransferRefusal)>,
    ) {
        let from_lifetime = from_pin.lifetime();
        let to_lifetime = to_pin.lifetime();
        ledger.reserve(1);
        let tx = self.tx.take().expect("settlement commits once");
        let effects = tx.commit();
        self.player_undos.clear();
        let transit_outbox = std::mem::take(&mut self.staged_outbox);
        ledger.push(CommittedTransfer {
            from_lifetime,
            to_lifetime,
            from_pin: Some(from_pin),
            to_pin: Some(to_pin),
            nodes,
            commit_order,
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
        });
    }
}

impl Drop for TransferSettlement<'_, '_> {
    fn drop(&mut self) {
        if self.tx.is_some() {
            self.staged_outbox.clear();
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
            let mut dest_edit = ctx.settlement.tx().dest_edit();
            let new_key = dest_edit
                .spawn_with_body_and_parts(
                    prepared.base,
                    prepared.cold,
                    prepared.bounds,
                    prepared.body,
                    &prepared.part_ids,
                    prepared.ticking,
                )
                .expect("certified destination entity spawn cannot clash");
            apply_synced_base(
                &mut dest_edit,
                ServerOccupant::Entity(new_key),
                prepared.synced,
            );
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
            {
                let mut dest_edit = ctx.settlement.tx().dest_edit();
                dest_edit
                    .register_player_body(dst_body, prepared.body)
                    .expect("certified destination player body cannot clash");
                apply_synced_base(
                    &mut dest_edit,
                    ServerOccupant::Player(dst_body),
                    prepared.synced,
                );
                if let Some(mut slots) = dest_edit.synced(ServerOccupant::Player(dst_body))
                    && let Some(mut view) = slots.view::<PlayerC>()
                {
                    let _ = view.set(PlayerC::DATA_SCORE_ID, prepared.score);
                }
                if let Some(mut live) = dest_edit.player_live(dst_body) {
                    live.set_portal_cooldown(prepared.portal_cooldown);
                }
            }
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

/// Applies the certified mixed-tree commit atomically in vanilla post-order and installs its effects directly into `ledger`.
pub(in crate::game) fn commit(
    operand: &mut TransferCommitOperand<'_>,
    _scope: &AdmissionScope<'_>,
    admitted: AdmittedTransfer,
    ledger: &mut TransferPublicationLedger,
) {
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
    let committed_nodes: Vec<CommittedNode> = ctx
        .committed
        .into_iter()
        .map(|slot| slot.expect("every admitted node commits"))
        .collect();
    ctx.settlement.commit_into(
        ledger,
        from_pin,
        to_pin,
        committed_nodes,
        ctx.commit_order,
        excluded,
    );
}

/// Executes admission and commit inside one callback-free scope, installing committed effects directly into `ledger`.
pub(in crate::game) fn admit_and_commit(
    operand: &mut TransferCommitOperand<'_>,
    plan: TransferPlan,
    ledger: &mut TransferPublicationLedger,
) -> Result<(), (TransferPlan, TransferRefusal)> {
    let scope = AdmissionScope::open();
    let admitted = admit(operand, &scope, plan)?;
    commit(operand, &scope, admitted, ledger);
    Ok(())
}

/// Outer turn host: stages, runs vetoes, lends a concrete callback-free commit operand, and publishes.
pub(in crate::game) trait TransferOuterSteps {
    fn open_scopes(&self) -> OpenScopes;

    /// Resolves the root exactly and pins both exact level lifetimes; `None` drops a stale root or retired level.
    fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan>;

    /// Fires every veto with no borrows; intents raised here wait for the next drain pass.
    fn veto(&mut self, plan: &mut TransferPlan, queue: &mut PublishQueue<'_>)
    -> TransferVetoResult;

    /// Callback-free sync of side-table pose into the source store before admission.
    fn sync_before_commit(&mut self, _plan: &TransferPlan) {}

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

    #[allow(dead_code)]
    pub(in crate::game) fn len(&self) -> usize {
        self.current_drain.len() + self.next_drain.len()
    }

    #[allow(dead_code)]
    pub(in crate::game) fn current_len(&self) -> usize {
        self.current_drain.len()
    }

    #[allow(dead_code)]
    pub(in crate::game) fn next_len(&self) -> usize {
        self.next_drain.len()
    }

    #[allow(dead_code)]
    pub(in crate::game) fn publications(&self) -> &TransferPublicationLedger {
        &self.publications
    }

    #[allow(dead_code)]
    pub(in crate::game) fn publications_mut(&mut self) -> &mut TransferPublicationLedger {
        &mut self.publications
    }

    /// Takes every intent raised into this boundary, in raise order, for a drain that owns another boundary.
    pub(in crate::game) fn take_raised(&mut self) -> Vec<TransferIntent> {
        let mut raised: Vec<TransferIntent> = self.current_drain.drain(..).collect();
        raised.extend(self.next_drain.drain(..));
        raised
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
        steps.sync_before_commit(&plan);
        let from = plan.from.lifetime();
        let to = plan.to.lifetime();
        let result = match steps.commit_operand(from, to) {
            Some(mut operand) => admit_and_commit(&mut operand, plan, &mut self.publications),
            None => Err((plan, TransferRefusal::LevelRetired)),
        };
        if let Err((plan, why)) = result {
            steps.release(plan, why);
            return TransferOutcome::Refused { root, why };
        }
        self.drain_publications(steps);
        TransferOutcome::Completed { root }
    }
}

macro_rules! level_body_moves {
    ($($field:ident: $body:ty => $family:ident,)*) => {
        /// One family body lifted out of its source column between a transfer's commit and its publication.
        enum MovedBody {
            $($family(Box<$body>),)*
        }

        impl MovedBody {
            fn take(bodies: &mut LevelBodies, family: Family, key: EntityKey) -> Option<Self> {
                match family {
                    $(Family::$family => bodies.$field.remove(key).map(|body| Self::$family(Box::new(body))),)*
                }
            }

            fn put(self, bodies: &mut LevelBodies, key: EntityKey) {
                match self {
                    $(Self::$family(body) => {
                        bodies.$field.insert(key, *body);
                    })*
                }
            }
        }
    };
}

level_body_moves! {
    mobs: sunrise_sim::mobs::Mob => Mob,
    items: sunrise_sim::entities::ItemEntity => Item,
    orbs: sunrise_sim::entities::ExperienceOrb => Orb,
    projectiles: sunrise_sim::projectiles::Projectile => Projectile,
    tridents: sunrise_sim::thrown_trident::ThrownTrident => Trident,
    rockets: sunrise_gameplay_common::game::fireworks::Rocket => Rocket,
    tnts: sunrise_gameplay_common::game::tnt_common::PrimedTnt => Tnt,
    falling: sunrise_gameplay_common::game::FallingBlock => Falling,
    boats: sunrise_gameplay_common::game::boats_common::Boat => Boat,
    carts: sunrise_gameplay_common::game::minecarts::Minecart => Cart,
    armor_stands: sunrise_sim::entities::ArmorStand => ArmorStand,
    item_frames: sunrise_sim::entities::ItemFrame => ItemFrame,
    paintings: sunrise_sim::entities::Painting => Painting,
    cushions: sunrise_sim::entities::Cushion => Cushion,
    knots: sunrise_gameplay_common::leash_knot::Knot => Knot,
    eyes: sunrise_gameplay_common::game::end_state::EyeOfEnder => EyeOfEnder,
    hooks: sunrise_gameplay_common::game::fishing_common::Hook => Hook,
    bolts: sunrise_gameplay_common::game::lightning_common::Bolt => Bolt,
    crystals: sunrise_gameplay_common::game::dragon_common::Crystal => Crystal,
    fangs: sunrise_gameplay_common::game::fangs_common::Fangs => Fangs,
    ominous_spawners: sunrise_gameplay_common::game::ominous_item_spawner_common::OminousItemSpawner => OminousSpawner,
    clouds: sunrise_gameplay_common::game::dragon_common::Breath => Cloud,
    dragons: sunrise_gameplay_common::game::dragon_common::Dragon => Dragon,
    others: sunrise_gameplay_common::game::commands_common::OtherEntity => Other,
    general: sunrise_gameplay_common::game::general::GeneralRow => General,
}

/// One open level's entity parts a transfer settles: the store, the family bodies and the portal states.
struct LevelSide<'a> {
    store: &'a mut EntityStore<ServerOccupant>,
    bodies: &'a mut LevelBodies,
    portals: &'a mut PortalLevelState,
}

/// The dimension holding exactly `lifetime`, installed or parked.
fn dim_of(levels: &Levels, lp: &ServerTurn, lifetime: LevelLifetime) -> Option<Dim> {
    if lp.common.lv.store.lifetime() == lifetime {
        return Some(lp.common.lv.dim());
    }
    levels
        .parked_level_by_instance(lifetime.instance)
        .filter(|(common, _)| common.store.lifetime() == lifetime)
        .map(|(common, _)| common.dim())
}

/// The parts of the level holding exactly `lifetime`, from the turn when it is installed.
fn level_side<'a>(
    levels: &'a mut Levels,
    lp: &'a mut ServerTurn,
    lifetime: LevelLifetime,
) -> Option<LevelSide<'a>> {
    if lp.common.lv.store.lifetime() == lifetime {
        let lv = &mut lp.common.lv;
        return Some(LevelSide {
            store: &mut lv.store,
            bodies: &mut lv.bodies,
            portals: &mut lp.lv.portal_states,
        });
    }
    let dim = dim_of(levels, lp, lifetime)?;
    let record = levels.home_mut(dim)?;
    if record.common.store.lifetime() != lifetime {
        return None;
    }
    let common = &mut *record.common;
    Some(LevelSide {
        store: &mut common.store,
        bodies: &mut common.bodies,
        portals: &mut record.server.portal_states,
    })
}

/// Runs `f` with `dim`'s level in place, entering it when the turn holds another.
fn in_level<'g, R>(
    game: &mut ServerGame<'g>,
    lp: &mut ServerTurn,
    dim: Dim,
    f: impl FnOnce(&mut ServerGame<'g>, &mut ServerTurn) -> R,
) -> Option<R> {
    if lp.common.lv.dim() == dim {
        return Some(f(game, lp));
    }
    let level = LevelId::loaded(lp, game, dim)?;
    game.run_in_level(lp, level, f).ok()
}

impl ServerGame<'_> {
    /// Raises a cross-level move of `intent.root`; only the outer boundary (`drain_transfers`) stages it.
    pub(in crate::game) fn request_transfer(
        &mut self,
        _lp: &mut ServerTurn,
        intent: TransferIntent,
    ) {
        self.transfer_boundary_mut().raise(intent);
    }

    /// The one outer transfer boundary: after `ActorScope::finish` returns or at a root turn's apply, with no scope open.
    pub(in crate::game) fn drain_transfers(&mut self, lp: &mut ServerTurn) {
        if self.server.levels.0.transfer_boundary().is_empty() {
            return;
        }
        let mut boundary = self.server.levels.0.take_transfer_boundary();
        let outcomes = boundary.drain_at_outer_boundary(&mut GameTransferSteps {
            game: self,
            lp,
            staging: None,
        });
        for intent in self.transfer_boundary_mut().take_raised() {
            boundary.raise_for_next_drain(intent);
        }
        self.server.levels.0.restore_transfer_boundary(boundary);
        for outcome in outcomes {
            if let TransferOutcome::Dropped { root } | TransferOutcome::Refused { root, .. } =
                outcome
            {
                self.server.portals.forget_transfer(root);
            }
        }
    }
}

/// The game as the transfer boundary's outer host: it stages, fires vetoes, lends the commit operand and publishes.
struct GameTransferSteps<'s, 'g> {
    game: &'s mut ServerGame<'g>,
    lp: &'s mut ServerTurn,
    staging: Option<TransferIntent>,
}

impl GameTransferSteps<'_, '_> {
    /// Moves every intent a callback raised outside the lent boundary into its next drain.
    fn forward_raised(&mut self, queue: &mut PublishQueue<'_>) {
        for intent in self.game.transfer_boundary_mut().take_raised() {
            queue.raise(intent);
        }
    }

    /// Callback-free settlement of what lives beside the store: family bodies, portal cooldowns and the root's arrival motion; returns each arrival's taken runtime state by its new id.
    fn settle(&mut self, committed: &CommittedTransfer) -> Vec<(u32, TransferredEntityState)> {
        let (from, to) = (committed.from(), committed.to());
        let mut moves: Vec<(EntityKey, EntityKey, u32, Option<u32>, Family, u16)> = Vec::new();
        {
            let Some(dest) = level_side(&mut self.game.server.levels.0, self.lp, to) else {
                return Vec::new();
            };
            for node in committed.nodes() {
                let (
                    ServerOccupant::Entity(src),
                    ServerOccupant::Entity(dst),
                    ActorRef::Entity(old),
                ) = (node.source_occupant, node.dest_occupant, node.source_actor)
                else {
                    continue;
                };
                let Some(family) = dest
                    .store
                    .base(dst)
                    .and_then(|base| store_family(base.kind))
                else {
                    continue;
                };
                moves.push((
                    src,
                    dst,
                    old.get(),
                    node.dest_id.map(EntityId::get),
                    family,
                    node.plan_index,
                ));
            }
        }
        let carried: Vec<Option<i32>> = moves
            .iter()
            .map(|&(_, _, old, ..)| self.game.server.portals.carried_cooldown.remove(&old))
            .collect();
        let taken = if moves.is_empty() {
            Vec::new()
        } else {
            dim_of(&self.game.server.levels.0, self.lp, from)
                .and_then(|dim| {
                    in_level(self.game, self.lp, dim, |g, lp| {
                        moves
                            .iter()
                            .map(|&(_, _, old, ..)| g.take_transferred_entity_state(lp, old))
                            .collect()
                    })
                })
                .unwrap_or_default()
        };
        let mut lifted = Vec::with_capacity(moves.len());
        if let Some(source) = level_side(&mut self.game.server.levels.0, self.lp, from) {
            for (&(src, _, old, _, family, _), carried) in moves.iter().zip(carried) {
                let left = source.portals.entities.remove(&old).map(|s| s.cooldown);
                lifted.push((
                    MovedBody::take(source.bodies, family, src),
                    carried.or(left),
                ));
            }
        } else {
            log::error!("transfer source {from:?} closed before its bodies settled");
            return Vec::new();
        }
        let root = committed
            .nodes()
            .iter()
            .find(|node| node.plan_index == 0)
            .map(|node| node.source_actor);
        let arrival = root.and_then(|root| self.game.server.portals.take_arrival_effects(root));
        let mut root_dest = None;
        {
            let Some(dest) = level_side(&mut self.game.server.levels.0, self.lp, to) else {
                log::error!("transfer destination {to:?} closed before its bodies settled");
                return Vec::new();
            };
            for (&(_, dst, _, new, family, plan_index), (body, cooldown)) in
                moves.iter().zip(lifted)
            {
                if let Some(body) = body {
                    body.put(dest.bodies, dst);
                }
                if let Some(base) = dest.store.base(dst) {
                    sync_settled_body_shadows(dest.bodies, family, dst, base);
                }
                if let (Some(new), Some(cooldown)) = (new, cooldown.filter(|&c| c != 0)) {
                    dest.portals.entities.insert(
                        new,
                        sunrise_sim::nether_portal::PortalState {
                            cooldown,
                            process: None,
                        },
                    );
                }
                // PrimedTnt.teleport: every TNT that changes level, by portal, command or mod, used a portal.
                if let Some(tnt) = dest.bodies.tnts.get_mut(dst) {
                    tnt.used_portal = true;
                }
                if plan_index == 0 {
                    root_dest = Some(dst);
                }
            }
        }
        let arrivals: Vec<(u32, TransferredEntityState)> = moves
            .iter()
            .zip(taken)
            .filter_map(|(&(_, _, _, new, ..), state)| Some((new?, state)))
            .collect();
        let (Some(arrival), Some(dst), Some(pin)) = (arrival, root_dest, committed.to_pin()) else {
            return arrivals;
        };
        if matches!(arrival.motion, ArrivalMotion::Keep) {
            return arrivals;
        }
        let pin = pin.clone();
        let state = &mut self.game.server;
        let Some(parts) = state
            .levels
            .0
            .commit_parts(&mut self.lp.common.lv.store, from, to)
        else {
            return arrivals;
        };
        let mut edit = parts.dest.edit_server_direct(parts.directory, pin);
        let new_velocity = edit.turn_view(dst).map(|(mut actor, _)| {
            let velocity = actor.base().velocity;
            let next = match arrival.motion {
                ArrivalMotion::Keep => velocity,
                ArrivalMotion::Turn(degrees) => rotate_y(velocity, -degrees),
                ArrivalMotion::Set(motion) => motion,
            };
            actor.set_velocity(next);
            next
        });
        drop(edit);
        if let Some(vel) = new_velocity
            && let Some(dest) = level_side(&mut self.game.server.levels.0, self.lp, to)
        {
            if let Some(c) = dest.bodies.clouds.get_mut(dst) {
                c.motion = [vel.x, vel.y, vel.z];
            } else if let Some(d) = dest.bodies.dragons.get_mut(dst) {
                d.velocity = vel;
            }
        }
        arrivals
    }
}

impl TransferOuterSteps for GameTransferSteps<'_, '_> {
    fn open_scopes(&self) -> OpenScopes {
        self.game.open_scopes(self.lp)
    }

    fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan> {
        self.staging = Some(*intent);
        let levels = &self.game.server.levels.0;
        let (instance, occupant) = match intent.root {
            ActorRef::Entity(id) => match levels.directory().resolve(id)? {
                ServerTarget::Entity(entry) => (entry.level, entry.occupant),
                ServerTarget::Part(_) => return None,
            },
            ActorRef::Player(body) => {
                let home = levels
                    .player_homes()
                    .home(body.key)
                    .filter(|home| home.body == body)?;
                (home.level, ServerOccupant::Player(body))
            }
            ActorRef::Part { .. } => return None,
        };
        let from = levels.lives().lifetime(instance)?;
        if from.instance == intent.to.instance {
            return None;
        }
        let from_pin = levels.pin_lifetime(from).ok()?;
        let to_pin = levels.pin_lifetime(intent.to).ok()?;
        let players_to_sync: SmallVec<
            [(
                PlayerBody,
                crate::game::server_side::player_server::PlayerStoreSync,
            ); 2],
        > = {
            let source = if self.lp.common.lv.store.lifetime() == from {
                &self.lp.common.lv.store
            } else {
                levels
                    .parked_stores()
                    .find(|store| store.lifetime() == from)?
            };
            let mut stack: SmallVec<[ServerOccupant; 4]> = SmallVec::new();
            let mut out = SmallVec::new();
            stack.push(occupant);
            while let Some(cur) = stack.pop() {
                if let ServerOccupant::Player(body) = cur
                    && let Some(sync) = self.game.capture_player_sync_for(self.lp, source, body)
                {
                    out.push((body, sync));
                }
                for &child in source.riding().passengers_of(cur) {
                    stack.push(child);
                }
            }
            out
        };
        if !players_to_sync.is_empty()
            && let Some(parts) = self.game.server.levels.0.commit_parts(
                &mut self.lp.common.lv.store,
                from,
                intent.to,
            )
        {
            let mut edit = parts
                .source
                .edit_server_direct(parts.directory, from_pin.clone());
            for (body, sync) in players_to_sync {
                ServerGame::apply_player_store_sync(&mut edit, body, sync);
            }
        }
        let levels = &self.game.server.levels.0;
        let source = if self.lp.common.lv.store.lifetime() == from {
            &self.lp.common.lv.store
        } else {
            levels
                .parked_stores()
                .find(|store| store.lifetime() == from)?
        };
        TransferPlan::stage_tree(from_pin, to_pin, source, intent.root, occupant, intent.at)
    }

    fn veto(
        &mut self,
        plan: &mut TransferPlan,
        queue: &mut PublishQueue<'_>,
    ) -> TransferVetoResult {
        let levels = &self.game.server.levels.0;
        let (Some(from), Some(to)) = (
            dim_of(levels, self.lp, plan.from.lifetime()),
            dim_of(levels, self.lp, plan.to.lifetime()),
        ) else {
            return TransferVetoResult::Vetoed;
        };
        let root = plan.nodes[0].actor;
        let cause = self
            .game
            .server
            .portals
            .travel_cause(root)
            .or_else(|| {
                self.staging
                    .map(|intent| TravelCause::of_transfer(intent.cause))
            })
            .unwrap_or(TravelCause::Teleport);
        let actors: Vec<ActorRef> = plan.nodes.iter().map(|node| node.actor).collect();
        for (index, actor) in actors.into_iter().enumerate() {
            let index = index as u16;
            if !plan.is_included(index) {
                continue;
            }
            let allowed = match actor {
                ActorRef::Entity(id) => {
                    (index == 0 && self.game.server.portals.root_asked(root))
                        || in_level(self.game, self.lp, from, |g, lp| {
                            g.travel_veto(lp, id.get(), to, cause)
                        }) == Some(true)
                }
                ActorRef::Player(_) | ActorRef::Part { .. } => {
                    plan.exclude(index, TransferRefusal::TransitRefused);
                    continue;
                }
            };
            if !allowed {
                if index == 0 {
                    self.forward_raised(queue);
                    return TransferVetoResult::Vetoed;
                }
                plan.exclude(index, TransferRefusal::Vetoed);
            }
        }
        self.forward_raised(queue);
        TransferVetoResult::Allow
    }

    fn sync_before_commit(&mut self, plan: &TransferPlan) {
        let from = plan.from.lifetime();
        let to = plan.to.lifetime();
        let players_to_sync: SmallVec<
            [(
                PlayerBody,
                crate::game::server_side::player_server::PlayerStoreSync,
            ); 2],
        > = {
            let levels = &self.game.server.levels.0;
            let source = if self.lp.common.lv.store.lifetime() == from {
                Some(&self.lp.common.lv.store)
            } else {
                levels
                    .parked_stores()
                    .find(|store| store.lifetime() == from)
            };
            let Some(source) = source else {
                return;
            };
            plan.included()
                .filter_map(|(_, node)| {
                    let ServerOccupant::Player(body) = node.occupant else {
                        return None;
                    };
                    let sync = self.game.capture_player_sync_for(self.lp, source, body)?;
                    Some((body, sync))
                })
                .collect()
        };
        let rotations: Vec<(EntityKey, [f32; 2])> = {
            let Some(source) = level_side(&mut self.game.server.levels.0, self.lp, from) else {
                return;
            };
            plan.included()
                .filter_map(|(_, node)| {
                    let ServerOccupant::Entity(key) = node.occupant else {
                        return None;
                    };
                    let row = source.bodies.general.get(key)?;
                    Some((key, row.rotation))
                })
                .collect()
        };
        if rotations.is_empty() && players_to_sync.is_empty() {
            return;
        }
        let state = &mut self.game.server;
        let Some(parts) = state
            .levels
            .0
            .commit_parts(&mut self.lp.common.lv.store, from, to)
        else {
            return;
        };
        let mut edit = parts
            .source
            .edit_server_direct(parts.directory, plan.from.clone());
        for (key, [yaw, pitch]) in rotations {
            if let Some((mut actor, _)) = edit.turn_view(key) {
                actor.set_rotation(yaw, pitch);
            }
        }
        for (body, sync) in players_to_sync {
            ServerGame::apply_player_store_sync(&mut edit, body, sync);
        }
    }

    fn commit_operand(
        &mut self,
        from: LevelLifetime,
        to: LevelLifetime,
    ) -> Option<TransferCommitOperand<'_>> {
        let state = &mut self.game.server;
        let parts = state
            .levels
            .0
            .commit_parts(&mut self.lp.common.lv.store, from, to)?;
        Some(TransferCommitOperand::new(
            parts.source,
            parts.dest,
            parts.directory,
            parts.lives,
            parts.homes,
            &mut state.next_entity,
        ))
    }

    fn publish(&mut self, committed: &mut CommittedTransfer, queue: &mut PublishQueue<'_>) {
        let arrivals = self.settle(committed);
        let levels = &self.game.server.levels.0;
        let (from, to) = (committed.from(), committed.to());
        let (from_dim, to_dim) = (dim_of(levels, self.lp, from), dim_of(levels, self.lp, to));
        committed.publish(&mut GamePublisher {
            game: &mut *self.game,
            lp: &mut *self.lp,
            from,
            to,
            from_dim,
            to_dim,
            arrivals,
        });
        self.forward_raised(queue);
    }

    fn release(&mut self, plan: TransferPlan, why: TransferRefusal) {
        if let Some(root) = plan.nodes.first() {
            log::debug!("transfer of {:?} refused: {why:?}", root.actor);
            self.game.server.portals.forget_transfer(root.actor);
        }
    }
}

/// Delivers one committed transfer's effects to the game in §6.5 order while the ledger holds both pins.
struct GamePublisher<'s, 'g> {
    game: &'s mut ServerGame<'g>,
    lp: &'s mut ServerTurn,
    from: LevelLifetime,
    to: LevelLifetime,
    from_dim: Option<Dim>,
    to_dim: Option<Dim>,
    /// Each arrival's runtime state taken at settlement, by its new id, installed once its fresh copy is constructed.
    arrivals: Vec<(u32, TransferredEntityState)>,
}

impl TransferPublisher for GamePublisher<'_, '_> {
    fn deliver_transit_packets(&mut self, packets: &[StagedTransitPackets]) {
        debug_assert!(
            packets.is_empty(),
            "player nodes change level on their own trip and are excluded at veto"
        );
    }

    fn deliver_notices(
        &mut self,
        source: &[Notice<ServerOccupant>],
        dest: &[Notice<ServerOccupant>],
    ) {
        for (lifetime, notices) in [(self.from, source), (self.to, dest)] {
            if notices.is_empty() {
                continue;
            }
            let Some(side) = level_side(&mut self.game.server.levels.0, self.lp, lifetime) else {
                continue;
            };
            for &notice in notices {
                side.store.notices_mut().push_released(notice);
            }
        }
    }

    #[cfg_attr(not(feature = "state-digest"), allow(unused_variables))]
    fn deliver_departures(&mut self, departures: &[DepartureEvent]) {
        for &departure in departures {
            let record = departure.record();
            if let Some(dim) = self.from_dim {
                crate::game::record_departure!(
                    dim,
                    record.id.get(),
                    sunrise_gameplay_common::game::native_entity_refs_common::store_kind_id(
                        record.kind
                    )
                    .unwrap_or_default(),
                    Some("changed_dimension")
                );
            }
            if let Some(side) = level_side(&mut self.game.server.levels.0, self.lp, self.from) {
                side.store.departures_mut().stage(departure);
                side.store.departures_mut().release_at_root_commit();
            }
        }
    }

    fn post_teleport(&mut self, committed: &[CommittedNode]) {
        let Some(dim) = self.to_dim else {
            return;
        };
        for node in committed {
            self.arrive(dim, node);
            self.remount_root(dim, node);
            // ItemEntity.teleport: the arrived item merges with its new neighbours before it ticks there.
            if let ServerOccupant::Entity(key) = node.dest_occupant {
                in_level(self.game, self.lp, dim, |g, lp| {
                    if lp.common.lv.bodies.items.get(key).is_some() {
                        g.merge_item_neighbours(lp, key, false);
                    }
                });
            }
        }
    }
}

impl GamePublisher<'_, '_> {
    /// Cross-dimension arrival for one entity: construct the copy, restore the traveller's state, and join the destination level.
    fn arrive(&mut self, dim: Dim, node: &CommittedNode) {
        let (ServerOccupant::Entity(key), Some(new)) = (node.dest_occupant, node.dest_id) else {
            return;
        };
        let new = new.get();
        let state = self
            .arrivals
            .iter()
            .position(|&(id, _)| id == new)
            .map(|index| self.arrivals.swap_remove(index).1);
        in_level(self.game, self.lp, dim, |g, lp| {
            let Some((kind, family)) = lp
                .common
                .lv
                .store
                .base(key)
                .and_then(|base| Some((store_kind_id(base.kind)?, store_family(base.kind)?)))
            else {
                return;
            };
            // Not in the level until it joins: a spawn inside its construction must not announce it first.
            g.common.native_lifecycle.admitting_joins.push(new);
            let constructed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                g.initialize_entity(lp, mod_api::Holder::Entity(new), kind);
            }));
            if let Some(state) = state {
                if let Some(mut built) = g.common.entity_attachments.remove(&new)
                    && built.has_index_binding()
                {
                    built.unbind_index();
                    if let Some(slot) = lp.common.lv.bodies.attachment_lifetime_mut(family, key) {
                        *slot = Default::default();
                    }
                }
                g.adopt_transferred_entity_state(lp, new, state);
            }
            g.common.native_lifecycle.admitting_joins.pop();
            if let Err(payload) = constructed {
                std::panic::resume_unwind(payload);
            }
            g.announce_fresh_join(lp, key, new);
        });
    }

    /// Re-seats the root's server-player riders onto its newly arrived body.
    fn remount_root(&mut self, dim: Dim, node: &CommittedNode) {
        if node.plan_index != 0 {
            return;
        }
        let riders = self.game.server.portals.take_remount(node.source_actor);
        let Some(new) = node.dest_id else {
            return;
        };
        let at = node.dest_pose.position;
        in_level(self.game, self.lp, dim, |g, lp| {
            let chunk = [(at.x.floor() as i32) >> 4, (at.z.floor() as i32) >> 4];
            g.native_entities_load(lp, dim.id(), chunk, 1);
            let Some(epoch) = g.common.native_lifecycle.epoch() else {
                return;
            };
            let vehicle = mod_api::EntityRef::new(epoch, new, mod_api::Incarnation::ENTITY);
            for conn in riders {
                let Some(rider) = g
                    .server
                    .lan
                    .as_ref()
                    .and_then(|host| host.hub.guest(conn))
                    .and_then(|guest| {
                        let id = mod_api::EntityId::new(u32::try_from(guest.entity_id).ok()?)?;
                        Some(mod_api::EntityRef::new(
                            epoch,
                            id,
                            mod_api::Incarnation::ENTITY,
                        ))
                    })
                else {
                    continue;
                };
                if let Err(refusal) = g.entity_start_riding(lp, rider, vehicle, true) {
                    log::warn!("rider {conn} could not board its vehicle again: {refusal:?}");
                }
            }
        });
    }
}
