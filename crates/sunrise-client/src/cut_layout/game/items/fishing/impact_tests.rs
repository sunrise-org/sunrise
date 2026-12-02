//! Tick-level bobber impact payload, cancellation, gate and removal coverage.
use crate::game::server_side::native_projectiles::impact_probe::{Action, point, with_probe};
use std::sync::atomic::Ordering;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::fishing_common::Hook;
use sunrise_gameplay_common::game::fishing_common::State;
use sunrise_items::items::ItemStack;
use sunrise_sim::mobs::Mob;

fn cast(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
) {
    let mut h = Hook::remote(71, Vec3::new(0.5, 64.5, 0.5), [0, 0, 0, 71]);
    h.velocity = Vec3::new(4.0, 0.0, 0.0);
    game.install_fishing_hook(lp, h);
}

fn target(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
) {
    let state = game
        .pack
        .assets
        .registry
        .default_state("minecraft:target")
        .unwrap();
    lp.common.lv.world.set(2, 64, 0, state).unwrap();
}

#[test]
#[ignore = "daily"]
fn block_impact_reports_geometry_and_cancel_preserves_solid_collision() {
    for (action, power) in [(Action::Allow, 1), (Action::Cancel, 0)] {
        with_probe(action, true, |game, observed| {
            game.with_turn(|game, lp| {
                target(game, lp);
                cast(game, lp);
                game.tick_fishing(lp);
                let hits = observed.hits.lock().unwrap();
                assert_eq!(hits.len(), 1);
                let hit = &hits[0];
                assert_eq!(hit.projectile, 71);
                assert_eq!(hit.kind, "minecraft:fishing_bobber");
                assert_eq!(hit.owner, 7);
                assert_eq!(hit.dimension, "minecraft:overworld");
                assert_eq!(hit.entity, None);
                assert_eq!(hit.block, [2, 64, 0]);
                assert_eq!(hit.face, [-1, 0, 0]);
                point(hit.at, [2.0, 64.5, 0.5]);
                assert_eq!(
                    lp.common.pl.stats.get("custom", "minecraft:target_hit"),
                    power
                );
                let h = lp.common.pl.hook.as_ref().unwrap();
                assert_eq!(h.state, State::Flying);
                assert_eq!(h.velocity, Vec3::ZERO);
                assert!((h.position.x - 1.875).abs() < 1.0e-6);
            });
        });
    }
}

#[test]
#[ignore = "daily"]
fn entity_impact_includes_items_and_cancel_skips_hooking() {
    for item in [false, true] {
        for action in [Action::Allow, Action::Cancel] {
            with_probe(action, true, |game, observed| {
                game.with_turn(|game, lp| {
                    let (id, kind, x) = if item {
                        game.spawn_at_location(
                            lp,
                            Vec3::new(3.0, 64.375, 0.5),
                            0.0,
                            ItemStack::new("minecraft:stone", 1),
                        );
                        (
                            lp.common.lv.entities.dropped[0].core.id,
                            "minecraft:item",
                            2.875,
                        )
                    } else {
                        let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                        lp.common.lv.entities.mobs.push(Mob::new(
                            72,
                            kind,
                            Vec3::new(3.0, 64.0, 0.5),
                            0.0,
                        ));
                        (72, "minecraft:pig", 2.55)
                    };
                    cast(game, lp);
                    game.tick_fishing(lp);
                    let hits = observed.hits.lock().unwrap();
                    assert_eq!(hits.len(), 1);
                    assert_eq!(hits[0].entity, Some(id));
                    assert_eq!(hits[0].entity_kind, kind);
                    point(hits[0].at, [x, 64.5, 0.5]);
                    drop(hits);
                    let h = lp.common.pl.hook.as_ref().unwrap();
                    // FishingHook.onHitEntity sets hookedIn, then the current flying tick
                    // still moves. The next tick freezes and enters HOOKED_IN_ENTITY.
                    assert_eq!(h.state, State::Flying);
                    assert_eq!(h.position.x, 4.5);
                    if matches!(action, Action::Cancel) {
                        assert_eq!(h.hooked_in(), None);
                    } else {
                        assert_eq!(h.hooked_in(), Some(id));
                        assert_eq!(h.position, Vec3::new(4.5, 64.5, 0.5));
                        game.tick_fishing(lp);
                        let h = lp.common.pl.hook.as_ref().unwrap();
                        assert_eq!(h.state, State::Hooked(id));
                        assert_eq!(h.velocity, Vec3::ZERO);
                        assert_eq!(h.position, Vec3::new(4.5, 64.5, 0.5));
                        assert_eq!(observed.hits.lock().unwrap().len(), 1);
                    }
                })
            });
        }
    }
}

