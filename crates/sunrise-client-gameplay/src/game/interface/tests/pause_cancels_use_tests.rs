//! `Minecraft.pauseGame` ends an item use with `CANCEL_USE_ITEM`, never `RELEASE_USE_ITEM`.
use crate::game::{
    ClientGame, ClientTurn,
    client_side::native_client_session::tests::{finish_login, logged_client},
    native_entity_refs::tests::with_client_game,
};
use std::time::{Duration, Instant};
use sunrise_client::debug_keys::DebugHost as _;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::Screen;
use sunrise_items::items::ItemStack;
use sunrise_protocol::{
    connection::Connection,
    packets::play::{PlayerAction, PlayerActionKind, Serverbound as S},
};
use sunrise_sim::motion::PlayerMotion;
use winit::keyboard::KeyCode;

fn actions(server: &mut Connection) -> Vec<PlayerAction> {
    let mut actions = Vec::new();
    while let Ok((id, body)) = server.recv() {
        if let Ok(S::PlayerAction(action)) = S::decode(id, &body) {
            actions.push(action);
        }
    }
    actions
}

type Pause = fn(&mut ClientGame<'_>, &mut ClientTurn);

#[test]
#[ignore = "daily"]
fn every_way_to_pause_cancels_a_drawn_bow() {
    let ways: [(&str, Pause); 3] = [
        ("Escape", |game, lp| {
            game.key_pressed(lp, KeyCode::Escape, KeyCode::Escape)
                .unwrap();
        }),
        ("F3+Escape", |game, lp| {
            crate::game::client_side::debug_keys::Host::new(game, lp).pause_game(true);
        }),
        ("a lost focus", |game, lp| {
            game.client.focus_lost = Instant::now().checked_sub(Duration::from_secs(1));
            game.pause_if_inactive(lp);
            game.client.focus_lost = None;
        }),
    ];
    with_client_game(|game| {
        game.with_here(|game, lp| {
            let mut server = Connection::local(logged_client(game, lp));
            let timeout = |server: &Connection, millis| {
                let timeout = Some(Duration::from_millis(millis));
                server.reader.set_read_timeout(timeout).unwrap();
            };
            timeout(&server, 5000);
            finish_login(game, lp, &mut server);
            timeout(&server, 200);
            let player = PlayerMotion::new(game.motion, Vec3::ZERO);
            lp.common.pl.player.set_live(player);
            game.common.options.no_pause = false;
            let bow = ItemStack::new("minecraft:bow", 1);
            let slot = lp.common.pl.selected;
            lp.common.pl.inventory[slot] = Some(bow.clone());
            for (way, pause) in ways {
                game.client.screen = Screen::Playing;
                lp.common.pl.using = Some((slot, 20));
                lp.common.pl.use_start.item = Some(bow.clone());
                actions(&mut server);
                pause(game, lp);
                assert_eq!(game.client.screen, Screen::Paused, "{way}");
                assert!(lp.common.pl.using.is_none(), "{way}");
                let cancel = PlayerAction {
                    action: PlayerActionKind::CancelUseItem,
                    pos: [0; 3],
                    direction: 0,
                    sequence: 0,
                };
                assert_eq!(actions(&mut server), [cancel], "{way}");

                // Nothing in use: a pause sends nothing.
                game.client.screen = Screen::Playing;
                pause(game, lp);
                assert!(actions(&mut server).is_empty(), "{way}");
            }
        });
    });
}
