//! P3 riding and transfer, P9 server authority and K14 server turn capabilities, over local adapters.
#[cfg(test)]
mod tests {
    use super::super::actors::{ActorRef, ActorResolveError, Actors, Located};
    use super::super::server_facts::ServerFacts;
    use super::super::transfer::{
        AdmissionScope, AdmittedNode, AdmittedTransfer, NodeKind, OpenScopes, PlanNode,
        PublishQueue, RelativePose, TransferBoundary, TransferCause, TransferCommitHost,
        TransferIntent, TransferOutcome, TransferOuterSteps, TransferPlan, TransferRefusal,
        TransferVetoResult, TransferredState, admit_and_commit, rebuild_tags_for_restore_from,
    };
    use crate::teleport_transition::{Pose, Transition};
    use mod_api::__private::entity_types as vt;
    use mod_api::{EntityId, EntityTypeKey, PlayerRecord};
    use std::collections::{HashMap, HashSet};
    use std::num::NonZeroU32;
    use sunrise_core::LevelKey;
    use sunrise_core::geometry::{Aabb, Vec3};
    use sunrise_core::java_hash_set::JavaHashSet;
    use sunrise_core::nbt::{Compound, JavaString, Tag};
    use sunrise_core::position::BlockPos;
    use sunrise_items::items::ItemStack;
    use sunrise_sim::lan::PlayerKey;
    use sunrise_sim::lan::player_record::{BodyGuard, PlayerBody};
    use sunrise_sim::store::base::{DEFAULT_MAX_AIR, EntityBase};
    use sunrise_sim::store::classes_generated::{LivingEntityC, kind_spec};
    use sunrise_sim::store::cold::ColdBase;
    use sunrise_sim::store::entity_store::{EntityStore, FamilyBody, PlayerSyncedBody};
    use sunrise_sim::store::key::EntityKey;
    use sunrise_sim::store::level_lifetime::{
        CloseRefused, LevelInstance, LevelLifetime, LevelLives, LevelPin, LevelRegistryPin, PinMiss,
    };
    use sunrise_sim::store::occupant::ServerOccupant;
    use sunrise_sim::store::riding::{RideRefusal, RideRules, RideUndo, RidingGraph};
    use sunrise_sim::store::riding_authority::{
        ControlFacts, MoveFacts, MoveSim, MoveSimRule, Side, can_simulate_movement, move_sim,
    };
    use sunrise_sim::store::sim_caps::{
        ClientSide, LocalFx, Retire, RetireReason, ServerOutcomes, ServerSide, TurnCx, WorldRead,
    };
    use sunrise_sim::store::synced::types::Changed;

    type Store = EntityStore<ServerOccupant>;
    type Plan = TransferPlan<LevelPin, ()>;
    type Admission = Result<AdmittedTransfer<(), Reservation>, (Plan, TransferRefusal)>;

    fn ent(slot: u32) -> ServerOccupant {
        ServerOccupant::Entity(EntityKey::from_parts(slot, 1))
    }

    fn ent_gen(slot: u32, generation: u32) -> ServerOccupant {
        ServerOccupant::Entity(EntityKey::from_parts(slot, generation))
    }

    fn body(index: u32, guard: u64) -> PlayerBody {
        PlayerBody {
            key: PlayerKey::from_parts(index, NonZeroU32::MIN),
            guard: BodyGuard::new(guard).unwrap(),
        }
    }

    fn player(index: u32) -> ServerOccupant {
        ServerOccupant::Player(body(index, 1))
    }

    fn js(text: &str) -> JavaString {
        JavaString::from(text)
    }

    fn grown_a_and_p() -> JavaHashSet<JavaString> {
        let mut set = JavaHashSet::default();
        set.extend(["a", "p"].map(js));
        let fillers: Vec<JavaString> = (0..11).map(|i| js(&format!("filler{i}"))).collect();
        set.extend(fillers.iter().cloned());
        for filler in &fillers {
            assert!(set.remove(filler));
        }
        set
    }

    fn order(set: &JavaHashSet<JavaString>) -> Vec<String> {
        set.iter().map(JavaString::to_string_lossy).collect()
    }

    struct Rules {
        side: Side,
        seat_limit: usize,
        can_ride: bool,
        same_level: bool,
        accepts: bool,
    }

    fn rules(side: Side) -> Rules {
        Rules {
            side,
            seat_limit: usize::MAX,
            can_ride: true,
            same_level: true,
            accepts: true,
        }
    }

    impl RideRules<ServerOccupant> for Rules {
        fn side(&self) -> Side {
            self.side
        }

        fn is_player(&self, o: ServerOccupant) -> bool {
            o.player().is_some()
        }

        fn same_level(&self, _rider: ServerOccupant, _vehicle: ServerOccupant) -> bool {
            self.same_level
        }

        fn accepts_passengers(&self, _vehicle: ServerOccupant) -> bool {
            self.accepts
        }

        fn can_ride(&self, _rider: ServerOccupant, _vehicle: ServerOccupant) -> bool {
            self.can_ride
        }

        fn can_add_passenger(
            &self,
            graph: &RidingGraph<ServerOccupant>,
            vehicle: ServerOccupant,
            _rider: ServerOccupant,
        ) -> bool {
            graph.passengers_of(vehicle).len() < self.seat_limit
        }
    }

    #[test]
    fn the_server_seats_a_player_ahead_of_a_non_player_first_passenger() {
        let (boat, mob, first, second) = (ent(1), ent(2), player(0), player(1));
        let mut server = RidingGraph::new();
        let server_rules = rules(Side::Server);
        server
            .start_riding(mob, boat, false, &server_rules)
            .unwrap();
        let undo = server
            .start_riding(first, boat, false, &server_rules)
            .unwrap();
        assert_eq!(
            undo,
            RideUndo {
                rider: first,
                was: None,
                state: None
            }
        );
        assert_eq!(server.passengers_of(boat), [first, mob]);
        assert_eq!(
            (server.seat_of(first), server.seat_of(mob)),
            (Some(0), Some(1))
        );
        server
            .start_riding(second, boat, false, &server_rules)
            .unwrap();
        assert_eq!(server.passengers_of(boat), [first, mob, second]);
        let mut client = RidingGraph::new();
        let client_rules = rules(Side::Client);
        client
            .start_riding(mob, boat, false, &client_rules)
            .unwrap();
        client
            .start_riding(first, boat, false, &client_rules)
            .unwrap();
        assert_eq!(client.passengers_of(boat), [mob, first]);
    }

