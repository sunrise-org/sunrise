//! An effect a finished use adds keeps its whole duration through the tick the
//! use finishes on: `LivingEntity.baseTick` ticks the effects before
//! `updatingUsingItem` applies the new ones.

use crate::game::native_guest_turn_tests::with_resident_guests;
use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;
use sunrise_items::items::ItemStack;

/// Whether guest `conn` still uses an item, and its effects by id.
fn state(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
    conn: u32,
) -> (bool, Vec<(&'static str, i32)>) {
    game.as_player(lp, conn, |_, lp| {
        let mut effects: Vec<_> = lp
            .common
            .pl
            .potion_effects
            .list
            .iter()
            .map(|e| (e.id, e.duration))
            .collect();
        effects.sort_unstable();
        (lp.common.pl.using.is_some(), effects)
    })
    .unwrap()
}

#[test]
#[ignore = "daily"]
fn a_finished_use_gives_its_effects_their_whole_duration() {
    with_resident_guests(|game| {
        game.with_turn(|game, lp| {
            let apple = ItemStack::new("minecraft:golden_apple", 1);
            let potion = ItemStack::new("minecraft:potion", 1).with_potion("minecraft:swiftness");
            for (conn, stack) in [(12, apple), (13, potion)] {
                game.as_player(lp, conn, |game, lp| {
                    lp.common.pl.creative = false;
                    lp.common.pl.selected = 0;
                    lp.common.pl.inventory[0] = Some(stack);
                    game.server_set_acting_use(lp, true);
                    assert!(game.start_using_item(lp));
                })
                .unwrap();
            }
            // Both uses take 32 ticks.
            for tick in 1..32 {
                game.tick_guest_connections(lp, false).unwrap();
                for conn in [12, 13] {
                    assert_eq!(
                        state(game, lp, conn),
                        (true, vec![]),
                        "guest {conn}, tick {tick}"
                    );
                }
            }
            game.tick_guest_connections(lp, false).unwrap();
            assert_eq!(
                state(game, lp, 12),
                (false, vec![("absorption", 2400), ("regeneration", 100)])
            );
            assert_eq!(state(game, lp, 13), (false, vec![("speed", 3600)]));

            game.tick_guest_connections(lp, false).unwrap();
            assert_eq!(
                state(game, lp, 12),
                (false, vec![("absorption", 2399), ("regeneration", 99)])
            );
            assert_eq!(state(game, lp, 13), (false, vec![("speed", 3599)]));
        });
    });
}
