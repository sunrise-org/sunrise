use std::sync::atomic::Ordering;
use sunrise_core::geometry::Vec3;
use sunrise_sim::thrown_trident::ThrownTrident;
use {
    crate::game::server_side::native_projectiles::impact_probe::Action,
    crate::game::server_side::native_projectiles::impact_probe::with_probe,
    sunrise_gameplay::game::native_entity_refs::tests::run_fresh_cases,
};

pub(crate) fn aim_trident_at_wall(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
) -> mod_api::EntityRef {
    let stone = game
        .pack
        .assets
        .registry
        .default_state("minecraft:stone")
        .unwrap();
    lp.common.lv.world.set(2, 64, 0, stone).unwrap();
    let mut t = ThrownTrident::remote(71, Vec3::new(0.5, 64.5, 0.5), 0.0, 0.0);
    t.core.velocity = Vec3::new(4.0, 0.0, 0.0);
    t.owner = 7;
    t.left_owner = true;
    t.has_been_shot = false;
    lp.common.lv.entities.tridents.push(t);
    game.native_joins_skip(lp);
    game.entity(lp, 71).unwrap()
}

#[test]
#[ignore = "daily"]
fn an_already_discarded_trident_is_not_ticked_before_sweep() {
    const CASE: &str = "SUNRISE_TRIDENT_DISCARD_BEFORE_TICK_CASE";
    if run_fresh_cases(
        "cut_layout::game::server_side::trident::impact_tests::an_already_discarded_trident_is_not_ticked_before_sweep",
        CASE,
        &["committed", "journaled"],
    ) {
        return;
    }
    let journaled = std::env::var(CASE).as_deref() == Ok("journaled");
    with_probe(Action::Allow, true, |game, observed| {
        game.with_turn(|game, lp| {
            let handle = aim_trident_at_wall(game, lp);
            let scope = game.storage_scope_guard(lp, journaled);
            let actor = &mut *scope.game;
            let slp = &mut *scope.lp;
            assert!(actor.entity_discard(slp, handle));
            assert!(actor.entity(slp, 71).is_none());
            let (age, at) = (
                slp.common.lv.entities.tridents[0].age,
                slp.common.lv.entities.tridents[0].core.position,
            );
            actor.tick_tridents(slp);
            assert_eq!(
                (
                    slp.common.lv.entities.tridents[0].age,
                    slp.common.lv.entities.tridents[0].core.position
                ),
                (age, at)
            );
            assert!(observed.hits.lock().unwrap().is_empty());
            assert_eq!(observed.lands.load(Ordering::Relaxed), 0);
            scope.close(true);
            game.native_removals_flush(lp);
            assert!(lp.common.lv.entities.tridents.is_empty());
            assert_eq!(*observed.leaves.lock().unwrap(), [71]);
        });
    });
}

use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
