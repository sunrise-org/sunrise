//! The client reads an agent mod answers its replies with (#7300, P9): `chat_lines`,
//! `level_ready`, `open_dialog` and `chat_input`, each driven through its `ClientHost` method on
//! a fixture game in a process of its own.
use super::native_entity_refs::tests::with_client_game;
use mod_api::Text;
use sunrise_core::geometry::Vec3;
use sunrise_core::nbt::{Compound, Tag};
use sunrise_gameplay_common::game::Screen;
use sunrise_sim::motion::PlayerMotion;

const MODULE: &str = "game::client_side::native_client_reads_tests::";

fn own_process(test: &str, body: impl FnOnce()) {
    sunrise_gameplay_common::game::in_own_process(&format!("{MODULE}{test}"), body);
}

fn put_player(game: &mut crate::game::ClientGame<'_>) {
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
}

fn compound<const N: usize>(fields: [(&str, Tag); N]) -> Tag {
    let mut out = Compound::new();
    for (key, value) in fields {
        out.insert(key.into(), value);
    }
    Tag::Compound(out)
}

fn s(value: &str) -> Tag {
    Tag::String(value.into())
}

#[test]
#[ignore = "daily"]
fn chat_lines_reads_the_newest_whole_messages_oldest_first() {
    use mod_api::prelude::NetworkClientHost;
    own_process(
        "chat_lines_reads_the_newest_whole_messages_oldest_first",
        || {
            with_client_game(|game| {
                for line in ["one", "two", "three"] {
                    NetworkClientHost::chat_line(game, Text::literal(line)).unwrap();
                }
                assert_eq!(
                    NetworkClientHost::chat_lines(&*game, 2),
                    [Text::literal("two"), Text::literal("three")]
                );
                let all = NetworkClientHost::chat_lines(&*game, 100);
                assert_eq!(
                    all[all.len() - 3..],
                    [
                        Text::literal("one"),
                        Text::literal("two"),
                        Text::literal("three")
                    ]
                );
                assert_eq!(NetworkClientHost::chat_lines(&*game, 0), []);
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn level_ready_follows_the_wait_for_loaded_condition() {
    use mod_api::prelude::ClientViewClientHost;
    own_process("level_ready_follows_the_wait_for_loaded_condition", || {
        with_client_game(|game| {
            let saves = tempfile::tempdir().unwrap();
            game.player = None;
            game.client.title.0 = None;
            assert!(!ClientViewClientHost::level_ready(&*game), "no player");
            put_player(game);
            assert!(ClientViewClientHost::level_ready(&*game), "in the world");
            game.client.title.0 = Some(game.new_title(saves.path().to_path_buf()));
            assert!(!ClientViewClientHost::level_ready(&*game), "title screen");
        });
    });
}

#[test]
#[ignore = "daily"]
fn open_dialog_reads_the_definition_and_live_input_values() {
    use mod_api::prelude::ScreensClientHost;
    use mod_api::{DialogAfterAction, DialogBody, DialogInputValue, DialogKind};
    own_process(
        "open_dialog_reads_the_definition_and_live_input_values",
        || {
            with_client_game(|game| {
                put_player(game);
                game.set_screen(Screen::Playing);
                assert_eq!(ScreensClientHost::open_dialog(&*game), None);
                game.show_dialog(&compound([
                    ("type", s("minecraft:multi_action")),
                    ("title", s("Register")),
                    ("can_close_with_escape", Tag::Byte(0)),
                    // A pausing dialog must unpause after its action (`CommonDialogData`), so
                    // `after_action: none` needs `pause: false`.
                    ("pause", Tag::Byte(0)),
                    ("after_action", s("none")),
                    (
                        "body",
                        compound([
                            ("type", s("minecraft:plain_message")),
                            ("contents", s("Choose")),
                        ]),
                    ),
                    (
                        "inputs",
                        Tag::List(vec![
                            compound([
                                ("type", s("minecraft:text")),
                                ("key", s("name")),
                                ("label", s("Name")),
                                ("initial", s("abc")),
                            ]),
                            compound([
                                ("type", s("minecraft:boolean")),
                                ("key", s("agree")),
                                ("label", s("Agree")),
                                ("initial", Tag::Byte(1)),
                            ]),
                            compound([
                                ("type", s("minecraft:single_option")),
                                ("key", s("pick")),
                                ("label", s("Pick")),
                                (
                                    "options",
                                    Tag::List(vec![
                                        s("a"),
                                        compound([("id", s("b")), ("initial", Tag::Byte(1))]),
                                    ]),
                                ),
                            ]),
                            compound([
                                ("type", s("minecraft:number_range")),
                                ("key", s("count")),
                                ("label", s("Count")),
                                ("start", Tag::Float(0f32.to_bits())),
                                ("end", Tag::Float(10f32.to_bits())),
                                ("initial", Tag::Float(4f32.to_bits())),
                                ("step", Tag::Float(1f32.to_bits())),
                            ]),
                        ]),
                    ),
                    ("actions", Tag::List(vec![compound([("label", s("Go"))])])),
                ]));
                let view = ScreensClientHost::open_dialog(&*game).expect("the dialog is open");
                assert_eq!(view.kind, DialogKind::MultiAction);
                assert_eq!(view.title, Text::literal("Register"));
                assert_eq!(view.body, [DialogBody::Message(Text::literal("Choose"))]);
                assert_eq!(view.buttons, [Text::literal("Go")]);
                assert!(!view.can_close_with_escape);
                assert_eq!(view.after_action, DialogAfterAction::None);
                let values = |view: &mod_api::DialogView| {
                    view.inputs
                        .iter()
                        .map(|i| (i.key.clone(), i.value.clone()))
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    values(&view),
                    [
                        ("name".to_owned(), DialogInputValue::Text("abc".into())),
                        ("agree".to_owned(), DialogInputValue::Boolean(true)),
                        (
                            "pick".to_owned(),
                            DialogInputValue::SingleOption("b".into())
                        ),
                        ("count".to_owned(), DialogInputValue::NumberRange(4.0)),
                    ]
                );
                // Typed text is read from the box, not the initial value.
                assert!(game.dialog_type("d"));
                let view = ScreensClientHost::open_dialog(&*game).unwrap();
                assert_eq!(view.inputs[0].value, DialogInputValue::Text("abcd".into()));
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn chat_input_reads_the_box_and_its_shown_suggestions() {
    use mod_api::prelude::{NetworkClientHost, ScreensClientHost};
    use winit::keyboard::KeyCode;
    own_process("chat_input_reads_the_box_and_its_shown_suggestions", || {
        with_client_game(|game| {
            put_player(game);
            game.ui.registries.players = vec!["Steve".into(), "Steven".into()];
            assert_eq!(ScreensClientHost::chat_input(&*game), None);
            NetworkClientHost::open_chat(game, "hi St").unwrap();
            let input = ScreensClientHost::chat_input(&*game).expect("the chat is open");
            assert_eq!(input.text, "hi St");
            assert_eq!(input.suggestions, None);
            game.chat_key_code(KeyCode::Tab, None);
            let suggestions = ScreensClientHost::chat_input(&*game)
                .unwrap()
                .suggestions
                .expect("Tab shows the player names");
            assert_eq!(suggestions.entries, ["Steve", "Steven"]);
            assert_eq!(suggestions.selected, 0);
        });
    });
}

/// `ClientInputClientHost::inject_window_focus` (#7300): the event goes through the window's own
/// focus path, so the focus the game reads (`window_focused`) follows it both ways.
#[test]
#[ignore = "daily"]
fn inject_window_focus_moves_the_focus_the_game_reads() {
    use mod_api::prelude::{ClientInputClientHost, ScreensClientHost};
    own_process("inject_window_focus_moves_the_focus_the_game_reads", || {
        with_client_game(|game| {
            put_player(game);
            game.set_screen(Screen::Playing);
            assert!(ClientInputClientHost::inject_window_focus(&mut *game, true));
            assert!(ScreensClientHost::window_focused(&*game));
            assert!(ClientInputClientHost::inject_window_focus(
                &mut *game, false
            ));
            assert!(!ScreensClientHost::window_focused(&*game));
            assert!(ClientInputClientHost::inject_window_focus(&mut *game, true));
            assert!(ScreensClientHost::window_focused(&*game));
        });
    });
}
