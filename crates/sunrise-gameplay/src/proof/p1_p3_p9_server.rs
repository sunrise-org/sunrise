//! P3 riding and transfer, P9 server authority and K14 server turn capabilities, over local adapters.
#[cfg(test)]
mod tests {
    use super::super::actors::{ActorRef, ActorResolveError, Actors, Located};
    use super::super::server_facts::{ServerFactSource, ServerFacts};
    use super::super::transfer::{
        AdmissionScope, NodeKind, OpenScopes, PlanNode, RelativePose, TransferBoundary,
        TransferCause, TransferIntent, TransferOutcome, TransferPlan, TransferRefusal,
        TransferSteps, TransferVetoResult, TransferredState, rebuild_tags_for_restore_from,
    };
    use crate::teleport_transition::{Pose, Transition};
    use mod_api::__private::entity_types as vt;
    use mod_api::{EntityId, EntityTypeKey, PlayerRecord};
    use std::collections::{HashMap, HashSet};
    use std::num::NonZeroU32;
    use sunrise_core::LevelKey;
    use sunrise_core::geometry::Vec3;
    use sunrise_core::java_hash_set::JavaHashSet;
    use sunrise_core::nbt::{Compound, JavaString, Tag};
    use sunrise_core::position::BlockPos;
    use sunrise_items::items::ItemStack;
    use sunrise_sim::lan::PlayerKey;
    use sunrise_sim::lan::player_record::{BodyGuard, PlayerBody};
    use sunrise_sim::store::key::EntityKey;
    use sunrise_sim::store::occupant::ServerOccupant;
    use sunrise_sim::store::riding::{RideRefusal, RideRules, RideUndo, RidingGraph};
    use sunrise_sim::store::riding_authority::{
        ControlFacts, MoveFacts, MoveSim, Side, can_simulate_movement, move_sim,
    };
    use sunrise_sim::store::sim_caps::{
        ClientSide, LocalFx, Retire, RetireReason, ServerOutcomes, ServerSide, TurnCx, WorldRead,
    };

