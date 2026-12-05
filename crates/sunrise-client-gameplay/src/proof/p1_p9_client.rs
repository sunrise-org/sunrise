//! P1 replica registries across view transitions and P9 client authority over packet-fed endpoint facts.
#[cfg(test)]
mod tests {
    use super::super::replica_facts::{EndpointFact, EndpointFactTable, ReplicaFacts};
    use super::super::replicas::{
        ReplicaRegistry, ReplicaSerials, RoleSet, ViewRole, ViewTransition,
    };
    use mod_api::__private::entity_types as vt;
    use mod_api::{EntityId, ReplicaSerial};
    use sunrise_sim::store::key::EntityKey;
    use sunrise_sim::store::riding::{RideRules, RidingGraph};
    use sunrise_sim::store::riding_authority::{
        Membership, MoveSim, Side, TickEligibility, can_simulate_movement, client_tick,
        controlled_root, controlling, direct_controlled_vehicle, is_client_authoritative,
        is_local_client_authoritative, move_sim,
    };

    fn key(slot: u32) -> EntityKey {
        EntityKey::from_parts(slot, 1)
    }

    fn wire(raw: u32) -> EntityId {
        EntityId::new(raw).unwrap()
    }

    struct Client;

    impl RideRules<EntityKey> for Client {
        fn side(&self) -> Side {
            Side::Client
        }

        fn is_player(&self, _o: EntityKey) -> bool {
            false
        }

        fn same_level(&self, _rider: EntityKey, _vehicle: EntityKey) -> bool {
            true
        }

        fn accepts_passengers(&self, _vehicle: EntityKey) -> bool {
            true
        }

        fn can_ride(&self, _rider: EntityKey, _vehicle: EntityKey) -> bool {
            true
        }

        fn can_add_passenger(
            &self,
            _graph: &RidingGraph<EntityKey>,
            _vehicle: EntityKey,
            _rider: EntityKey,
        ) -> bool {
            true
        }
    }

    fn seat(graph: &mut RidingGraph<EntityKey>, rider: EntityKey, vehicle: EntityKey) {
        graph.start_riding(rider, vehicle, true, &Client).unwrap();
    }

    fn player() -> EndpointFact {
        EndpointFact {
            is_player: true,
            ..EndpointFact::new(vt::PLAYER)
        }
    }

    fn mob(kind: mod_api::EntityTypeKey) -> EndpointFact {
        EndpointFact {
            is_mob: true,
            ..EndpointFact::new(kind)
        }
    }

    fn table(entries: &[(EntityKey, EndpointFact)]) -> EndpointFactTable {
        let mut table = EndpointFactTable::new();
        for &(key, fact) in entries {
            assert!(table.insert(key, fact).is_none());
        }
        table
    }

    fn registry_with_local(me: EntityKey) -> ReplicaRegistry {
        let mut serials = ReplicaSerials::default();
        let mut registry = ReplicaRegistry::new(ViewRole::Active);
        registry.respawn_local(&mut serials, wire(1), me);
        registry
    }

    #[test]
    fn a_swap_retires_exactly_the_two_swapped_roles() {
        let mut serials = ReplicaSerials::default();
        let mut active = ReplicaRegistry::new(ViewRole::Active);
        let mut near = ReplicaRegistry::new(ViewRole::Viewed(0));
        let mut far = ReplicaRegistry::new(ViewRole::Viewed(1));
        let (a, _) = active.attach(&mut serials, wire(1), key(1));
        let (n, _) = near.attach(&mut serials, wire(2), key(2));
        let (f, _) = far.attach(&mut serials, wire(3), key(3));
        assert_eq!(a.serial, ReplicaSerial::FIRST);
        assert_eq!(active.resolve_exact(a), Some(key(1)));
        let open = RoleSet::of(&[ViewRole::Active, ViewRole::Viewed(0), ViewRole::Viewed(1)]);
        let swap = ViewTransition::Swap {
            a: ViewRole::Active,
            b: ViewRole::Viewed(0),
        };
        assert!(active.apply(swap, open));
        assert!(near.apply(swap, open));
        assert!(!far.apply(swap, open));
        assert!(active.is_empty() && near.is_empty());
        assert_eq!(
            (active.resolve_exact(a), near.resolve_exact(n)),
            (None, None)
        );
        assert_eq!(far.resolve_exact(f), Some(key(3)));
        assert_eq!((far.mint_by_wire(wire(3)), far.len()), (Some(f), 1));
        let (a2, retired) = active.attach(&mut serials, wire(1), key(1));
        assert_eq!(retired, None);
        assert_ne!(a2.serial, a.serial);
        assert_eq!(
            (active.resolve_exact(a), active.resolve_exact(a2)),
            (None, Some(key(1)))
        );
    }