    #[test]
    fn a_ride_is_refused_for_a_self_a_cycle_a_second_vehicle_or_a_closed_seat() {
        let (a, b, c) = (ent(1), ent(2), ent(3));
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        assert_eq!(
            graph.start_riding(a, a, false, &open),
            Err(RideRefusal::SelfRide)
        );
        graph.start_riding(a, b, false, &open).unwrap();
        graph.start_riding(b, c, false, &open).unwrap();
        assert_eq!(
            graph.start_riding(c, a, false, &open),
            Err(RideRefusal::Cycle)
        );
        assert_eq!(
            graph.start_riding(a, c, false, &open),
            Err(RideRefusal::AlreadyRiding)
        );
        let elsewhere = Rules {
            same_level: false,
            ..rules(Side::Server)
        };
        assert_eq!(
            graph.start_riding(ent(9), a, false, &elsewhere),
            Err(RideRefusal::DifferentLevel)
        );
        let full = Rules {
            seat_limit: 1,
            ..rules(Side::Server)
        };
        assert_eq!(
            graph.start_riding(ent(9), c, false, &full),
            Err(RideRefusal::Disallowed)
        );
        let shy = Rules {
            can_ride: false,
            ..rules(Side::Server)
        };
        assert_eq!(
            graph.start_riding(ent(9), a, false, &shy),
            Err(RideRefusal::Disallowed)
        );
        assert!(graph.start_riding(ent(9), a, true, &shy).is_ok());
        let closed = Rules {
            accepts: false,
            ..rules(Side::Server)
        };
        assert_eq!(
            graph.start_riding(ent(10), a, true, &closed),
            Err(RideRefusal::Disallowed)
        );
    }

    #[test]
    fn a_deep_chain_walks_to_its_root_and_a_ring_through_it_is_a_cycle() {
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        for slot in 2..=200 {
            graph
                .start_riding(ent(slot), ent(slot - 1), false, &open)
                .unwrap();
        }
        assert_eq!(graph.root_of(ent(40)), ent(1));
        assert!(graph.has_indirect_passenger(ent(1), ent(200)));
        assert!(!graph.has_indirect_passenger(ent(200), ent(1)));
        let below = graph.all_passengers_preorder(ent(1));
        assert_eq!((below.len(), below[0], below[198]), (199, ent(2), ent(200)));
        assert_eq!(
            graph.start_riding(ent(1), ent(200), false, &open),
            Err(RideRefusal::Cycle)
        );
    }

    #[test]
    fn a_jump_latch_is_consumed_once_and_dropped_with_the_last_rider_and_undone() {
        let (boat, mob) = (ent(1), ent(2));
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        assert!(!graph.latch_jump(boat, 50));
        graph.start_riding(mob, boat, false, &open).unwrap();
        assert!(!graph.latch_jump(boat, 0));
        assert!(graph.latch_jump(boat, 200));
        assert_eq!(graph.ride_state(boat).pending_jump(), Some(100));
        assert_eq!(graph.take_jump(boat), Some(100));
        assert_eq!(graph.take_jump(boat), None);
        assert!(graph.latch_jump(boat, 50));
        let undo = graph.stop_riding(mob).unwrap();
        assert_eq!(undo.was, Some((boat, 0)));
        assert_eq!(undo.state.unwrap().pending_jump(), Some(50));
        assert_eq!(graph.ride_state(boat).pending_jump(), None);
        graph.undo(undo);
        assert_eq!(graph.vehicle_of(mob), Some(boat));
        assert_eq!(graph.ride_state(boat).pending_jump(), Some(50));
    }

    #[test]
    fn a_controller_dismount_clears_the_latch_while_a_second_rider_stays_and_undo_restores_it() {
        let (boat, first, second) = (ent(1), player(0), player(1));
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        graph.start_riding(first, boat, false, &open).unwrap();
        graph.start_riding(second, boat, false, &open).unwrap();
        assert!(graph.latch_jump(boat, 70));
        let undo = graph.stop_riding(first).unwrap();
        assert_eq!(undo.was, Some((boat, 0)));
        assert_eq!(undo.state.unwrap().pending_jump(), Some(70));
        assert_eq!(graph.passengers_of(boat), [second]);
        assert_eq!(graph.ride_state(boat).pending_jump(), None);
        graph.undo(undo);
        assert_eq!(graph.passengers_of(boat), [first, second]);
        assert_eq!(graph.ride_state(boat).pending_jump(), Some(70));
        let undo = graph.stop_riding(second).unwrap();
        assert_eq!(undo.state, None);
        assert_eq!(graph.ride_state(boat).pending_jump(), Some(70));
    }

    #[test]
    fn a_player_seated_ahead_of_a_mob_clears_its_latch_and_undo_restores_it() {
        let (boat, mob, rider) = (ent(1), ent(2), player(0));
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        graph.start_riding(mob, boat, false, &open).unwrap();
        assert!(graph.latch_jump(boat, 40));
        let undo = graph.start_riding(rider, boat, false, &open).unwrap();
        assert_eq!(graph.passengers_of(boat), [rider, mob]);
        assert_eq!(undo.state.unwrap().pending_jump(), Some(40));
        assert_eq!(graph.ride_state(boat).pending_jump(), None);
        graph.undo(undo);
        assert_eq!(graph.passengers_of(boat), [mob]);
        assert_eq!(graph.ride_state(boat).pending_jump(), Some(40));
    }

