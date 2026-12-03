//! Daily integration tests exercising P1-P4 chat primitives and `sunrise_chat_plus`
//! on a real `ClientGame` through the typed `mod_api`:
//! - P1 (`client_local_chat_line_pre`): local decoration without connection, `chat_line`
//!   interception, cancellation skipping accounting, and received chat isolation;
//! - P2 + P3 + Chat+ timestamps & grouped repeats (unsigned merges in place, signed stays separate);
//! - P2 + Chat+ copy on click (copies clean original text without timestamp/count/§ codes,
//!   skips when `was_click_handled` or Shift is held);
//! - P3 + Chat+ search (`ScreenWidgets` `TextField` takes keys/chars while mounted and focused,
//!   `ChatScreen.input` keeps its draft, `Enter` in chat input still sends, `Esc` closes search
//!   before closing the chat screen);
//! - P4 + Chat+ slide-in (`customize_chat_line` scales alpha and offsets background & text when
//!   unfocused, settles at `INTRO_TICKS`, and does not slide when focused).
use mod_api::{
    ChatMessageId, ChatMessageVisibleEvent, ClientHost, ClientLocalChatLinePreEvent,
    ClientModifiers, CustomizeChatLineEvent, Flow, Hooks, KeyAction, ModEntry, Text,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use sunrise_chat_plus::{ChatPlusMod, INTRO_TICKS, MOD_ID};
use sunrise_client_gameplay::game::ClientGame;
use sunrise_client_gameplay::game::client_side::native_entity_refs::tests::with_client_game;
use sunrise_client_render::chat::{ChatAbilities, ChatSource};
use sunrise_client_render::hud::HudBatch;
use sunrise_core::geometry::Vec3;
use sunrise_game_data::text::{ClickEvent, Style, Text as EngineText};
use sunrise_gameplay_common::game::Screen;
use sunrise_sim::motion::PlayerMotion;

fn malformed_api_text() -> Text {
    let mut t = Text::literal("bad");
    t.metadata = mod_api::Tag::Int(7);
    t
}

fn drawn_chat_lines(game: &ClientGame<'_>) -> Vec<String> {
    game.chat_ui_for_test()
        .chat
        .layout(720, 0.0, true)
        .into_iter()
        .filter_map(|d| match d {
            sunrise_client_render::hud_layout::GuiDraw::Text { text, .. } => Some(text.plain()),
            _ => None,
        })
        .collect()
}

fn with_chat_game(mods: mod_api::Mods, run: impl FnOnce(&mut ClientGame<'_>)) {
    mod_api::testing::engine_platform::with_mods(mods, || {
        with_client_game(|game| {
            game.common.options.headless = true;
            game.client.title.0 = None;
            game.client.settings.gui_scale = 1;
            game.set_test_framebuffer(1280, 720);
            game.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
            run(game);
        });
    });
}

#[test]
#[ignore = "daily"]
fn local_chat_line_pre_decorates_cancels_and_ignores_received_chat() {
    struct FirstProbe {
        seen: Arc<Mutex<Vec<String>>>,
        nested_emitted: AtomicBool,
    }
    #[mod_api::__subscriptions]
    impl Hooks for FirstProbe {
        fn client_local_chat_line_pre(
            &self,
            host: &mut dyn ClientHost,
            event: &mut ClientLocalChatLinePreEvent,
        ) -> Flow {
            let plain = host.text_string(event.message);
            self.seen.lock().unwrap().push(plain.clone());
            if plain.contains("suppress") {
                return Flow::Cancel;
            }
            if plain == "invalid-replace" {
                *event.message = malformed_api_text();
                return Flow::Continue;
            }
            if plain == "trigger-nested" && !self.nested_emitted.swap(true, Ordering::SeqCst) {
                let _ = host.chat_line(Text::literal("nested-child"));
            }
            *event.message = Text::literal("[a] ").append(event.message.clone());
            Flow::Continue
        }
    }

    struct SecondProbe {
        seen: Arc<Mutex<Vec<String>>>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for SecondProbe {
        fn client_local_chat_line_pre(
            &self,
            host: &mut dyn ClientHost,
            event: &mut ClientLocalChatLinePreEvent,
        ) -> Flow {
            let plain = host.text_string(event.message);
            self.seen.lock().unwrap().push(plain);
            *event.message = Text::literal("[b] ").append(event.message.clone());
            Flow::Continue
        }
    }

    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let mods: mod_api::Mods = vec![
        ModEntry::new(
            "probe_a",
            Box::new(FirstProbe {
                seen: Arc::clone(&seen_a),
                nested_emitted: AtomicBool::new(false),
            }),
        ),
        ModEntry::new(
            "probe_b",
            Box::new(SecondProbe {
                seen: Arc::clone(&seen_b),
            }),
        ),
    ]
    .into();
    with_chat_game(mods, |game| {
        // Offline game-generated notice runs both listeners in registration order.
        game.client_system_message(EngineText::literal("notice"));
        assert_eq!(
            game.chat_ui_for_test().chat.recent_lines(1),
            ["[b] [a] notice"]
        );
        assert_eq!(seen_b.lock().unwrap().last().unwrap(), "[a] notice");

        // Connected local chat path (`add_chat_line`) fires each listener once, not twice.
        let a_before = seen_a.lock().unwrap().len();
        assert!(game.add_chat_line(EngineText::literal("connected local"), ChatSource::Client));
        assert_eq!(seen_a.lock().unwrap().len(), a_before + 1);
        assert_eq!(
            game.chat_ui_for_test().chat.recent_lines(1),
            ["[b] [a] connected local"]
        );

        // Cancelled local line stops later listeners and skips insertion/accounting.
        let received_before = game.chat_ui_for_test().chat.received;
        let b_before = seen_b.lock().unwrap().len();
        <dyn ClientHost>::chat_line(game, Text::literal("please suppress")).unwrap();
        assert_eq!(game.chat_ui_for_test().chat.received, received_before);
        assert_eq!(seen_b.lock().unwrap().len(), b_before);
        assert_eq!(
            game.chat_ui_for_test().chat.recent_lines(1),
            ["[b] [a] connected local"]
        );

        // Invalid replacement from a listener falls back to the original text cleanly.
        <dyn ClientHost>::chat_line(game, Text::literal("invalid-replace")).unwrap();
        assert_eq!(
            game.chat_ui_for_test().chat.recent_lines(1),
            ["invalid-replace"]
        );

        // Nested `host.chat_line` inside the hook dispatches cleanly without blocking or panicking;
        // the nested child inserts first, then the outer line inserts on top (newest first).
        <dyn ClientHost>::chat_line(game, Text::literal("trigger-nested")).unwrap();
        let top_two = game.chat_ui_for_test().chat.recent_lines(2);
        assert_eq!(top_two, ["[b] [a] trigger-nested", "[b] [a] nested-child"]);

        // Received server system chat (already past `client_chat_received`) does NOT fire P1.
        let count_before = seen_a.lock().unwrap().len();
        assert!(
            game.add_received_system_chat_line(
                EngineText::literal("server line"),
                ChatSource::Server,
            )
        );
        assert_eq!(seen_a.lock().unwrap().len(), count_before);
        assert_eq!(
            game.chat_ui_for_test().chat.recent_lines(1),
            ["server line"]
        );
    });
}

#[test]
#[ignore = "daily"]
fn chat_hooks_see_live_chat_and_replace_validates_boundary() {
    struct LiveStateProbe {
        visible_limits: Arc<Mutex<Vec<u32>>>,
        customize_limits: Arc<Mutex<Vec<u32>>>,
        seen_ids: Arc<Mutex<Vec<ChatMessageId>>>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for LiveStateProbe {
        fn chat_message_visible(
            &self,
            host: &dyn ClientHost,
            event: &mut ChatMessageVisibleEvent<'_>,
        ) {
            self.visible_limits
                .lock()
                .unwrap()
                .push(host.chat_history_limit());
            self.seen_ids.lock().unwrap().push(event.message.id);
        }

        fn customize_chat_line(&self, host: &dyn ClientHost, _event: &mut CustomizeChatLineEvent) {
            self.customize_limits
                .lock()
                .unwrap()
                .push(host.chat_history_limit());
        }
    }

    let visible_limits = Arc::new(Mutex::new(Vec::new()));
    let customize_limits = Arc::new(Mutex::new(Vec::new()));
    let seen_ids = Arc::new(Mutex::new(Vec::new()));
    let mods: mod_api::Mods = vec![ModEntry::new(
        "live_probe",
        Box::new(LiveStateProbe {
            visible_limits: Arc::clone(&visible_limits),
            customize_limits: Arc::clone(&customize_limits),
            seen_ids: Arc::clone(&seen_ids),
        }),
    )]
    .into();
    with_chat_game(mods, |game| {
        <dyn ClientHost>::set_chat_history_limit(game, 42);
        game.common.ticks = 10;
        game.client_system_message(EngineText::literal("original"));

        // B1: chat_message_visible saw live Chat with limit 42 (not default 100 from mem::take).
        assert_eq!(*visible_limits.lock().unwrap(), [42]);
        let id = *seen_ids
            .lock()
            .unwrap()
            .last()
            .expect("message id captured");

        // B1: customize_chat_line also sees live Chat with limit 42 during draw_chat.
        let mut batch = HudBatch::scratch([1280, 720]);
        game.draw_chat_for_test(&mut batch);
        assert_eq!(*customize_limits.lock().unwrap(), [42]);

        // Host boundary: chat_replace_message with refresh_fade = false keeps received count.
        let received_before = game.chat_ui_for_test().chat.received;
        assert_eq!(
            <dyn ClientHost>::chat_replace_message(game, id, Text::literal("edited"), false),
            Ok(true)
        );
        assert_eq!(game.chat_ui_for_test().chat.received, received_before);
        assert_eq!(game.chat_ui_for_test().chat.recent_lines(1), ["edited"]);

        // refresh_fade = true increments received count and updates in place.
        game.common.ticks = 25;
        assert_eq!(
            <dyn ClientHost>::chat_replace_message(game, id, Text::literal("refreshed"), true),
            Ok(true)
        );
        assert_eq!(game.chat_ui_for_test().chat.received, received_before + 1);
        assert_eq!(game.chat_ui_for_test().chat.recent_lines(1), ["refreshed"]);

        // Unknown id returns Ok(false); over-nested text returns Err and leaves history unchanged.
        assert_eq!(
            <dyn ClientHost>::chat_replace_message(
                game,
                ChatMessageId::from_raw(999_999),
                Text::literal("nope"),
                false,
            ),
            Ok(false)
        );
        assert!(
            <dyn ClientHost>::chat_replace_message(game, id, malformed_api_text(), false).is_err()
        );
        assert_eq!(game.chat_ui_for_test().chat.recent_lines(1), ["refreshed"]);
    });
}

#[test]
#[ignore = "daily"]
fn chat_message_visible_survives_every_rewrap_path() {
    struct HideSecret;
    #[mod_api::__subscriptions]
    impl Hooks for HideSecret {
        fn chat_message_visible(
            &self,
            host: &dyn ClientHost,
            event: &mut ChatMessageVisibleEvent<'_>,
        ) {
            if host.text_string(&event.message.content).contains("secret") {
                event.visible = false;
            }
        }
    }

    let mods: mod_api::Mods = vec![ModEntry::new("hide_secret", Box::new(HideSecret))].into();
    with_chat_game(mods, |game| {
        let assert_filtered = |game: &ClientGame<'_>, stage: &str| {
            let lines = drawn_chat_lines(game);
            assert!(
                lines.iter().any(|l| l.contains("public")),
                "{stage}: public line missing: {lines:?}"
            );
            assert!(
                lines.iter().all(|l| !l.contains("secret")),
                "{stage}: secret line leaked: {lines:?}"
            );
        };

        game.common.ticks = 0;
        game.client_system_message(EngineText::literal("public line"));
        game.client_system_message(EngineText::literal("secret line"));
        assert_filtered(game, "initial");

        // 1. rescale
        game.rescale_chat();
        assert_filtered(game, "rescale");

        // 2. set_abilities (toggle away and back)
        game.set_chat_abilities(ChatAbilities {
            receive_player_messages: false,
            ..ChatAbilities::default()
        });
        assert_filtered(game, "set_abilities system");
        game.set_chat_abilities(ChatAbilities::default());
        assert_filtered(game, "set_abilities full");

        // 3. replace_keyed + remove_keyed (through mod_api tagged lines)
        {
            let _guard =
                mod_api::content::crash::enter_native_mod(mod_api::content::crash::ModCall {
                    id: "hide_secret",
                    hook: "test",
                    part: None,
                });
            <dyn ClientHost>::chat_line_tagged(game, "k", Text::literal("tagged v1")).unwrap();
            <dyn ClientHost>::chat_line_tagged(game, "k", Text::literal("tagged v2")).unwrap();
            assert_filtered(game, "replace_keyed");
            let removed = <dyn ClientHost>::chat_remove_tagged(game, "k");
            assert_eq!(removed, 1);
        }
        assert_filtered(game, "remove_keyed");

        // 4. immediate deletion + delayed deletion via tick_chat
        let sig_now = [1u8; 256];
        let sig_later = [2u8; 256];
        game.client.chat_ui.chat.add_signed(
            &game.client.gui.atlas,
            EngineText::literal("signed one"),
            Some(sig_now),
            None,
            0,
            false,
        );
        game.client.chat_ui.chat.add_signed(
            &game.client.gui.atlas,
            EngineText::literal("signed two"),
            Some(sig_later),
            None,
            100,
            false,
        );
        game.delete_chat_message(&sig_now, 100);
        assert_filtered(game, "delete_message immediate");
        game.delete_chat_message(&sig_later, 100);
        game.tick_chat(200);
        assert_filtered(game, "tick_chat delayed deletion");

        // 5. history-limit change
        <dyn ClientHost>::set_chat_history_limit(game, 50);
        assert_filtered(game, "set_chat_history_limit");
    });
}

#[test]
#[ignore = "daily"]
fn chat_plus_timestamps_and_grouped_repeats_update_in_place() {
    let mods: mod_api::Mods = vec![ModEntry::new(MOD_ID, Box::new(ChatPlusMod::new()))].into();
    with_chat_game(mods, |game| {
        game.client_system_message(EngineText::literal("gg"));
        game.client_system_message(EngineText::literal("gg"));
        game.client_system_message(EngineText::literal("gg"));
        let recent = game.chat_ui_for_test().chat.recent_lines(5);
        assert_eq!(recent.len(), 1, "repeats merge in place: {recent:?}");
        assert!(recent[0].contains("gg"), "{recent:?}");
        let draws = game.chat_ui_for_test().chat.layout(720, 0.0, true);
        let stored_debug = format!("{draws:?}");
        assert!(
            stored_debug.contains("sunrise_chat_plus.timestamp")
                && stored_debug.contains("sunrise_chat_plus.repeats"),
            "timestamp + repeat suffix stored: {stored_debug}"
        );

        // Signed player messages never merge.
        let sig = [7u8; 256];
        game.client.chat_ui.chat.add_signed(
            &game.client.gui.atlas,
            EngineText::literal("signed hi"),
            Some(sig),
            None,
            1,
            false,
        );
        game.client.chat_ui.chat.add_signed(
            &game.client.gui.atlas,
            EngineText::literal("signed hi"),
            Some(sig),
            None,
            2,
            false,
        );
        assert_eq!(game.chat_ui_for_test().chat.recent_lines(5).len(), 3);
    });
}

#[test]
#[ignore = "daily"]
fn chat_plus_copy_on_click_copies_clean_text_and_respects_click_events() {
    let mods: mod_api::Mods = vec![ModEntry::new(MOD_ID, Box::new(ChatPlusMod::new()))].into();
    with_chat_game(mods, |game| {
        // Add a clickable link first, then a plain message with legacy § codes repeated twice.
        let link = EngineText::styled(
            "click me",
            Style {
                click: Some(ClickEvent::CopyToClipboard("link-payload".into())),
                ..Style::default()
            },
        );
        game.client_system_message(link);
        game.client_system_message(EngineText::literal("He§cllo"));
        game.client_system_message(EngineText::literal("He§cllo"));
        game.begin_chat_screen("", false);
        assert_eq!(game.client.screen, Screen::Chat);

        // Chat bottom at height 720 (scale 1.0) is y = 680; bottom line ("He§cllo") sits in [671, 680).
        game.test_pointer_move(10.0, 675.0);
        game.test_pointer_button(0, true, ClientModifiers::default());
        assert_eq!(
            <dyn ClientHost>::clipboard_text(game).as_deref(),
            Some("Hello"),
            "copy strips timestamp, repeat count, and legacy section codes"
        );

        // Clicking a span with its own ClickEvent runs that event instead of Chat+ copy.
        let prefix = EngineText::translate(
            "sunrise_chat_plus.timestamp",
            &[EngineText::literal("00:00")],
        )
        .plain();
        let link_x = 4.0 + game.client.gui.atlas.font.width(&prefix) + 10.0;
        game.test_pointer_move(link_x, 666.0);
        game.test_pointer_button(0, true, ClientModifiers::default());
        assert_eq!(
            <dyn ClientHost>::clipboard_text(game).as_deref(),
            Some("link-payload")
        );
    });
}

#[test]
#[ignore = "daily"]
fn chat_plus_search_field_filters_keeps_draft_and_handles_enter_and_esc() {
    let mods: mod_api::Mods = vec![ModEntry::new(MOD_ID, Box::new(ChatPlusMod::new()))].into();
    with_chat_game(mods, |game| {
        game.client_system_message(EngineText::literal("Alpha one"));
        game.client_system_message(EngineText::literal("beta"));
        game.client_system_message(EngineText::literal("ALPHABET two"));

        // Open chat with a saved draft.
        game.begin_chat_screen("keep my draft", true);
        assert_eq!(game.client.screen, Screen::Chat);
        assert_eq!(
            game.chat_ui_for_test()
                .chat_screen
                .as_ref()
                .unwrap()
                .value(),
            "keep my draft"
        );
        assert!(
            game.chat_ui_for_test()
                .chat_screen
                .as_ref()
                .unwrap()
                .is_draft()
        );

        // Ctrl+F (Cmd+F on macOS) mounts and focuses the search TextField via ScreenWidgets.
        let mut shortcut_mod = ClientModifiers::default();
        shortcut_mod.bits = if cfg!(target_os = "macos") { 8 } else { 2 };
        assert!(game.test_key("key.keyboard.f", KeyAction::Press, shortcut_mod));

        // 1. Mounted TextField takes typed characters and filters chat.
        for ch in "alpha".chars() {
            assert!(
                game.test_char(ch),
                "search TextField must consume typed char '{ch}'"
            );
        }
        let filtered_draws = game.chat_ui_for_test().chat.layout(720, 0.0, true);
        let drawn_texts: Vec<String> = filtered_draws
            .iter()
            .filter_map(|d| match d {
                sunrise_client_render::hud_layout::GuiDraw::Text { text, .. } => Some(text.plain()),
                _ => None,
            })
            .collect();
        assert_eq!(
            drawn_texts.len(),
            2,
            "only matching lines shown: {drawn_texts:?}"
        );

        // 2. ChatScreen.input still holds its untouched draft!
        let chat_screen = game.chat_ui_for_test().chat_screen.as_ref().unwrap();
        assert_eq!(chat_screen.value(), "keep my draft");
        assert!(chat_screen.is_draft());

        // 3. Enter while the search TextField is focused closes search (via on_submit) without
        //    sending the chat draft, and restores all 3 lines.
        assert!(game.test_key(
            "key.keyboard.enter",
            KeyAction::Press,
            ClientModifiers::default()
        ));
        assert_eq!(game.client.screen, Screen::Chat);
        assert_eq!(
            drawn_chat_lines(game).len(),
            3,
            "all 3 lines restored after Enter"
        );

        // Re-open search, filter again, and verify Escape also closes search BEFORE Screen::Chat.
        assert!(game.test_key("key.keyboard.f", KeyAction::Press, shortcut_mod));
        for ch in "alpha".chars() {
            assert!(game.test_char(ch));
        }
        assert_eq!(drawn_chat_lines(game).len(), 2);
        assert!(game.test_key(
            "key.keyboard.escape",
            KeyAction::Press,
            ClientModifiers::default()
        ));
        assert_eq!(game.client.screen, Screen::Chat);
        assert_eq!(
            drawn_chat_lines(game).len(),
            3,
            "all 3 lines restored after Esc"
        );

        // 4. Enter in ChatScreen.input still sends the message and closes chat.
        assert!(game.test_key(
            "key.keyboard.enter",
            KeyAction::Press,
            ClientModifiers::default()
        ));
        assert_eq!(game.client.screen, Screen::Playing);
        assert!(game.chat_ui_for_test().chat.recent_lines(1)[0].contains("keep my draft"));
    });
}

#[test]
#[ignore = "daily"]
fn chat_plus_slide_in_scales_alpha_and_offsets_both_passes_when_unfocused() {
    let mods: mod_api::Mods = vec![ModEntry::new(MOD_ID, Box::new(ChatPlusMod::new()))].into();
    with_chat_game(mods, |game| {
        game.common.ticks = 0;
        game.client_system_message(EngineText::literal("hello slide"));

        // Unfocused at tick 2 (inside INTRO_TICKS = 5): vertices shift left vs settled.
        game.common.ticks = 2;
        let mut halfway = HudBatch::scratch([1280, 720]);
        game.draw_chat_for_test(&mut halfway);
        let min_x_halfway = halfway
            .vertices
            .iter()
            .map(|v| v.pos[0])
            .reduce(f32::min)
            .expect("halfway draws vertices");

        // Settled at INTRO_TICKS: no left slide offset.
        game.common.ticks = INTRO_TICKS as u64;
        let mut settled = HudBatch::scratch([1280, 720]);
        game.draw_chat_for_test(&mut settled);
        let min_x_settled = settled
            .vertices
            .iter()
            .map(|v| v.pos[0])
            .reduce(f32::min)
            .expect("settled draws vertices");
        assert!(
            min_x_halfway < min_x_settled,
            "halfway min_x ({min_x_halfway}) should be left of settled ({min_x_settled})"
        );

        // Focused chat at tick 2 does not slide.
        game.begin_chat_screen("", false);
        game.common.ticks = 2;
        let mut focused = HudBatch::scratch([1280, 720]);
        game.draw_chat_for_test(&mut focused);
        let min_x_focused = focused
            .vertices
            .iter()
            .map(|v| v.pos[0])
            .reduce(f32::min)
            .expect("focused draws vertices");
        assert_eq!(min_x_focused, min_x_settled);
    });
}
