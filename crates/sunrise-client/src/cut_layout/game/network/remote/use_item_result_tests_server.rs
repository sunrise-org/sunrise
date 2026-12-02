#![cfg(feature = "client")]
use super::*;

#[test]
#[ignore = "daily"]
fn failed_item_part_still_tries_the_off_hand() {
    fn check<'g, S: sunrise_gameplay_common::game::SideGame<'g>>(
        observer: &Observer,
        game: &mut S,
        enter: impl Fn(
            &mut S,
            &mut dyn FnMut(&mut S, &mut sunrise_gameplay_common::game::Turn<S::TurnSide>),
        ),
        trigger: impl FnOnce(&mut S),
    ) {
        *observer.0.lock().unwrap() = Controls {
            part_answer: Some(Answer::Fail),
            ..Controls::default()
        };
        enter(game, &mut |game, lp| {
            let selected = lp.common.pl.selected;
            lp.common.pl.inventory[selected] = Some(ItemStack::new("minecraft:shield", 1));
            lp.common.pl.offhand = Some(ItemStack::new("minecraft:shield", 1));
            game.set_test_forced_hit(None);
            lp.common.pl.swing = Default::default();
        });
        trigger(game);
        let mut state = (false, false);
        enter(game, &mut |_, lp| {
            state = (lp.common.pl.swing.swinging(), lp.common.pl.using.is_some());
        });
        assert!(!state.0);
        assert!(!state.1);
        assert_eq!(
            observer
                .0
                .lock()
                .unwrap()
                .steps
                .iter()
                .filter(|step| **step == Step::ItemPart)
                .count(),
            2
        );
    }

    let observer = Observer::default();
    let mods: mod_api::Mods =
        vec![mod_api::ModEntry::new("failed", Box::new(observer.clone()))].into();
    sunrise_gameplay_common::game::api_values::install_parts(&mods).unwrap();
    mod_platform::testing::with_mods(mods, || {
        with_interaction_server_game(|game| {
            check(
                &observer,
                game,
                |game, f| game.with_turn(|game, lp| f(game, lp)),
                |game| {
                    game.with_turn(|game, lp| {
                        game.server.guest_use = None;
                        assert_eq!(game.use_item_as_player(lp).unwrap(), None);
                    });
                },
            );
        });
        with_interaction_client_game(|game| {
            check(
                &observer,
                game,
                |game, f| game.with_here(|game, lp| f(game, lp)),
                |game| {
                    game.with_here(|game, lp| {
                        game.remote_use_hands(lp, Hand::Main, mod_api::InteractionAttempt::Press, None);
                    });
                },
            );
        });
    });
}

#[test]
#[ignore = "daily"]
fn item_part_results_control_real_server_and_client_use() {
    fn check_answers<'g, S: InteractionSide<'g>>(
        observer: &Observer,
        game: &mut S,
        enter: impl Fn(
            &mut S,
            &mut dyn FnMut(&mut S, &mut sunrise_gameplay_common::game::Turn<S::TurnSide>),
        ),
        label: &str,
        mut before_use: impl FnMut(&mut S),
    ) {
        let client = S::IS_CLIENT;
        for (answer, handled, using, swing) in [
            (Answer::Consume, true, false, false),
            (Answer::Success, true, false, client),
            (Answer::SuccessServer, true, false, !client),
            (Answer::Fail, false, false, false),
            (Answer::Pass, true, true, false),
            (Answer::TryWithEmptyHand, true, true, false),
        ] {
            *observer.0.lock().unwrap() = Controls {
                part_answer: Some(answer),
                ..Controls::default()
            };
            enter(game, &mut |_, lp| {
                let selected = lp.common.pl.selected;
                lp.common.pl.inventory[selected] = Some(ItemStack::new("minecraft:shield", 1));
                lp.common.pl.offhand = None;
                lp.common.pl.using = None;
                lp.common.pl.swing = Default::default();
            });
            before_use(game);
            let mut actual = false;
            enter(game, &mut |game, lp| {
                actual = S::interaction_use_item_as_player(game, lp);
            });
            let mut state = (false, false);
            enter(game, &mut |_, lp| {
                state = (lp.common.pl.using.is_some(), lp.common.pl.swing.swinging());
            });
            assert_eq!(
                (actual, state.0, state.1),
                (handled, using, swing),
                "{label}, answer={answer:?}"
            );
        }
    }

    let observer = Observer::default();
    let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
        "results",
        Box::new(observer.clone()),
    )]
    .into();
    sunrise_gameplay_common::game::api_values::install_parts(&mods).unwrap();
    mod_platform::testing::with_mods(mods, || {
        with_interaction_server_game(|game| {
            for guest in [false, true] {
                check_answers(
                    &observer,
                    game,
                    |game, f| game.with_turn(|game, lp| f(game, lp)),
                    &format!("client=false, guest={guest}"),
                    |game| {
                        game.server.use_failed = false;
                        game.server.guest_use = guest
                            .then_some(sunrise_gameplay_common::game::GuestUse::Item(Hand::Main));
                    },
                );
            }
        });
        with_interaction_client_game(|game| {
            check_answers(
                &observer,
                game,
                |game, f| game.with_here(|game, lp| f(game, lp)),
                "client=true",
                |_| {},
            );
        });
    });
}

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;
