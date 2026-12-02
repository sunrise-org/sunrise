//! A mod changes the player's options, a vanilla key binding and the open options screen through
//! the client host, as the options screens do: the change reads back, applies, and is saved to
//! `options.txt`; a refused value becomes the option's default; a refused key binding changes
//! nothing.
use mod_api::prelude::{ClientInputClientHost, ClientOptionsClientHost};
use mod_api::{MappingError, VanillaScreen};
use sunrise_client::options_ui::Page;
use sunrise_gameplay_common::game::Screen;
use {
    crate::game::server_side::native_entity_refs::tests::with_client_game,
    sunrise_gameplay::game::native_entity_refs::tests::run_fresh_cases,
};

/// Each setter changes what the mod changed and saves it, leaves the rest (a session VSync
/// included) as it was, and a refused value becomes the default; `set_key_mapping` rebinds and
/// saves, refusing an unknown mapping or key; `open_screen` opens the asked page.
#[test]
#[ignore = "daily"]
fn a_mod_sets_options_key_binds_and_options_screens() {
    if run_fresh_cases(
        "cut_layout::game::client_side::native_options_tests::a_mod_sets_options_key_binds_and_options_screens",
        "SUNRISE_MOD_OPTIONS_CHILD",
        &["game"],
    ) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("sunrise-mod-options-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // options.txt saves into the player folder: this child process's temporary folder.
    std::env::set_current_dir(&dir).unwrap();
    sunrise_level::logging::set_player_dir(dir.clone());
    // One saved line's value, as the next start reads it.
    let saved = |key: &str| {
        let text = std::fs::read_to_string(dir.join("options.txt")).unwrap();
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}:")))
            .map(|value| value.trim_matches('"').to_owned())
    };
    with_client_game(|game| {
        game.set_screen(Screen::Playing);
        game.client.settings.vsync = true;
        ClientOptionsClientHost::set_session_vsync(game, Some(false));

        let mut graphics = ClientOptionsClientHost::graphics_options(game);
        assert!(!graphics.vsync, "the session's VSync reads");
        graphics.fov = 95.0;
        graphics.render_distance = 7;
        graphics.brightness = 1.5;
        graphics.cloud_range = 64;
        ClientOptionsClientHost::set_graphics_options(game, graphics);
        let graphics = ClientOptionsClientHost::graphics_options(game);
        assert_eq!((graphics.fov, graphics.render_distance), (95.0, 7));
        assert_eq!(graphics.cloud_range, 64);
        assert_eq!(saved("cloudRange").as_deref(), Some("64"));
        // Gamma accepts 0 to 1: OptionInstance.set gives the default back.
        assert_eq!(graphics.brightness, 0.5);
        // Vanilla saves the field of view normalised: (95 - 70) / 40.
        assert_eq!(saved("fov").as_deref(), Some("0.625"));
        assert_eq!(saved("renderDistance").as_deref(), Some("7"));
        assert_eq!(saved("gamma").as_deref(), Some("0.5"));
        assert_eq!(
            saved("enableVsync").as_deref(),
            Some("true"),
            "the snapshot's session VSync is not written over the player's"
        );
        assert!(!ClientOptionsClientHost::graphics_options(game).vsync);

        let mut input = ClientOptionsClientHost::input_options(game);
        input.sensitivity = 0.75;
        input.smooth_camera = true;
        input.pause_on_lost_focus = false;
        ClientOptionsClientHost::set_input_options(game, input);
        let input = ClientOptionsClientHost::input_options(game);
        assert_eq!((input.sensitivity, input.smooth_camera), (0.75, true));
        assert!(!input.pause_on_lost_focus);
        assert_eq!(saved("pauseOnLostFocus").as_deref(), Some("false"));
        assert_eq!(saved("mouseSensitivity").as_deref(), Some("0.75"));
        assert_eq!(
            saved("smoothCamera"),
            None,
            "Options.smoothCamera is not saved"
        );

        let mut gui = ClientOptionsClientHost::gui_options(game);
        gui.main_hand_left = true;
        gui.gui_scale = 3;
        gui.model_part_hat = false;
        gui.allow_server_listing = false;
        ClientOptionsClientHost::set_gui_options(game, gui);
        let gui = ClientOptionsClientHost::gui_options(game);
        assert_eq!((gui.main_hand_left, gui.gui_scale), (true, 3));
        assert_eq!(
            (gui.model_part_hat, gui.allow_server_listing),
            (false, false)
        );
        assert_eq!(saved("modelPart_hat").as_deref(), Some("false"));
        assert_eq!(saved("allowServerListing").as_deref(), Some("false"));
        assert_eq!(saved("mainHand").as_deref(), Some("left"));
        assert_eq!(saved("guiScale").as_deref(), Some("3"));

        let mut chat = ClientOptionsClientHost::chat_options(game);
        chat.visibility = 2;
        chat.scale = 0.5;
        chat.auto_suggestions = false;
        ClientOptionsClientHost::set_chat_options(game, chat);
        let chat = ClientOptionsClientHost::chat_options(game);
        assert_eq!((chat.visibility, chat.scale), (2, 0.5));
        assert!(!chat.auto_suggestions);
        assert_eq!(saved("autoSuggestions").as_deref(), Some("false"));
        assert_eq!(saved("chatVisibility").as_deref(), Some("2"));
        assert_eq!(saved("chatScale").as_deref(), Some("0.5"));

        let mut audio = ClientOptionsClientHost::audio_options(game);
        audio.master_volume = 0.25;
        audio.music_volume = 0.5;
        ClientOptionsClientHost::set_audio_options(game, audio);
        assert_eq!(
            ClientOptionsClientHost::audio_options(game).music_volume,
            0.5
        );
        assert_eq!(saved("soundCategory_music").as_deref(), Some("0.5"));
        assert_eq!(
            ClientOptionsClientHost::audio_options(game).master_volume,
            0.25
        );
        assert_eq!(game.client.audio.0.master, 0.25, "applied to what plays");
        assert_eq!(saved("soundCategory_master").as_deref(), Some("0.25"));

        let jump = ClientInputClientHost::vanilla_key_mapping(game, "key.jump").unwrap();
        assert_eq!(
            ClientOptionsClientHost::set_key_mapping(game, "key.jump", "key.keyboard.j"),
            Ok(())
        );
        assert_eq!(jump.binding(game), Ok("key.keyboard.j"));
        assert_eq!(saved("key_key.jump").as_deref(), Some("key.keyboard.j"));
        assert_eq!(
            ClientOptionsClientHost::set_key_mapping(game, "key.nope", "key.keyboard.k"),
            Err(MappingError::Unknown {
                key: "key.nope".into()
            })
        );
        assert_eq!(
            ClientOptionsClientHost::set_key_mapping(game, "key.jump", "jump"),
            Err(MappingError::UnknownBinding {
                binding: "jump".into()
            })
        );
        assert_eq!(
            jump.binding(game),
            Ok("key.keyboard.j"),
            "a refusal changes nothing"
        );
        assert_eq!(saved("key_key.jump").as_deref(), Some("key.keyboard.j"));

        ClientOptionsClientHost::open_screen(game, VanillaScreen::KeyBinds);
        assert_eq!(game.client.screen, Screen::Options);
        assert_eq!(game.client.chat_ui.options.page(), Page::KeyBinds);
        ClientOptionsClientHost::open_screen(game, VanillaScreen::CreditsAndAttribution);
        assert_eq!(game.client.chat_ui.options.page(), Page::Credits);
        ClientOptionsClientHost::open_screen(game, VanillaScreen::PackSelection);
        assert_eq!(game.client.chat_ui.options.page(), Page::Packs);
    });
}
