//! Natural knots use the same numbered owner journal as other entities.
#![cfg(test)]
use super::native_entity_refs::tests::with_game;
use sunrise_gameplay_common::game::{Dim, commands_common::Target};
use sunrise_sim::{join_seq::residency::table::EntityLookup, mobs::leash::Holder};

fn tie_player_mob(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
    fence: [i32; 3],
) -> (u32, u32) {
    game.summon_with_nbt(lp, "minecraft:pig", fence.map(f64::from), "{}")
        .unwrap();
    let mob = lp.common.lv.entities.mobs.last().unwrap().core.id;
    assert!(game.set_leash(lp, Target::Mob(mob), Holder::Player, None));
    assert!(game.use_knot(lp, fence, false));
    let knot = lp.lv.knot_state.knot_ids[&fence];
    assert_ne!(knot, 0);
    // This assertion is also the allocation INSTALL mutant's observable failure.
    assert_eq!(game.natural_knot(lp, knot), Some(fence));
    (mob, knot)
}

#[test]
#[ignore = "daily"]
fn natural_knot_owner_survives_active_parked_reset_and_retires_at_last_holder() {
    with_game(|game| {
        game.with_turn(|game, lp| {
        game.reset_entity_residency(lp);
        let fence = [1, 70, 1];
        let (first, knot) = tie_player_mob(game, lp, fence);
        let (second, same_knot) = tie_player_mob(game, lp, fence);
        assert_eq!(knot, same_knot);
        assert_eq!(lp.common.lv.entities.knots.len(), 1);
        let join = lp.common.lv.entities.knots[0].join;
        // Leashable.dropLeash -> LeashFenceKnotEntity.notifyLeasheeRemoved:
        // one departing holder leaves the knot; the last discards it immediately.
        assert!(game.detach_leash(lp, Target::Mob(first), false));
        assert_eq!(game.natural_knot(lp, knot), Some(fence));
        assert_eq!(lp.common.lv.entities.knots[0].join, join);

        game.set_root_dim(lp, Dim::Nether).unwrap();
        let (nether_mob, nether_knot) = tie_player_mob(game, lp, fence);
        assert_ne!(
            knot, nether_knot,
            "ids are server-wide, not dimension-local"
        );
        assert_eq!(game.natural_knot(lp, knot), None);
        for _ in 0..2 {
            game.reset_entity_residency(lp);
            for (id, dim) in [(knot, Dim::Overworld), (nether_knot, Dim::Nether)] {
                assert!(
                    matches!(game.server_resident_entity(lp, id), EntityLookup::Found { location, value: Target::Knot(found) }
                    if found == id && location.owner.dimension == dim.key())
                );
            }
        }
        game.set_root_dim(lp, Dim::Overworld).unwrap();
        assert_eq!(game.natural_knot(lp, knot), Some(fence));
        assert_eq!(lp.common.lv.entities.knots[0].join, join);
        assert!(game.detach_leash(lp, Target::Mob(second), false));
        assert_eq!(game.server_resident_entity(lp, knot), EntityLookup::Missing);
        assert!(!lp.lv.knot_state.knot_ids.contains_key(&fence));
        assert!(lp.common.lv.entities.knots.is_empty());
        assert!(matches!(
            game.server_resident_entity(lp, nether_knot),
            EntityLookup::Found {
                value: Target::Knot(_),
                ..
            }
        ));
        game.set_root_dim(lp, Dim::Nether).unwrap();
        // The other canonical mutation is retargeting, not dropping the lead.
        assert!(game.set_leash(lp, Target::Mob(nether_mob), Holder::Player, None));
        assert_eq!(
            game.server_resident_entity(lp, nether_knot),
            EntityLookup::Missing
        );
        assert_eq!(game.resident_entities.table.get_mut().end_tick(), Ok(()));
    });
    });
}

#[test]
#[ignore = "daily"]
fn natural_knot_tick_cleanup_retires_a_removed_holder_and_fresh_tie_gets_a_new_id() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.reset_entity_residency(lp);
            let fence = [1, 70, 1];
            let (_, knot) = tie_player_mob(game, lp, fence);
            // A removal without a leash notification is reconciled by the existing
            // tracking cleanup, not by a hidden holder scan during lookup.
            lp.common.lv.entities.mobs[0].removed = true;
            assert_eq!(game.natural_knot(lp, knot), Some(fence));
            game.forget_untied_knots(lp);
            assert_eq!(game.server_resident_entity(lp, knot), EntityLookup::Missing);
            let (_, replacement) = tie_player_mob(game, lp, fence);
            assert_ne!(replacement, knot);
            assert_eq!(game.server_resident_entity(lp, 0), EntityLookup::Missing);
            assert_eq!(game.resident_entities.table.get_mut().end_tick(), Ok(()));
        });
    });
}

#[test]
#[ignore = "daily"]
fn natural_knot_last_boat_notification_excludes_its_old_resident_payload() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.reset_entity_residency(lp);
            let fence = [1, 70, 1];
            let (mob, knot) = tie_player_mob(game, lp, fence);
            game.summon_with_nbt(lp, "minecraft:oak_boat", [1.0, 70.0, 1.0], "{}")
                .unwrap();
            let boat = lp.common.lv.entities.boats[0].core.id;
            assert!(game.set_leash(lp, Target::Boat(boat), Holder::Knot(fence), None));
            assert!(game.detach_leash(lp, Target::Mob(mob), false));
            assert_eq!(game.natural_knot(lp, knot), Some(fence));
            // A copied boat is removed before its original payload is taken out
            // of the storage list; that old payload is not a remaining holder.
            let departing = lp.common.lv.entities.boats[0].clone();
            game.boat_removed(lp, &departing);
            assert_eq!(game.server_resident_entity(lp, knot), EntityLookup::Missing);
            lp.common.lv.entities.boats.remove(0);

            let (mob, knot) = tie_player_mob(game, lp, fence);
            game.summon_with_nbt(lp, "minecraft:oak_boat", [1.0, 70.0, 1.0], "{}")
                .unwrap();
            let boat = lp.common.lv.entities.boats[0].core.id;
            assert!(game.set_leash(lp, Target::Boat(boat), Holder::Knot(fence), None));
            assert!(game.detach_leash(lp, Target::Mob(mob), false));
            game.release_stored_boat_leash(lp, 0, false);
            assert_eq!(game.server_resident_entity(lp, knot), EntityLookup::Missing);
            assert_eq!(game.resident_entities.table.get_mut().end_tick(), Ok(()));
        });
    });
}
