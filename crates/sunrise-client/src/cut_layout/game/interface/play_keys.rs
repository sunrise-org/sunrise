#![cfg(test)]
#[cfg(test)]
pub(crate) mod pause_close_tests {
    use crate::game::server_side::native_entity_refs::tests::{
        with_client_game, with_game_role_client,
    };
    use mod_api::{ClientHost, Hooks, ModEntry, ScreenOpening, ScreenOpeningEvent};
    use std::sync::{Arc, Mutex};
    use sunrise_gameplay_common::game::{Screen, execution_role::ExecutionRole};
    use sunrise_protocol::packets::play::Serverbound as S;
    use winit::keyboard::KeyCode;

    struct VetoOpening(&'static str, Arc<Mutex<Vec<&'static str>>>);

    #[mod_api::__subscriptions]
    impl Hooks for VetoOpening {
        fn screen_opening(
            &self,
            _host: &dyn ClientHost,
            event: &mut ScreenOpeningEvent<'_>,
        ) -> Option<ScreenOpening> {
            self.1.lock().unwrap().push(event.new.id);
            (event.new.id == self.0).then_some(ScreenOpening::Cancel)
        }
    }

    #[test]
    #[ignore = "daily"]
    fn escape_releases_the_pointer_only_if_the_pause_menu_opens() {
        let root = crate::prepared_test_root::prepared_root(&[&["facts.json", "registries.json"]]);
        let cancelled = vec![ModEntry::new(
            "veto",
            Box::new(VetoOpening("paused", Arc::default())),
        )]
        .into();
        for (mods, screen, grabbed) in [
            (cancelled, Screen::Playing, true),
            (mod_api::Mods::default(), Screen::Paused, false),
        ] {
            mod_platform::testing::with_mods(mods, || {
                with_game_role_client(root.clone(), ExecutionRole::Client, |game| {
                    game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        sunrise_core::geometry::Vec3::ZERO,
                    ));
                    assert_eq!(game.client.screen, Screen::Playing);
                    game.client.pause_menu = false;
                    game.options.offscreen = true;
                    game.client.focused = true;
                    game.capture(true);
                    assert!(game.client.captured);
                    game.key_pressed(KeyCode::Escape, KeyCode::Escape).unwrap();
                    assert_eq!(game.client.screen, screen);
                    assert_eq!(game.client.captured, grabbed);
                    assert_eq!(game.client.pause_menu, screen == Screen::Paused);
                });
            });
        }
    }

    #[test]
    #[ignore = "daily"]
    fn cancelling_inventory_opening_preserves_the_gameplay_pointer_grab() {
        let root = crate::prepared_test_root::prepared_root(&[&["facts.json", "registries.json"]]);
        let offered = Arc::new(Mutex::new(Vec::new()));
        let mods = vec![ModEntry::new(
            "veto",
            Box::new(VetoOpening("inventory", offered.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_game_role_client(root, ExecutionRole::Client, |game| {
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    sunrise_core::geometry::Vec3::ZERO,
                ));
                assert_eq!(game.client.screen, Screen::Playing);
                game.options.offscreen = true;
                game.client.focused = true;
                game.capture(true);
                assert!(game.client.captured);
                game.common.craft_size = 3;
                game.client.screen = Screen::Inventory;
                game.level.recipe_book.open[sunrise_sim::recipe_book::BookType::Crafting.index()] =
                    true;
                game.ensure_recipe_search();
                assert!(game.recipe_focus_search());
                game.client.screen = Screen::Playing;

                game.key_pressed(KeyCode::KeyE, KeyCode::KeyE).unwrap();
                game.handle_play_keybinds();
                assert_eq!(game.client.screen, Screen::Playing);
                assert!(game.client.captured);
                assert_eq!(game.common.craft_size, 3);
                assert_eq!(*offered.lock().unwrap(), ["inventory"]);

                game.client.screen = Screen::Inventory;
                assert!(
                    game.recipe_search_focused(),
                    "the recipe book was not reset"
                );
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn rejected_screen_changes_keep_held_keys_options_menu_and_pause_focus() {
        use sunrise_client::{debug_keys::KeyAction, options_ui::Page, shader_pack_list};
        use sunrise_client_gameplay::game::EventLoopCtl;
        use winit::event_loop::ControlFlow;

        struct TestLoop;
        impl EventLoopCtl for TestLoop {
            fn exit(&self) {}
            fn set_control_flow(&self, _: ControlFlow) {}
        }

        struct Veto(Arc<Mutex<Vec<&'static str>>>);

        #[mod_api::__subscriptions]
        impl Hooks for Veto {
            fn screen_opening(
                &self,
                _host: &dyn ClientHost,
                event: &mut ScreenOpeningEvent<'_>,
            ) -> Option<ScreenOpening> {
                self.0.lock().unwrap().push(event.new.id);
                matches!(event.new.id, "options" | "debug_options" | "playing")
                    .then_some(ScreenOpening::Cancel)
            }
        }

        let offered = Arc::new(Mutex::new(Vec::new()));
        let mods = vec![ModEntry::new("veto", Box::new(Veto(offered.clone())))].into();
        let root = crate::prepared_test_root::prepared_root(&[&["facts.json", "registries.json"]]);
        mod_platform::testing::with_mods(mods, || {
            with_game_role_client(root, ExecutionRole::Client, |game| {
                game.client.title.0 = None;
                game.insert_device_key(KeyCode::KeyW);
                game.client.chat_ui.options.open_at(true, Page::Sound);
                game.open_options_at(false, Page::Video);
                assert_eq!(game.client.screen, Screen::Playing);
                assert!(game.client.keys.raw(&KeyCode::KeyW));
                assert_eq!(game.client.chat_ui.options.page(), Page::Sound);
                assert_eq!(std::mem::take(&mut *offered.lock().unwrap()), ["options"]);

                let packs = vec![shader_pack_list::Entry {
                    file: "previous scan.zip".into(),
                }];
                game.client.settings.shader_packs = packs.clone();
                let (reply, _) = std::sync::mpsc::channel();
                game.control_command("options shader-packs", &reply, &TestLoop)
                    .unwrap();
                assert_eq!(game.client.screen, Screen::Playing);
                assert_eq!(game.client.chat_ui.options.page(), Page::Sound);
                assert_eq!(game.client.settings.shader_packs, packs);
                assert_eq!(std::mem::take(&mut *offered.lock().unwrap()), ["options"]);

                game.set_screen(Screen::Inventory);
                game.common.craft_size = 3;
                game.client.pause_menu = false;
                offered.lock().unwrap().clear();
                game.debug_key(KeyCode::F3, KeyAction::Press);
                game.debug_key(KeyCode::F6, KeyAction::Press);
                assert_eq!(game.client.screen, Screen::Inventory);
                assert_eq!(game.common.craft_size, 3, "the old menu was not closed");
                assert!(game.client.debug_options.is_none());
                assert!(!game.client.pause_menu);
                assert_eq!(
                    std::mem::take(&mut *offered.lock().unwrap()),
                    ["debug_options"]
                );

                game.set_screen(Screen::Paused);
                game.client.pause_focus = Some(0);
                offered.lock().unwrap().clear();
                game.execute_pause_action(0).unwrap();
                assert_eq!(game.client.screen, Screen::Paused);
                assert_eq!(game.client.pause_focus, Some(0));
                assert_eq!(std::mem::take(&mut *offered.lock().unwrap()), ["playing"]);
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn cancelling_pause_additions_keeps_the_pause_screen_and_pointer_free() {
        let offered = Arc::new(Mutex::new(Vec::new()));
        let mods = vec![ModEntry::new(
            "veto",
            Box::new(VetoOpening("dialog", offered.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_client_game(|game| {
                let _peer = crate::game::remote::tests::connect_menu_test(game);
                game.options.offscreen = true;
                game.client.focused = true;
                game.client.title.0 = None;
                game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    sunrise_core::geometry::Vec3::ZERO,
                ));
                let remote = game.client.remote.as_mut().unwrap();
                remote.level_load.finish();
                let registries = Arc::make_mut(&mut remote.registries);
                let dialog = sunrise_core::nbt::parse_snbt(
                    r#"{type:"minecraft:notice",title:"Server additions"}"#,
                )
                .unwrap()
                .0;
                registries.registries.insert(
                    "minecraft:dialog".into(),
                    vec![("test:additions".into(), Some(dialog))],
                );
                registries
                    .tags
                    .entry("minecraft:dialog".into())
                    .or_default()
                    .insert("minecraft:pause_screen_additions".into(), vec![0]);
                game.set_screen(Screen::Paused);
                game.client.pause_focus = Some(14);
                offered.lock().unwrap().clear();
                assert!(!game.client.captured);

                game.execute_pause_action(14).unwrap();
                assert_eq!(game.client.screen, Screen::Paused);
                assert_eq!(game.client.pause_focus, Some(14));
                assert!(!game.dialog_open());
                assert!(!game.client.captured);
                assert_eq!(*offered.lock().unwrap(), ["dialog"]);
            });
        });
    }

    /// On a server, Escape out of the inventory closes its menu with a
    /// ServerboundContainerClosePacket; Escape out of the pause menu sends
    /// nothing (PauseScreen.onClose only swaps the screen).
    #[test]
    #[ignore = "daily"]
    fn escape_out_of_the_pause_menu_closes_no_container() {
        with_client_game(|game| {
            let (mut peer, _writer) = crate::game::remote::tests::connect_menu_test(game);
            peer.set_read_timeout(Some(std::time::Duration::from_millis(50)))
                .unwrap();
            while peer.recv().is_ok() {}
            for (screen, closes) in [(Screen::Paused, 0), (Screen::Inventory, 1)] {
                game.set_screen(screen);
                game.key_pressed(KeyCode::Escape, KeyCode::Escape).unwrap();
                assert_eq!(game.client.screen, Screen::Playing);
                let mut sent = 0;
                while let Ok((id, bytes)) = peer.recv() {
                    if matches!(S::decode(id, &bytes), Ok(S::ContainerClose(_))) {
                        sent += 1;
                    }
                }
                assert_eq!(sent, closes, "Escape out of {screen:?}");
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod creative_close_tests {
    use mod_api::{ClientHost, Hooks, ModEntry, ScreenOpening, ScreenOpeningEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use sunrise_protocol::packets::play::Serverbound as S;
    use winit::keyboard::KeyCode;
    use {
        crate::game::server_side::native_entity_refs::tests::with_client_game,
        sunrise_gameplay_common::game::Screen,
    };

    /// Keeps the open screen while `veto` is set.
    struct Veto(Arc<AtomicBool>);
    #[mod_api::__subscriptions]
    impl Hooks for Veto {
        fn screen_opening(
            &self,
            _host: &dyn ClientHost,
            _event: &mut ScreenOpeningEvent<'_>,
        ) -> Option<ScreenOpening> {
            self.0
                .load(Ordering::SeqCst)
                .then_some(ScreenOpening::Cancel)
        }
    }

    /// On a server, leaving the creative inventory closes its menu, window 0, with one
    /// ServerboundContainerClosePacket (LocalPlayer.closeContainer), by Escape and by the
    /// inventory key; a close a mod vetoes keeps the screen and tells the server nothing.
    #[test]
    #[ignore = "daily"]
    fn leaving_the_creative_inventory_tells_the_server() {
        let veto = Arc::new(AtomicBool::new(true));
        let mods: mod_api::Mods = vec![ModEntry::new("veto", Box::new(Veto(veto.clone())))].into();
        mod_platform::testing::with_mods(mods, || {
            with_client_game(|game| {
                let (mut peer, _writer) = crate::game::remote::tests::connect_menu_test(game);
                peer.set_read_timeout(Some(std::time::Duration::from_millis(50)))
                    .unwrap();
                let closes = |peer: &mut sunrise_protocol::connection::ConnReader| {
                    let mut closed = Vec::new();
                    while let Ok((id, bytes)) = peer.recv() {
                        if let Ok(S::ContainerClose(p)) = S::decode(id, &bytes) {
                            closed.push(p.container);
                        }
                    }
                    closed
                };
                veto.store(false, Ordering::SeqCst);
                game.set_screen(Screen::Creative);
                closes(&mut peer);
                veto.store(true, Ordering::SeqCst);
                game.key_pressed(KeyCode::Escape, KeyCode::Escape).unwrap();
                assert_eq!(
                    game.client.screen,
                    Screen::Creative,
                    "a vetoed close keeps the screen"
                );
                assert!(closes(&mut peer).is_empty());
                veto.store(false, Ordering::SeqCst);
                for key in [KeyCode::Escape, KeyCode::KeyE] {
                    game.set_screen(Screen::Creative);
                    closes(&mut peer);
                    game.key_pressed(key, key).unwrap();
                    assert_eq!(game.client.screen, Screen::Playing, "{key:?}");
                    assert_eq!(closes(&mut peer), [0], "{key:?}");
                }
            });
        });
    }
}