    #[test]
    fn a_replacement_slot_generation_never_inherits_an_edge_of_the_removed_one() {
        let (old_vehicle, old_rider) = (ent_gen(1, 1), ent_gen(2, 1));
        let (new_vehicle, new_rider) = (ent_gen(1, 2), ent_gen(2, 2));
        let open = rules(Side::Server);
        let mut graph = RidingGraph::new();
        graph
            .start_riding(old_rider, old_vehicle, false, &open)
            .unwrap();
        assert_eq!(graph.vehicle_of(new_rider), None);
        assert_eq!(graph.seat_of(new_rider), None);
        assert!(!graph.is_passenger(new_rider));
        assert!(!graph.has_passengers(new_vehicle));
        assert!(graph.passengers_of(new_vehicle).is_empty());
        assert_eq!(graph.root_of(new_rider), new_rider);
        assert!(!graph.has_indirect_passenger(new_vehicle, new_rider));
        assert_eq!(graph.vehicle_of(old_rider), Some(old_vehicle));
        assert_eq!(graph.passengers_of(old_vehicle), [old_rider]);
        graph
            .start_riding(new_rider, new_vehicle, false, &open)
            .unwrap();
        assert_eq!(graph.vehicle_of(new_rider), Some(new_vehicle));
        assert_eq!(graph.passengers_of(new_vehicle), [new_rider]);
        assert_eq!(graph.vehicle_of(old_rider), None);
        assert!(graph.passengers_of(old_vehicle).is_empty());
    }

    #[test]
    fn ejecting_every_passenger_undoes_to_the_exact_seats() {
        let (boat, a, b, c) = (ent(1), ent(2), ent(3), ent(4));
        let open = rules(Side::Client);
        let mut graph = RidingGraph::new();
        for rider in [a, b, c] {
            graph.start_riding(rider, boat, false, &open).unwrap();
        }
        let undos = graph.eject_passengers(boat);
        assert_eq!(undos.iter().map(|u| u.rider).collect::<Vec<_>>(), [c, b, a]);
        assert!(!graph.has_passengers(boat));
        for undo in undos.into_iter().rev() {
            graph.undo(undo);
        }
        assert_eq!(graph.passengers_of(boat), [a, b, c]);
        let detached = graph.detach_all(b);
        assert_eq!(graph.passengers_of(boat), [a, c]);
        for undo in detached.into_iter().rev() {
            graph.undo(undo);
        }
        assert_eq!(graph.passengers_of(boat), [a, b, c]);
    }

    #[derive(Debug, PartialEq)]
    enum Event {
        Stage(ActorRef),
        Veto,
        Admit,
        Commit,
        Publish,
        Release(TransferRefusal),
    }

    struct Reservation {
        uuid: u128,
    }

    struct Committed {
        from: LevelLifetime,
        to: LevelLifetime,
        included: Vec<u16>,
        reserved: Vec<u128>,
        relative: RelativePose,
        saved_health: i32,
        tags: JavaHashSet<JavaString>,
    }

    struct Steps {
        lives: LevelLives,
        overworld: LevelLifetime,
        nether: LevelLifetime,
        scopes: OpenScopes,
        events: Vec<Event>,
        staged_to: Vec<LevelLifetime>,
        pin_misses: Vec<PinMiss>,
        close_probe: Option<LevelInstance>,
        close_result: Option<Result<LevelLifetime, CloseRefused>>,
        stale: HashSet<ActorRef>,
        root_player: bool,
        child: Option<bool>,
        veto_root: bool,
        veto_excludes_child: bool,
        veto_raises: Option<TransferIntent>,
        publish_raises: Option<TransferIntent>,
        veto_claims_uuid: Option<u128>,
        refuse_player_transit: bool,
        vehicle: Pose,
        pose: Pose,
        health: i32,
        tags: JavaHashSet<JavaString>,
        dest: HashSet<u128>,
        completed: Vec<Committed>,
    }

    impl Steps {
        fn new() -> Self {
            let mut lives = LevelLives::default();
            let overworld = lives.open(LevelKey::OVERWORLD);
            let nether = lives.open(LevelKey::NETHER);
            Self {
                lives,
                overworld,
                nether,
                scopes: OpenScopes::default(),
                events: Vec::new(),
                staged_to: Vec::new(),
                pin_misses: Vec::new(),
                close_probe: None,
                close_result: None,
                stale: HashSet::new(),
                root_player: false,
                child: None,
                veto_root: false,
                veto_excludes_child: false,
                veto_raises: None,
                publish_raises: None,
                veto_claims_uuid: None,
                refuse_player_transit: false,
                vehicle: Pose {
                    position: Vec3::new(10.0, 64.0, 10.0),
                    rotation: [90.0, 0.0],
                },
                pose: Pose {
                    position: Vec3::new(11.0, 65.0, 10.0),
                    rotation: [100.0, 30.0],
                },
                health: 20,
                tags: grown_a_and_p(),
                dest: HashSet::new(),
                completed: Vec::new(),
            }
        }

        fn run(&mut self, root: u32) -> Vec<TransferOutcome> {
            let mut boundary = TransferBoundary::default();
            boundary.raise(intent_to(root, self.nether));
            boundary.drain_at_outer_boundary(self)
        }