    #[test]
    fn a_reset_retires_every_open_role_and_serials_are_never_reused() {
        let mut serials = ReplicaSerials::default();
        let mut registries = [
            ReplicaRegistry::new(ViewRole::Active),
            ReplicaRegistry::new(ViewRole::Viewed(0)),
            ReplicaRegistry::new(ViewRole::Viewed(1)),
        ];
        let mut seen = Vec::new();
        let mut handles = Vec::new();
        for (index, registry) in registries.iter_mut().enumerate() {
            let slot = index as u32 + 1;
            let (id, _) = registry.attach(&mut serials, wire(slot), key(slot));
            seen.push(id.serial);
            handles.push(id);
        }
        registries[0].respawn_local(&mut serials, wire(9), key(9));
        let open = RoleSet::of(&[ViewRole::Active, ViewRole::Viewed(0), ViewRole::Viewed(1)]);
        for registry in &mut registries {
            assert!(registry.apply(ViewTransition::Reset, open));
            assert!(registry.is_empty());
        }
        assert_eq!(registries[0].local(), None);
        for (registry, id) in registries.iter().zip(&handles) {
            assert_eq!(registry.resolve_exact(*id), None);
        }
        let (again, retired) = registries[2].attach(&mut serials, wire(3), key(3));
        assert_eq!(retired, None);
        assert!(!seen.contains(&again.serial));
        assert_eq!(registries[2].resolve_exact(handles[2]), None);
    }

    #[test]
    fn a_transition_rebuilds_only_the_roles_that_are_open() {
        let only_active = RoleSet::of(&[ViewRole::Active]);
        assert_eq!(
            ViewTransition::Reset.rebuilt_roles(only_active),
            only_active
        );
        assert!(!ViewTransition::Reset.retires(ViewRole::Viewed(1), only_active));
        let swap = ViewTransition::Swap {
            a: ViewRole::Active,
            b: ViewRole::Viewed(1),
        };
        assert_eq!(swap.rebuilt_roles(only_active), only_active);
        assert!(
            ViewTransition::ReplaceSingle(ViewRole::Viewed(1))
                .rebuilt_roles(only_active)
                .is_empty()
        );
        let mut far = ReplicaRegistry::new(ViewRole::Viewed(1));
        let mut serials = ReplicaSerials::default();
        let (id, _) = far.attach(&mut serials, wire(3), key(3));
        assert!(!far.apply(ViewTransition::Reset, only_active));
        assert_eq!(far.resolve_exact(id), Some(key(3)));
    }

    #[test]
    fn a_respawn_retires_the_previous_local_replica_and_mints_a_new_serial() {
        let mut serials = ReplicaSerials::default();
        let mut registry = ReplicaRegistry::new(ViewRole::Active);
        let (first, none) = registry.respawn_local(&mut serials, wire(1), key(1));
        assert_eq!(none, None);
        let (second, retired) = registry.respawn_local(&mut serials, wire(1), key(2));
        assert_eq!(retired, Some(first));
        assert_ne!(second.serial, first.serial);
        assert_eq!(registry.local(), Some((key(2), second.serial)));
        assert_eq!(
            (
                registry.resolve_exact(first),
                registry.resolve_exact(second)
            ),
            (None, Some(key(2)))
        );
        assert_eq!(registry.detach(wire(1)), Some(second));
        assert!(registry.is_empty());
    }

    #[test]
    fn a_local_player_seated_before_any_body_exists_ticks_as_a_passenger() {
        let (me, boat) = (key(1), key(2));
        let mut registry = registry_with_local(me);
        registry.attach(&mut ReplicaSerials::default(), wire(2), boat);
        let mut facts_table = table(&[(me, player()), (boat, EndpointFact::new(vt::OAK_BOAT))]);
        let mut graph = RidingGraph::new();
        seat(&mut graph, me, boat);
        {
            let facts = ReplicaFacts::new(&registry, &facts_table);
            assert_eq!(client_tick(&graph, me, &facts), TickEligibility::Passenger);
            assert_eq!(client_tick(&graph, boat, &facts), TickEligibility::Skip);
            assert_eq!(controlling(&graph, boat, &facts), Some(me));
            assert!(is_local_client_authoritative(&graph, boat, &facts));
            assert!(can_simulate_movement(&graph, boat, Side::Client, &facts));
        }
        facts_table.get_mut(boat).unwrap().membership = Membership::Ticking;
        let facts = ReplicaFacts::new(&registry, &facts_table);
        assert_eq!(client_tick(&graph, boat, &facts), TickEligibility::Root);
        assert_eq!(client_tick(&graph, me, &facts), TickEligibility::Passenger);
    }