#[test]
#[ignore = "daily"]
fn bobbers_notify_before_entity_deflection_and_cancel_skips_it() {
    for action in [Action::Allow, Action::Cancel] {
        with_probe(action, true, |game, observed| {
            game.with_turn(|game, lp| {
                let kind = game
                    .res
                    .mob_types()
                    .get("minecraft:breeze")
                    .unwrap()
                    .clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(72, kind, Vec3::new(3.0, 64.0, 0.5), 0.0));
                cast(game, lp);
                game.tick_fishing(lp);
                let hits = observed.hits.lock().unwrap();
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].entity, Some(72));
                let h = lp.common.pl.hook.as_ref().unwrap();
                assert_eq!(h.state, State::Flying);
                assert_eq!(
                    h.last_deflected_by,
                    if matches!(action, Action::Cancel) {
                        None
                    } else {
                        Some(72)
                    }
                );
            });
        });
    }
}

#[test]
#[ignore = "daily"]
fn misses_water_and_the_closed_gate_emit_no_bobber_impact() {
    for case in 0..3 {
        with_probe(Action::Allow, case != 2, |game, observed| {
            game.with_turn(|game, lp| {
                if case == 1 {
                    let water = game
                        .pack
                        .assets
                        .registry
                        .default_state("minecraft:water")
                        .unwrap();
                    lp.common.lv.world.set(0, 64, 0, water).unwrap();
                } else if case == 2 {
                    target(game, lp);
                }
                cast(game, lp);
                game.tick_fishing(lp);
                assert!(observed.hits.lock().unwrap().is_empty());
                if case == 1 {
                    assert_eq!(lp.common.pl.hook.as_ref().unwrap().state, State::Bobbing);
                } else if case == 2 {
                    assert_eq!(lp.common.pl.stats.get("custom", "minecraft:target_hit"), 1);
                }
            })
        });
    }
}

#[test]
#[ignore = "daily"]
fn removing_a_bobber_in_its_impact_clears_the_line_without_rewards() {
    for action in [Action::Discard, Action::Remove] {
        with_probe(action, true, |game, observed| {
            game.with_turn(|game, lp| {
                target(game, lp);
                cast(game, lp);
                let handle = game.entity(lp, 71).unwrap();
                game.tick_fishing(lp);
                game.native_removals_flush(lp);
                assert_eq!(observed.hits.lock().unwrap().len(), 1);
                assert!(game.entity(lp, 71).is_none());
                assert_eq!(game.entity_position(lp, handle), None);
                assert!(
                    lp.common.pl.hook.is_none(),
                    "the owner's fishing line remains"
                );
                assert!(lp.common.lv.entities.dropped.is_empty());
                assert!(lp.common.lv.entities.orbs.is_empty());
                assert_eq!(observed.catches.load(Ordering::Relaxed), 0);
                assert_eq!(lp.common.pl.stats.get("custom", "minecraft:fish_caught"), 0);
                assert_eq!(lp.common.pl.stats.get("custom", "minecraft:target_hit"), 0);
            });
        });
    }
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