        fn host(&mut self, from: LevelLifetime, to: LevelLifetime) -> Host<'_> {
            Host {
                lives: &self.lives,
                from,
                to,
                vehicle: self.vehicle,
                pose: self.pose,
                health: self.health,
                tags: &self.tags,
                dest: &mut self.dest,
                refuse_player_transit: self.refuse_player_transit,
                events: &mut self.events,
            }
        }
    }

    fn actor(raw: u32) -> ActorRef {
        ActorRef::Entity(EntityId::new(raw).unwrap())
    }

    fn uuid_of(actor: ActorRef) -> u128 {
        match actor {
            ActorRef::Entity(id) => 1000 + u128::from(id.get()),
            ActorRef::Player(_) | ActorRef::Part { .. } => 0,
        }
    }

    fn at() -> Transition {
        Transition {
            position: Vec3::new(0.0, 64.0, 0.0),
            relative: [false; 3],
            delta: [false; 3],
            rotation: None,
        }
    }

    fn intent_to(root: u32, to: LevelLifetime) -> TransferIntent {
        TransferIntent {
            root: actor(root),
            to,
            at: at(),
            cause: TransferCause::Portal,
        }
    }

    fn kind_of(is_player: bool) -> NodeKind<()> {
        if is_player {
            NodeKind::Player { transit: () }
        } else {
            NodeKind::Entity
        }
    }

    struct Host<'h> {
        lives: &'h LevelLives,
        from: LevelLifetime,
        to: LevelLifetime,
        vehicle: Pose,
        pose: Pose,
        health: i32,
        tags: &'h JavaHashSet<JavaString>,
        dest: &'h mut HashSet<u128>,
        refuse_player_transit: bool,
        events: &'h mut Vec<Event>,
    }

    impl Host<'_> {
        fn is_current(&self, pin: &LevelPin, lent: LevelLifetime) -> bool {
            pin.lifetime() == lent && self.lives.lifetime(pin.instance()) == Some(lent)
        }
    }

    impl TransferCommitHost for Host<'_> {
        type Transit = ();
        type Reservation = Reservation;
        type Committed = Committed;

        fn admit(&mut self, scope: &AdmissionScope<'_>, mut plan: Plan) -> Admission {
            self.events.push(Event::Admit);
            if !self.is_current(&plan.from, self.from) || !self.is_current(&plan.to, self.to) {
                return Err((plan, TransferRefusal::LevelRetired));
            }
            let included: Vec<u16> = plan.included().map(|(index, _)| index).collect();
            for index in included {
                let node = &plan.nodes[usize::from(index)];
                let (who, is_player) = (node.actor, matches!(node.kind, NodeKind::Player { .. }));
                let refusal = if is_player && self.refuse_player_transit {
                    Some(TransferRefusal::TransitRefused)
                } else if self.dest.contains(&uuid_of(who)) {
                    Some(TransferRefusal::UuidOccupied)
                } else {
                    None
                };
                if let Some(why) = refusal {
                    if index == 0 {
                        return Err((plan, why));
                    }
                    plan.exclude(index, why);
                }
            }
            let kept: HashSet<u16> = plan.included().map(|(index, _)| index).collect();
            let TransferPlan {
                from,
                to,
                nodes,
                excluded,
            } = plan;
            let health = self.health;
            let saved = || {
                let mut saved = Compound::new();
                saved.insert(js("Health"), Tag::Int(health));
                saved
            };
            let mut admitted = Vec::new();
            for (index, node) in nodes.into_iter().enumerate() {
                let plan_index = index as u16;
                if !kept.contains(&plan_index) {
                    continue;
                }
                let uuid = uuid_of(node.actor);
                assert!(
                    self.dest.insert(uuid),
                    "admission checked the destination uuid is free"
                );
                admitted.push(AdmittedNode {
                    plan_index,
                    actor: node.actor,
                    parent: node.parent,
                    seat: node.seat,
                    transition: node.transition,
                    relative_pose: Some(RelativePose::capture(scope, self.vehicle, self.pose)),
                    state: Some(TransferredState::capture(scope, saved(), self.tags)),
                    reservation: Reservation { uuid },
                    kind: node.kind,
                });
            }
            Ok(AdmittedTransfer::new(scope, from, to, admitted, excluded))
        }

        fn commit(
            &mut self,
            _scope: &AdmissionScope<'_>,
            admitted: AdmittedTransfer<(), Reservation>,
        ) -> Committed {
            self.events.push(Event::Commit);
            let (from, to, nodes, _excluded) = admitted.into_parts();
            let (from, to) = (from.lifetime(), to.lifetime());
            let mut included = Vec::new();
            let mut reserved = Vec::new();
            let mut root = None;
            for node in nodes {
                included.push(node.plan_index);
                reserved.push(node.reservation.uuid);
                if root.is_none() {
                    root = node.state.zip(node.relative_pose);
                }
            }
            let (state, relative) = root.expect("a committed transfer keeps its root");
            let (saved, tags) = state.into_parts();
            let saved_health = match saved.get(&js("Health")) {
                Some(Tag::Int(health)) => *health,
                other => panic!("the captured payload keeps its health, got {other:?}"),
            };
            Committed {
                from,
                to,
                included,
                reserved,
                relative,
                saved_health,
                tags,
            }
        }
    }

    impl TransferOuterSteps for Steps {
        type Transit = ();
        type Reservation = Reservation;
        type Committed = Committed;
        type CommitHost<'h>
            = Host<'h>
        where
            Self: 'h;

        fn open_scopes(&self) -> OpenScopes {
            self.scopes
        }

        fn stage(&mut self, intent: &TransferIntent) -> Option<Plan> {
            self.events.push(Event::Stage(intent.root));
            self.staged_to.push(intent.to);
            if self.stale.contains(&intent.root) {
                return None;
            }
            let to = match self.lives.pin(intent.to) {
                Ok(pin) => pin,
                Err(miss) => {
                    self.pin_misses.push(miss);
                    return None;
                }
            };
            let from = self.lives.pin(self.overworld).ok()?;
            let mut nodes = vec![PlanNode {
                actor: intent.root,
                parent: None,
                seat: 0,
                transition: intent.at,
                kind: kind_of(self.root_player),
            }];
            if let Some(is_player) = self.child {
                nodes.push(PlanNode {
                    actor: actor(2),
                    parent: Some(0),
                    seat: 0,
                    transition: intent.at,
                    kind: kind_of(is_player),
                });
            }
            Some(TransferPlan::new(from, to, nodes))
        }

        fn veto(&mut self, plan: &mut Plan, queue: &mut PublishQueue<'_>) -> TransferVetoResult {
            self.events.push(Event::Veto);
            self.health = 7;
            self.pose.position = Vec3::new(12.0, 65.0, 10.0);
            self.tags.insert(js("vetoed"));
            if let Some(instance) = self.close_probe {
                self.close_result = Some(self.lives.close(instance));
            }
            if let Some(uuid) = self.veto_claims_uuid {
                assert!(self.dest.insert(uuid));
            }
            if let Some(next) = self.veto_raises.take() {
                queue.raise(next);
            }
            if self.veto_excludes_child {
                plan.exclude(1, TransferRefusal::Vetoed);
            }
            if self.veto_root {
                TransferVetoResult::Vetoed
            } else {
                TransferVetoResult::Allow
            }
        }

        fn commit_host(&mut self, from: LevelLifetime, to: LevelLifetime) -> Host<'_> {
            self.host(from, to)
        }

        fn publish(&mut self, committed: Committed, queue: &mut PublishQueue<'_>) {
            self.events.push(Event::Publish);
            self.completed.push(committed);
            if let Some(next) = self.publish_raises.take() {
                queue.raise(next);
            }
        }

        fn release(&mut self, _plan: Plan, why: TransferRefusal) {
            self.events.push(Event::Release(why));
        }
    }

    #[test]
    #[should_panic(expected = "transfers drain only with no ActorScope or Edit open")]
    fn a_transfer_never_drains_inside_an_open_actor_scope() {
        let mut steps = Steps::new();
        steps.scopes = OpenScopes {
            actor_scopes: 1,
            edits: 0,
        };
        steps.run(1);
    }

    #[test]
    #[should_panic(expected = "transfers drain only with no ActorScope or Edit open")]
    fn a_transfer_never_drains_inside_an_open_edit() {
        let mut steps = Steps::new();
        steps.scopes = OpenScopes {
            actor_scopes: 0,
            edits: 1,
        };
        steps.run(1);
    }

    #[test]
    fn an_intent_raised_in_a_turn_waits_until_finish_returns() {
        let mut steps = Steps::new();
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent_to(1, steps.nether));
        assert_eq!(boundary.len(), 1);
        assert_eq!((boundary.current_len(), boundary.next_len()), (1, 0));
        assert!(steps.events.is_empty());
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert!(boundary.is_empty());
        assert_eq!(
            steps.events,
            [
                Event::Stage(actor(1)),
                Event::Veto,
                Event::Admit,
                Event::Commit,
                Event::Publish
            ]
        );
    }

    #[test]
    fn admission_captures_the_post_veto_state_and_the_rebuilt_tag_order() {
        let mut steps = Steps::new();
        assert_eq!(order(&steps.tags), ["a", "p"]);
        steps.run(1);
        let done = &steps.completed[0];
        assert_eq!((done.from, done.to), (steps.overworld, steps.nether));
        assert_eq!(done.saved_health, 7);
        assert!(done.tags.contains(&js("vetoed")));
        let names = order(&done.tags);
        let at = |name: &str| names.iter().position(|n| n == name).unwrap();
        assert!(at("p") < at("a"));
        let placed = done.relative.place(Pose {
            position: Vec3::new(100.0, 70.0, -5.0),
            rotation: [180.0, 10.0],
        });
        assert_eq!(
            (placed.position.x, placed.position.y, placed.position.z),
            (102.0, 71.0, -5.0)
        );
        assert_eq!(placed.rotation, [190.0, 40.0]);
    }

    #[test]
    fn a_relative_pitch_is_clamped_on_its_own_after_the_vehicle_turns() {
        let mut steps = Steps::new();
        steps.vehicle.rotation = [0.0, -20.0];
        steps.pose.rotation = [0.0, 80.0];
        steps.run(1);
        let placed = steps.completed[0].relative.place(Pose {
            position: Vec3::new(0.0, 0.0, 0.0),
            rotation: [0.0, 10.0],
        });
        assert_eq!(placed.rotation[1], 90.0);
    }

    #[test]
    fn the_source_tag_set_order_is_rebuilt_in_a_fresh_sixteen_bucket_set() {
        let source = grown_a_and_p();
        assert_eq!(order(&source), ["a", "p"]);
        let rebuilt = rebuild_tags_for_restore_from(&source);
        assert_eq!(order(&rebuilt), ["p", "a"]);
        assert_ne!(rebuilt, source);
        assert_eq!(source.len(), 2);
    }

    #[test]
    fn a_stale_root_is_dropped_and_a_vetoed_root_is_released() {
        let mut stale = Steps::new();
        stale.stale.insert(actor(1));
        assert_eq!(stale.run(1), [TransferOutcome::Dropped { root: actor(1) }]);
        assert_eq!(stale.events, [Event::Stage(actor(1))]);
        let mut vetoed = Steps::new();
        vetoed.veto_root = true;
        assert_eq!(
            vetoed.run(1),
            [TransferOutcome::Refused {
                root: actor(1),
                why: TransferRefusal::Vetoed
            }]
        );
        assert_eq!(
            vetoed.events,
            [
                Event::Stage(actor(1)),
                Event::Veto,
                Event::Release(TransferRefusal::Vetoed)
            ]
        );
        assert!(vetoed.completed.is_empty());
        assert_eq!(vetoed.lives.pins(vetoed.nether.instance), Some(0));
    }

    #[test]
    fn a_competing_uuid_admitted_in_the_destination_by_a_veto_refuses_the_root() {
        let mut steps = Steps::new();
        steps.veto_claims_uuid = Some(uuid_of(actor(1)));
        assert_eq!(
            steps.run(1),
            [TransferOutcome::Refused {
                root: actor(1),
                why: TransferRefusal::UuidOccupied
            }]
        );
        assert_eq!(
            steps.events,
            [
                Event::Stage(actor(1)),
                Event::Veto,
                Event::Admit,
                Event::Release(TransferRefusal::UuidOccupied)
            ]
        );
        assert_eq!(steps.dest.len(), 1);
        assert_eq!(steps.lives.pins(steps.nether.instance), Some(0));
    }

    #[test]
    fn a_descendant_clash_excludes_only_that_subtree() {
        let mut steps = Steps::new();
        steps.child = Some(false);
        steps.veto_claims_uuid = Some(uuid_of(actor(2)));
        assert_eq!(
            steps.run(1),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(steps.completed[0].included, [0]);
        assert_eq!(steps.completed[0].reserved, [uuid_of(actor(1))]);
        assert_eq!(steps.dest.len(), 2);
    }

    #[test]
    fn a_veto_can_remove_an_earlier_checked_passenger() {
        let mut steps = Steps::new();
        steps.child = Some(false);
        steps.veto_excludes_child = true;
        assert_eq!(
            steps.run(1),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(steps.completed[0].included, [0]);
    }

    #[test]
    fn a_refused_player_transit_excludes_a_rider_and_refuses_a_root() {
        let mut rider = Steps::new();
        rider.child = Some(true);
        rider.refuse_player_transit = true;
        assert_eq!(
            rider.run(1),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(rider.completed[0].included, [0]);
        let mut root = Steps::new();
        root.root_player = true;
        root.refuse_player_transit = true;
        assert_eq!(
            root.run(1),
            [TransferOutcome::Refused {
                root: actor(1),
                why: TransferRefusal::TransitRefused
            }]
        );
    }

    #[test]
    fn an_intent_raised_by_publication_waits_for_the_next_drain() {
        let mut steps = Steps::new();
        steps.publish_raises = Some(intent_to(3, steps.nether));
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent_to(1, steps.nether));
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!((boundary.current_len(), boundary.next_len()), (0, 1));
        assert_eq!(
            steps
                .events
                .iter()
                .filter(|e| matches!(e, Event::Stage(_)))
                .count(),
            1
        );
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(3) }]
        );
        assert!(boundary.is_empty());
        assert_eq!(steps.staged_to.len(), 2);
    }

    #[test]
    fn an_intent_raised_by_a_veto_waits_for_the_next_drain() {
        let mut steps = Steps::new();
        steps.veto_raises = Some(intent_to(2, steps.nether));
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent_to(1, steps.nether));
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(boundary.next_len(), 1);
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(2) }]
        );
        assert!(boundary.is_empty());
    }

    #[test]
    fn an_intent_queued_for_the_next_drain_runs_before_one_raised_for_this_drain() {
        let mut steps = Steps::new();
        let mut boundary = TransferBoundary::default();
        boundary.raise_for_next_drain(intent_to(5, steps.nether));
        boundary.raise(intent_to(4, steps.nether));
        assert_eq!((boundary.current_len(), boundary.next_len()), (1, 1));
        let roots: Vec<ActorRef> = boundary
            .drain_at_outer_boundary(&mut steps)
            .into_iter()
            .map(|outcome| match outcome {
                TransferOutcome::Completed { root } => root,
                other => panic!("every transfer completes, got {other:?}"),
            })
            .collect();
        assert_eq!(roots, [actor(5), actor(4)]);
        assert!(boundary.is_empty());
    }

    #[test]
    fn a_pending_intent_is_replaced_by_a_later_one_for_the_same_root() {
        let mut steps = Steps::new();
        let end = steps.lives.open(LevelKey::END);
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent_to(4, steps.nether));
        boundary.raise(intent_to(4, end));
        assert_eq!(boundary.len(), 1);
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(4) }]
        );
        assert_eq!(steps.staged_to, [end]);
    }

    #[test]
    fn the_staged_pins_hold_both_levels_open_until_the_transfer_is_committed() {
        let mut steps = Steps::new();
        let nether = steps.nether;
        steps.close_probe = Some(nether.instance);
        assert_eq!(
            steps.run(1),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(
            steps.close_result,
            Some(Err(CloseRefused::Busy { pins: 1 }))
        );
        assert_eq!(steps.lives.pins(nether.instance), Some(0));
        assert_eq!(steps.lives.pins(steps.overworld.instance), Some(0));
        assert_eq!(steps.lives.close(nether.instance), Ok(nether));
    }

    #[test]
    fn a_reopened_level_of_the_same_name_never_receives_a_transfer_queued_for_the_closed_one() {
        let mut steps = Steps::new();
        let closed = steps.nether;
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent_to(1, closed));
        assert_eq!(steps.lives.close(closed.instance), Ok(closed));
        let reopened = steps.lives.open(LevelKey::NETHER);
        assert_eq!(reopened.key, closed.key);
        assert_ne!(reopened.instance, closed.instance);
        assert!(matches!(steps.lives.pin(closed), Err(PinMiss::Retired)));
        let renamed = LevelLifetime {
            key: LevelKey::END,
            instance: reopened.instance,
        };
        assert!(matches!(
            steps.lives.pin(renamed),
            Err(PinMiss::KeyMismatch { open }) if open == LevelKey::NETHER
        ));
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Dropped { root: actor(1) }]
        );
        assert_eq!(steps.pin_misses, [PinMiss::Retired]);
        assert_eq!(steps.events, [Event::Stage(actor(1))]);
        assert!(steps.completed.is_empty());
        assert_eq!(steps.lives.pins(reopened.instance), Some(0));
        boundary.raise(intent_to(1, reopened));
        assert_eq!(
            boundary.drain_at_outer_boundary(&mut steps),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(steps.completed[0].to, reopened);
        assert_eq!(steps.staged_to, [closed, reopened]);
    }

    #[test]
    fn the_commit_host_refuses_a_plan_pinned_to_another_instance_of_the_lent_level() {
        let mut steps = Steps::new();
        let (overworld, nether) = (steps.overworld, steps.nether);
        let second_nether = steps.lives.open(LevelKey::NETHER);
        let plan = TransferPlan::new(
            steps.lives.pin(overworld).unwrap(),
            steps.lives.pin(nether).unwrap(),
            vec![PlanNode {
                actor: actor(1),
                parent: None,
                seat: 0,
                transition: at(),
                kind: NodeKind::Entity,
            }],
        );
        let refused = {
            let mut host = steps.host(overworld, second_nether);
            admit_and_commit(&mut host, plan)
        };
        let Err((plan, why)) = refused else {
            panic!("a host lent another nether instance must refuse the plan");
        };
        assert_eq!(why, TransferRefusal::LevelRetired);
        assert_eq!(steps.events, [Event::Admit]);
        assert!(steps.dest.is_empty());
        assert_eq!(steps.lives.pins(nether.instance), Some(1));
        drop(plan);
        assert_eq!(steps.lives.pins(nether.instance), Some(0));
        assert_eq!(steps.lives.pins(second_nether.instance), Some(0));
    }

    #[test]
    fn an_excluded_node_takes_its_subtree_and_keeps_its_first_reason() {
        let at = at();
        let node = |raw: u32, parent: Option<u16>| PlanNode::<()> {
            actor: actor(raw),
            parent,
            seat: 0,
            transition: at,
            kind: NodeKind::Entity,
        };
        let mut plan = TransferPlan::new(
            (),
            (),
            vec![node(1, None), node(2, Some(0)), node(3, Some(1))],
        );
        plan.exclude(1, TransferRefusal::Vetoed);
        plan.exclude(2, TransferRefusal::Canceled);
        assert_eq!(plan.excluded, [(1, TransferRefusal::Vetoed)]);
        assert!(plan.is_included(0) && !plan.is_included(1) && !plan.is_included(2));
        assert_eq!(plan.root_refusal(), None);
        assert_eq!(
            plan.included().map(|(index, _)| index).collect::<Vec<_>>(),
            [0]
        );
        plan.exclude(0, TransferRefusal::StaleRoot);
        assert_eq!(plan.root_refusal(), Some(TransferRefusal::StaleRoot));
        assert_eq!(plan.included().count(), 0);
    }

    #[derive(Default)]
    struct Registry {
        bodies: HashMap<PlayerKey, PlayerBody>,
    }

    impl Actors for Registry {
        fn mint_by_wire(&self, _id: EntityId) -> Option<ActorRef> {
            None
        }

        fn mint_by_uuid(&self, _level: LevelInstance, _uuid: u128) -> Option<ActorRef> {
            None
        }

        fn resolve_exact(&self, _actor: ActorRef) -> Result<Located, ActorResolveError> {
            Err(ActorResolveError::UnknownWire)
        }

        fn resolve_player_record(
            &self,
            _record: PlayerRecord,
        ) -> Result<PlayerKey, ActorResolveError> {
            Err(ActorResolveError::RecordExpired)
        }

        fn mint_player_body(&self, key: PlayerKey) -> Option<PlayerBody> {
            self.bodies.get(&key).copied()
        }
    }

    fn new_store(level: LevelKey) -> Store {
        Store::new(LevelLives::default().open(level))
    }

    fn spawn(store: &mut Store, raw: u32, kind: EntityTypeKey) -> ServerOccupant {
        let pos = Vec3::new(0.0, 64.0, 0.0);
        let base = EntityBase::new(
            EntityId::new(raw).unwrap(),
            kind,
            [0, 0, 0, raw as i32],
            pos,
            DEFAULT_MAX_AIR,
        );
        let bounds = Aabb::new(pos, pos.add_vector(Vec3::new(1.0, 1.0, 1.0)));
        let key = store
            .edit()
            .spawn(base, ColdBase::new(), bounds, false)
            .expect("spawn");
        ServerOccupant::Entity(key)
    }

    fn set_health(store: &mut Store, at: ServerOccupant, health: f32) {
        let mut edit = store.edit();
        let mut synced = edit.synced(at).expect("a live entity");
        let mut view = synced.view::<LivingEntityC>().expect("a living entity");
        assert_eq!(
            view.set(LivingEntityC::DATA_HEALTH_ID, health),
            Changed::Changed
        );
    }

    fn health_of(store: &Store, at: ServerOccupant) -> Option<f32> {
        store
            .body(at.entity_key().unwrap())
            .and_then(FamilyBody::health)
    }

    #[test]
    fn two_dragons_of_one_kind_get_different_movement_modes_in_the_same_tick() {
        let mut store = new_store(LevelKey::END);
        let (dying, alive) = (
            spawn(&mut store, 1, vt::ENDER_DRAGON),
            spawn(&mut store, 2, vt::ENDER_DRAGON),
        );
        for dragon in [dying, alive] {
            let key = dragon.entity_key().unwrap();
            assert!(matches!(store.body(key), Some(FamilyBody::Dragon(_))));
        }
        set_health(&mut store, dying, 0.0);
        set_health(&mut store, alive, 200.0);
        assert_eq!(health_of(&store, dying), Some(0.0));
        assert_eq!(health_of(&store, alive), Some(200.0));
        let registry = Registry::default();
        let spec = kind_spec(vt::ENDER_DRAGON).expect("the generated catalogue lists the dragon");
        assert_eq!(
            spec.traits.move_sim,
            MoveSimRule::IfDeadOrDying {
                then: MoveSim::ServerAndClient,
                otherwise: MoveSim::AuthoritativeSide
            }
        );
        let graph = RidingGraph::<ServerOccupant>::new();
        {
            let facts = ServerFacts::new(store.view(), &registry);
            for dragon in [dying, alive] {
                assert_eq!(facts.kind(dragon), vt::ENDER_DRAGON);
                assert!(facts.is_mob(dragon));
                assert_eq!(facts.move_sim_rule(dragon), spec.traits.move_sim);
            }
            assert!(facts.dead_or_dying(dying) && !facts.dead_or_dying(alive));
            assert_eq!(move_sim(dying, &facts), MoveSim::ServerAndClient);
            assert_eq!(move_sim(alive, &facts), MoveSim::AuthoritativeSide);
            assert!(can_simulate_movement(&graph, dying, Side::Server, &facts));
            assert!(can_simulate_movement(&graph, alive, Side::Server, &facts));
            assert!(!facts.dead_or_dying(ent(99)));
        }
        set_health(&mut store, alive, 0.0);
        let facts = ServerFacts::new(store.view(), &registry);
        assert_eq!(move_sim(alive, &facts), MoveSim::ServerAndClient);
    }

    #[test]
    fn a_player_body_answers_only_while_its_record_holds_that_exact_body() {
        let current = body(0, 2);
        let stale = body(0, 1);
        let (now, old) = (
            ServerOccupant::Player(current),
            ServerOccupant::Player(stale),
        );
        let mut store = new_store(LevelKey::OVERWORLD);
        for registered in [current, stale] {
            store.register_player_body(registered, PlayerSyncedBody::with_health(0.0));
        }
        let mut registry = Registry::default();
        registry.bodies.insert(current.key, current);
        let facts = ServerFacts::new(store.view(), &registry);
        for occupant in [now, old] {
            assert_eq!(facts.kind(occupant), vt::PLAYER);
            assert!(facts.is_player(occupant) && !facts.is_local_player(occupant));
            assert!(!facts.is_mob(occupant));
        }
        assert!(facts.dead_or_dying(now) && !facts.dead_or_dying(old));
    }

    #[test]
    fn a_vehicle_move_is_accepted_only_from_the_controlling_sender() {
        let mut store = new_store(LevelKey::OVERWORLD);
        let boat = spawn(&mut store, 1, vt::OAK_BOAT);
        let zombie = spawn(&mut store, 2, vt::ZOMBIE);
        let chicken = spawn(&mut store, 3, vt::CHICKEN);
        let acting = player(0);
        let mut registry = Registry::default();
        let acting_body = acting.player().unwrap();
        registry.bodies.insert(acting_body.key, acting_body);
        let server_rules = Rules {
            seat_limit: 2,
            ..rules(Side::Server)
        };
        let mut graph = RidingGraph::new();
        graph
            .start_riding(zombie, boat, false, &server_rules)
            .unwrap();
        graph
            .start_riding(acting, boat, false, &server_rules)
            .unwrap();
        graph
            .start_riding(chicken, zombie, false, &rules(Side::Server))
            .unwrap();
        let facts = ServerFacts::new(store.view(), &registry);
        assert_eq!(graph.passengers_of(boat), [acting, zombie]);
        assert_eq!(
            graph.all_passengers_preorder(boat),
            [acting, zombie, chicken]
        );
        assert_eq!(graph.root_of(chicken), boat);
        assert_eq!(graph.controlling(boat, &facts), Some(acting));
        assert_eq!(graph.controlled_root(acting, &facts), Some(boat));
        assert_eq!(graph.controlling(zombie, &facts), Some(chicken));
        let accepts = |sender, vehicle| graph.controlling(vehicle, &facts) == Some(sender);
        assert!(accepts(acting, boat));
        assert!(!accepts(player(5), boat));
        assert!(!accepts(acting, zombie));
        assert!(!accepts(zombie, boat));
        assert!(!can_simulate_movement(&graph, boat, Side::Server, &facts));
    }

    struct Level;

    impl WorldRead for Level {
        fn is_loaded(&self, _pos: BlockPos) -> bool {
            true
        }

        fn block_state_id(&self, _pos: BlockPos) -> u32 {
            0
        }

        fn within_world_border(&self, _pos: Vec3) -> bool {
            true
        }

        fn min_build_height(&self) -> i32 {
            -64
        }

        fn max_build_height(&self) -> i32 {
            320
        }
    }

    #[derive(Default)]
    struct Fx {
        particles: Vec<u32>,
    }

    impl LocalFx for Fx {
        fn particle(&mut self, particle_id: u32, _pos: Vec3, _vel: Vec3) {
            self.particles.push(particle_id);
        }

        fn sound(&mut self, _sound_id: u32, _pos: Vec3, _volume: f32, _pitch: f32) {}
    }

    #[derive(Default)]
    struct Retired {
        reason: Option<RetireReason>,
    }

    impl Retire for Retired {
        fn retire(&mut self, reason: RetireReason) {
            self.reason = Some(reason);
        }

        fn is_retired(&self) -> bool {
            self.reason.is_some()
        }
    }

    #[derive(Default)]
    struct Outcomes {
        blocks: Vec<(i32, i32, i32, u32)>,
        explosions: Vec<f32>,
        spawns: Vec<EntityTypeKey>,
        drops: u32,
    }

    impl ServerOutcomes for Outcomes {
        fn set_block_state(&mut self, pos: BlockPos, state_id: u32) -> bool {
            self.blocks.push((pos.x, pos.y, pos.z, state_id));
            true
        }

        fn explode(&mut self, _pos: Vec3, radius: f32, _causes_fire: bool) {
            self.explosions.push(radius);
        }

        fn spawn_entity(&mut self, kind: EntityTypeKey, _pos: Vec3, _vel: Vec3) {
            self.spawns.push(kind);
        }

        fn drop_item(&mut self, _stack: ItemStack, _pos: Vec3) {
            self.drops += 1;
        }

        fn deal_damage(&mut self, _target_id: u32, _damage_type: u32, _amount: f32) -> bool {
            false
        }
    }

    #[test]
    fn a_server_turn_reaches_outcomes_and_a_client_turn_has_none() {
        let level = Level;
        let (mut fx, mut retired, mut outcomes) =
            (Fx::default(), Retired::default(), Outcomes::default());
        {
            let mut cx =
                TurnCx::<ServerSide>::server_side(&level, &mut fx, &mut retired, &mut outcomes);
            assert_eq!(cx.side(), Side::Server);
            assert!(cx.outcomes().set_block_state(BlockPos::new(1, 2, 3), 9));
            cx.outcomes().explode(Vec3::new(0.5, 64.0, 0.5), 3.0, false);
            cx.outcomes().spawn_entity(
                vt::ZOMBIE,
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 0.0),
            );
            assert!(!cx.outcomes().deal_damage(1, 2, 3.0));
            assert!(cx.server().is_some());
            cx.fx
                .particle(4, Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 0.0));
            cx.retire.retire(RetireReason::Killed);
        }
        assert_eq!(outcomes.blocks, [(1, 2, 3, 9)]);
        assert_eq!(
            (
                outcomes.explosions.as_slice(),
                outcomes.spawns.as_slice(),
                outcomes.drops
            ),
            ([3.0].as_slice(), [vt::ZOMBIE].as_slice(), 0)
        );
        assert_eq!(
            (fx.particles.as_slice(), retired.reason),
            ([4].as_slice(), Some(RetireReason::Killed))
        );
        let (mut fx, mut retired) = (Fx::default(), Retired::default());
        let mut client = TurnCx::<ClientSide>::client_side(&level, None, &mut fx, &mut retired);
        assert_eq!(client.side(), Side::Client);
        assert!(client.server().is_none());
        assert!(client.interp.is_none());
    }
}