    #[test]
    fn a_nested_mount_answers_the_direct_vehicle_but_not_the_controlled_root() {
        let (me, horse, zombie) = (key(1), key(2), key(3));
        let registry = registry_with_local(me);
        let saddled = EndpointFact {
            saddled: true,
            ..mob(vt::HORSE)
        };
        let facts_table = table(&[(me, player()), (horse, saddled), (zombie, mob(vt::ZOMBIE))]);
        let mut graph = RidingGraph::new();
        seat(&mut graph, horse, zombie);
        seat(&mut graph, me, horse);
        let facts = ReplicaFacts::new(&registry, &facts_table);
        assert_eq!(controlling(&graph, horse, &facts), Some(me));
        assert_eq!(controlling(&graph, zombie, &facts), Some(horse));
        assert_eq!(direct_controlled_vehicle(&graph, me, &facts), Some(horse));
        assert_eq!(controlled_root(&graph, me, &facts), None);
        assert_eq!(
            direct_controlled_vehicle(&graph, horse, &facts),
            Some(zombie)
        );
        assert_eq!(controlled_root(&graph, horse, &facts), Some(zombie));
        assert!(is_client_authoritative(&graph, zombie, &facts));
        assert!(is_local_client_authoritative(&graph, zombie, &facts));
    }

    #[test]
    fn a_boat_with_a_mob_first_and_the_player_second_has_no_controller() {
        let (me, chicken, boat) = (key(1), key(2), key(3));
        let registry = registry_with_local(me);
        let facts_table = table(&[
            (me, player()),
            (chicken, mob(vt::CHICKEN)),
            (boat, EndpointFact::new(vt::OAK_BOAT)),
        ]);
        let mut graph = RidingGraph::new();
        seat(&mut graph, chicken, boat);
        seat(&mut graph, me, boat);
        assert_eq!(graph.passengers_of(boat), [chicken, me]);
        let facts = ReplicaFacts::new(&registry, &facts_table);
        assert_eq!(controlling(&graph, boat, &facts), None);
        assert_eq!(direct_controlled_vehicle(&graph, me, &facts), None);
        assert_eq!(controlled_root(&graph, me, &facts), None);
        assert!(!can_simulate_movement(&graph, boat, Side::Client, &facts));
        assert!(!is_client_authoritative(&graph, boat, &facts));
        assert!(can_simulate_movement(&graph, me, Side::Client, &facts));
    }

    #[test]
    fn a_viewed_level_never_ticks_a_replica_that_the_own_level_would() {
        let (root, rider, frozen, removed, unknown) = (key(1), key(2), key(3), key(4), key(5));
        let ticking = |kind| EndpointFact {
            membership: Membership::Ticking,
            ..EndpointFact::new(kind)
        };
        let facts_table = table(&[
            (root, ticking(vt::ZOMBIE)),
            (rider, ticking(vt::CHICKEN)),
            (
                frozen,
                EndpointFact {
                    frozen: true,
                    ..ticking(vt::ZOMBIE)
                },
            ),
            (
                removed,
                EndpointFact {
                    removed: true,
                    ..ticking(vt::ZOMBIE)
                },
            ),
        ]);
        let mut graph = RidingGraph::new();
        seat(&mut graph, rider, root);
        let active = ReplicaRegistry::new(ViewRole::Active);
        let viewed = ReplicaRegistry::new(ViewRole::Viewed(0));
        let own = ReplicaFacts::new(&active, &facts_table);
        let far = ReplicaFacts::new(&viewed, &facts_table);
        assert_eq!(client_tick(&graph, root, &own), TickEligibility::Root);
        assert_eq!(client_tick(&graph, rider, &own), TickEligibility::Passenger);
        for skipped in [frozen, removed, unknown] {
            assert_eq!(client_tick(&graph, skipped, &own), TickEligibility::Skip);
        }
        for every in [root, rider, frozen, removed, unknown] {
            assert_eq!(client_tick(&graph, every, &far), TickEligibility::Skip);
        }
    }

    #[test]
    fn two_dragons_of_one_kind_get_different_movement_on_the_client() {
        let (dying, alive) = (key(1), key(2));
        let registry = ReplicaRegistry::new(ViewRole::Active);
        let mut facts_table = table(&[
            (
                dying,
                EndpointFact {
                    dead_or_dying: true,
                    ..mob(vt::ENDER_DRAGON)
                },
            ),
            (alive, mob(vt::ENDER_DRAGON)),
        ]);
        let graph = RidingGraph::<EntityKey>::new();
        {
            let facts = ReplicaFacts::new(&registry, &facts_table);
            assert_eq!(move_sim(dying, &facts), MoveSim::ServerAndClient);
            assert_eq!(move_sim(alive, &facts), MoveSim::AuthoritativeSide);
            assert!(can_simulate_movement(&graph, dying, Side::Client, &facts));
            assert!(!can_simulate_movement(&graph, alive, Side::Client, &facts));
        }
        facts_table.get_mut(alive).unwrap().dead_or_dying = true;
        let facts = ReplicaFacts::new(&registry, &facts_table);
        assert!(can_simulate_movement(&graph, alive, Side::Client, &facts));
    }
}