    fn ent(slot: u32) -> ServerOccupant {
        ServerOccupant::Entity(EntityKey::from_parts(slot, 1))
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

    struct Admitted {
        relative: RelativePose,
        saved_health: i32,
        tags: JavaHashSet<JavaString>,
        included: Vec<u16>,
    }

    struct Steps {
        scopes: OpenScopes,
        events: Vec<Event>,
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
        completed: Vec<Admitted>,
    }

    impl Steps {
        fn new() -> Self {
            Self {
                scopes: OpenScopes::default(),
                events: Vec::new(),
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

        fn run(&mut self, intent: TransferIntent) -> Vec<TransferOutcome> {
            let mut boundary = TransferBoundary::default();
            boundary.raise(intent);
            boundary.drain_at_outer_boundary(self)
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

    fn intent(root: u32) -> TransferIntent {
        TransferIntent {
            root: actor(root),
            to: LevelKey::NETHER,
            at: Transition {
                position: Vec3::new(0.0, 64.0, 0.0),
                relative: [false; 3],
                delta: [false; 3],
                rotation: None,
            },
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

    impl TransferSteps for Steps {
        type Pin = ();
        type Transit = ();
        type Admission = Admitted;
        type Committed = Admitted;

        fn open_scopes(&self) -> OpenScopes {
            self.scopes
        }

        fn stage(&mut self, intent: &TransferIntent) -> Option<TransferPlan<(), ()>> {
            self.events.push(Event::Stage(intent.root));
            if self.stale.contains(&intent.root) {
                return None;
            }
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
            Some(TransferPlan::new((), (), nodes))
        }

        fn veto(
            &mut self,
            plan: &mut TransferPlan<(), ()>,
            boundary: &mut TransferBoundary,
        ) -> TransferVetoResult {
            self.events.push(Event::Veto);
            self.health = 7;
            self.pose.position = Vec3::new(12.0, 65.0, 10.0);
            self.tags.insert(js("vetoed"));
            if let Some(uuid) = self.veto_claims_uuid {
                assert!(self.dest.insert(uuid));
            }
            if let Some(next) = self.veto_raises.take() {
                boundary.raise(next);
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

        fn admit(
            &mut self,
            scope: &AdmissionScope<'_>,
            plan: &mut TransferPlan<(), ()>,
        ) -> Result<Admitted, TransferRefusal> {
            self.events.push(Event::Admit);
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
                        return Err(why);
                    }
                    plan.exclude(index, why);
                }
            }
            let mut saved = Compound::new();
            saved.insert(js("Health"), Tag::Int(self.health));
            let state = TransferredState::capture(scope, saved, &self.tags);
            let (saved, tags) = state.into_parts();
            let health = match saved.get(&js("Health")) {
                Some(Tag::Int(health)) => *health,
                other => panic!("the captured payload keeps its health, got {other:?}"),
            };
            Ok(Admitted {
                relative: RelativePose::capture(scope, self.vehicle, self.pose),
                saved_health: health,
                tags,
                included: plan.included().map(|(index, _)| index).collect(),
            })
        }

        fn commit(
            &mut self,
            _scope: &AdmissionScope<'_>,
            _plan: TransferPlan<(), ()>,
            admission: Admitted,
        ) -> Admitted {
            self.events.push(Event::Commit);
            admission
        }

        fn publish(&mut self, committed: Admitted, boundary: &mut TransferBoundary) {
            self.events.push(Event::Publish);
            self.completed.push(committed);
            if let Some(next) = self.publish_raises.take() {
                boundary.raise(next);
            }
        }

        fn release(&mut self, _plan: TransferPlan<(), ()>, why: TransferRefusal) {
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
        steps.run(intent(1));
    }

    #[test]
    #[should_panic(expected = "transfers drain only with no ActorScope or Edit open")]
    fn a_transfer_never_drains_inside_an_open_edit() {
        let mut steps = Steps::new();
        steps.scopes = OpenScopes {
            actor_scopes: 0,
            edits: 1,
        };
        steps.run(intent(1));
    }

    #[test]
    fn an_intent_raised_in_a_turn_waits_until_finish_returns() {
        let mut steps = Steps::new();
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent(1));
        assert_eq!(boundary.len(), 1);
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
        steps.run(intent(1));
        let done = &steps.completed[0];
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
        steps.run(intent(1));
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
        assert_eq!(
            stale.run(intent(1)),
            [TransferOutcome::Dropped { root: actor(1) }]
        );
        assert_eq!(stale.events, [Event::Stage(actor(1))]);
        let mut vetoed = Steps::new();
        vetoed.veto_root = true;
        assert_eq!(
            vetoed.run(intent(1)),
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
    }

    #[test]
    fn a_competing_uuid_admitted_in_the_destination_by_a_veto_refuses_the_root() {
        let mut steps = Steps::new();
        steps.veto_claims_uuid = Some(uuid_of(actor(1)));
        assert_eq!(
            steps.run(intent(1)),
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
    }

    #[test]
    fn a_descendant_clash_excludes_only_that_subtree() {
        let mut steps = Steps::new();
        steps.child = Some(false);
        steps.veto_claims_uuid = Some(uuid_of(actor(2)));
        assert_eq!(
            steps.run(intent(1)),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(steps.completed[0].included, [0]);
        assert_eq!(steps.dest.len(), 1);
    }

    #[test]
    fn a_veto_can_remove_an_earlier_checked_passenger() {
        let mut steps = Steps::new();
        steps.child = Some(false);
        steps.veto_excludes_child = true;
        assert_eq!(
            steps.run(intent(1)),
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
            rider.run(intent(1)),
            [TransferOutcome::Completed { root: actor(1) }]
        );
        assert_eq!(rider.completed[0].included, [0]);
        let mut root = Steps::new();
        root.root_player = true;
        root.refuse_player_transit = true;
        assert_eq!(
            root.run(intent(1)),
            [TransferOutcome::Refused {
                root: actor(1),
                why: TransferRefusal::TransitRefused
            }]
        );
    }

    #[test]
    fn intents_raised_by_a_veto_and_by_publication_drain_in_the_same_pass() {
        let mut steps = Steps::new();
        steps.veto_raises = Some(intent(2));
        steps.publish_raises = Some(intent(3));
        let outcomes = steps.run(intent(1));
        let roots: Vec<ActorRef> = outcomes
            .iter()
            .map(|outcome| match outcome {
                TransferOutcome::Completed { root } => *root,
                other => panic!("every transfer completes, got {other:?}"),
            })
            .collect();
        assert_eq!(roots, [actor(1), actor(2), actor(3)]);
        let mut boundary = TransferBoundary::default();
        boundary.raise(intent(4));
        let mut later = intent(4);
        later.to = LevelKey::END;
        boundary.raise(later);
        assert_eq!(boundary.len(), 1);
    }

    #[test]
    fn an_excluded_node_takes_its_subtree_and_keeps_its_first_reason() {
        let at = intent(1).at;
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
    struct Source {
        kinds: HashMap<ServerOccupant, EntityTypeKey>,
        mobs: HashSet<ServerOccupant>,
        dying: HashSet<ServerOccupant>,
    }

    impl ServerFactSource for Source {
        fn kind(&self, o: ServerOccupant) -> EntityTypeKey {
            self.kinds[&o]
        }

        fn is_mob(&self, o: ServerOccupant) -> bool {
            self.mobs.contains(&o)
        }

        fn saddled(&self, _o: ServerOccupant) -> bool {
            false
        }

        fn no_ai(&self, _o: ServerOccupant) -> bool {
            false
        }

        fn dead_or_dying(&self, o: ServerOccupant) -> bool {
            self.dying.contains(&o)
        }
    }

    #[derive(Default)]
    struct Registry {
        bodies: HashMap<PlayerKey, PlayerBody>,
    }

    impl Actors for Registry {
        fn mint_by_wire(&self, _id: EntityId) -> Option<ActorRef> {
            None
        }

        fn mint_by_uuid(&self, _level: LevelKey, _uuid: u128) -> Option<ActorRef> {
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

    #[test]
    fn two_dragons_of_one_kind_get_different_movement_modes_in_the_same_tick() {
        let (dying, alive) = (ent(1), ent(2));
        let mut source = Source::default();
        for dragon in [dying, alive] {
            source.kinds.insert(dragon, vt::ENDER_DRAGON);
            source.mobs.insert(dragon);
        }
        source.dying.insert(dying);
        let registry = Registry::default();
        let facts = ServerFacts::new(&source, &registry);
        assert_eq!(move_sim(dying, &facts), MoveSim::ServerAndClient);
        assert_eq!(move_sim(alive, &facts), MoveSim::AuthoritativeSide);
        let graph = RidingGraph::<ServerOccupant>::new();
        assert!(can_simulate_movement(&graph, dying, Side::Server, &facts));
        assert!(can_simulate_movement(&graph, alive, Side::Server, &facts));
    }

    #[test]
    fn a_player_body_answers_only_while_its_record_holds_that_exact_body() {
        let current = body(0, 2);
        let stale = body(0, 1);
        let (now, old) = (
            ServerOccupant::Player(current),
            ServerOccupant::Player(stale),
        );
        let mut source = Source::default();
        for occupant in [now, old] {
            source.mobs.insert(occupant);
            source.dying.insert(occupant);
        }
        let mut registry = Registry::default();
        registry.bodies.insert(current.key, current);
        let facts = ServerFacts::new(&source, &registry);
        for occupant in [now, old] {
            assert_eq!(facts.kind(occupant), vt::PLAYER);
            assert!(facts.is_player(occupant) && !facts.is_local_player(occupant));
        }
        assert!(facts.is_mob(now) && !facts.is_mob(old));
        assert!(facts.dead_or_dying(now) && !facts.dead_or_dying(old));
    }

    #[test]
    fn a_vehicle_move_is_accepted_only_from_the_controlling_sender() {
        let (boat, zombie, chicken) = (ent(1), ent(2), ent(3));
        let acting = player(0);
        let mut source = Source::default();
        source.kinds.extend([
            (boat, vt::OAK_BOAT),
            (zombie, vt::ZOMBIE),
            (chicken, vt::CHICKEN),
        ]);
        source.mobs.extend([zombie, chicken]);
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
        let facts = ServerFacts::new(&source, &registry);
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
