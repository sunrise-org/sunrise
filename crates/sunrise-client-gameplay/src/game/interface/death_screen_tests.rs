//! The death screen's title-screen warning: Escape dismisses it (MC-254668).
use crate::game::native_entity_refs::tests::with_client_game;
use std::time::{Duration, Instant};
use sunrise_core::geometry::Vec3;
use sunrise_game_data::text::Text;
use sunrise_gameplay_common::game::Screen;
use sunrise_sim::motion::PlayerMotion;
use winit::keyboard::KeyCode;

/// A dead player on the death screen with the title-screen warning open,
/// past the 20-tick button delay, as if they had just clicked Title Screen.
fn dead_with_confirm(game: &mut crate::game::ClientGame<'_>) {
    game.client.screen = Screen::Dead;
    game.client.chat_ui.death_text = Some(Text::literal("You died"));
    game.client.chat_ui.died_at = Some(Instant::now() - Duration::from_secs(2));
    game.client.chat_ui.death_confirm = Some(Instant::now() - Duration::from_secs(2));
    game.client.death_focus = Some(0);
}

#[test]
fn escape_dismisses_the_death_warning_without_respawning() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            assert!(game.death_key(lp, KeyCode::Escape).unwrap());
            assert_eq!(game.client.screen, Screen::Dead);
            assert!(game.client.chat_ui.death_confirm.is_none());
            // Still dead: the cause line is still there, so no respawn ran.
            assert!(game.client.chat_ui.death_text.is_some());
            assert_eq!(game.client.death_focus, None);
        });
    });
}

#[test]
fn escape_via_key_pressed_dismisses_the_death_warning() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            game.key_pressed(lp, KeyCode::Escape, KeyCode::Escape)
                .unwrap();
            assert_eq!(game.client.screen, Screen::Dead);
            assert!(game.client.chat_ui.death_confirm.is_none());
            assert!(game.client.chat_ui.death_text.is_some());
        });
    });
}

#[test]
fn escape_via_close_screen_dismisses_the_death_warning() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            lp.common.pl.player.set_live(PlayerMotion::new(
                game.common.motion,
                Vec3::new(0.5, 65.0, 0.5),
            ));
            assert!(game.close_screen(lp));
            assert_eq!(game.client.screen, Screen::Dead);
            assert!(game.client.chat_ui.death_confirm.is_none());
            assert!(game.client.chat_ui.death_text.is_some());
        });
    });
}

#[test]
fn escape_inside_the_first_second_is_ignored() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            // Fresh dialog: the 20-tick delay has not passed.
            game.client.chat_ui.death_confirm = Some(Instant::now());
            assert!(!game.death_key(lp, KeyCode::Escape).unwrap());
            assert!(game.client.chat_ui.death_confirm.is_some());
            assert!(game.client.chat_ui.death_text.is_some());
        });
    });
}

#[test]
fn explicit_respawn_click_still_respawns() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            // The confirm's Respawn button: kind 0, payload 1.
            assert!(game.death_press_child(lp, 1).unwrap());
            assert!(game.client.chat_ui.death_confirm.is_none());
            // Respawn clears the cause line.
            assert!(game.client.chat_ui.death_text.is_none());
        });
    });
}

#[test]
fn enter_on_respawn_still_respawns() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            game.client.death_focus = Some(1);
            assert!(game.death_key(lp, KeyCode::Enter).unwrap());
            assert!(game.client.chat_ui.death_confirm.is_none());
            assert!(game.client.chat_ui.death_text.is_none());
        });
    });
}

#[test]
fn enter_on_title_screen_still_exits_to_the_title_screen() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            dead_with_confirm(game);
            assert!(game.death_key(lp, KeyCode::Enter).unwrap());
            assert!(game.client.chat_ui.death_confirm.is_none());
            // The world close was initiated.
            assert!(game.client.pending_save.0.is_some());
        });
    });
}
