use super::*;

/// A 26.4 server's jukebox window (`MenuType` id 8) and an id no menu type has: each is refused
/// by name or id, is answered with its close, and opens no other menu's screen.
#[test]
#[ignore = "daily"]
fn a_jukebox_or_unknown_menu_is_closed_and_named() {
    use crate::game::server_side::native_entity_refs::tests::with_client_game;
    use sunrise_core::nbt::Tag;
    use sunrise_gameplay_common::game::Screen;
    use sunrise_protocol::packets::play::{self, Clientbound as C};

    with_client_game(|game| {
        game.with_here(|game, lp| {
            let (mut reader, _writer) = connect_menu_test(game, lp);
            spawn_menu_test(game, lp);
            let menus = game.client.remote.as_ref().unwrap().builtin.clone();
            let menus = menus.get("minecraft:menu").unwrap();
            assert_eq!(menus.id("minecraft:jukebox"), Some(8));
            for (container, menu, notice) in [
                (5, 8, "(Sunrise cannot show minecraft:jukebox screens yet)"),
                (6, 9999, "(The server opened an unknown menu type, id 9999)"),
            ] {
                game.handle_packet(
                    lp,
                    C::OpenScreen(play::OpenScreen {
                        container,
                        menu,
                        title: Tag::String("Playlist".into()),
                    }),
                )
                .unwrap();
                assert_eq!(game.client.screen, Screen::Playing);
                assert!(game.client.remote.as_ref().unwrap().menu.as_ref().is_none());
                assert_eq!(game.client.chat_ui.chat.recent_lines(1), [notice]);
                let closed = (0..32).find_map(|_| {
                    let (id, body) = reader.recv().ok()?;
                    match play::Serverbound::decode(id, &body).unwrap() {
                        play::Serverbound::ContainerClose(close) => Some(close.container),
                        _ => None,
                    }
                });
                assert_eq!(closed, Some(container));
            }
        });
    });
}
