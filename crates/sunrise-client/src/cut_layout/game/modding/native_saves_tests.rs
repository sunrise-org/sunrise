//! A client mod's saved worlds and servers (`SavesClientHost`) on a real client game, in the
//! child process's own game folder.

use mod_api::{
    ClientHost, GameMode, NewWorldMode, OpenWorld, SavedServer, SavedWorld, SavedWorldError,
};
use std::path::Path;
use sunrise_client::hud::HudBatch;
use sunrise_client_gameplay::game::client_side::resource_loader::PendingWorldEntry;
use sunrise_core::nbt::Tag;

/// A step of an event loop that is never asked to stop.
struct NoEventLoop;
impl sunrise_client_gameplay::game::event_loop::EventLoopCtl for NoEventLoop {
    fn exit(&self) {}
    fn set_control_flow(&self, _: winit::event_loop::ControlFlow) {}
}

/// A world's `level.dat`: its name, `GameType`, hardcore (in `difficulty_settings`) and cheats flags, `LastPlayed` and version.
fn write_world(
    saves: &Path,
    folder: &str,
    name: &str,
    (mode, hardcore, cheats): (i32, bool, bool),
    played: i64,
    version: &str,
) {
    std::fs::create_dir_all(saves.join(folder)).unwrap();
    sunrise_client::save::write_dat(
        &saves.join(folder).join("level.dat"),
        Tag::compound([(
            "Data",
            Tag::compound([
                ("LevelName", Tag::String(name.into())),
                ("GameType", Tag::Int(mode)),
                // 26.3 keeps the flag in `difficulty_settings`, as the world list reads it.
                (
                    "difficulty_settings",
                    Tag::compound([("hardcore", Tag::Byte(i8::from(hardcore)))]),
                ),
                ("allowCommands", Tag::Byte(i8::from(cheats))),
                ("LastPlayed", Tag::Long(played)),
                (
                    "Version",
                    Tag::compound([("Name", Tag::String(version.into()))]),
                ),
            ]),
        )]),
    )
    .unwrap();
}

#[test]
#[ignore = "daily"]
fn a_mod_lists_edits_and_opens_saved_worlds() {
    if super::native_entity_refs::tests::run_fresh_cases(
        "cut_layout::game::client_side::native_saves_tests::a_mod_lists_edits_and_opens_saved_worlds",
        "SUNRISE_SAVES_HOST_CHILD",
        &["saves"],
    ) {
        return;
    }
    // The child runs in its own scratch game folder.
    let game_dir = std::env::current_dir().unwrap();
    let saves = game_dir.join("saves");
    write_world(
        &saves,
        "alpha",
        "Alpha",
        (1, false, true),
        1_700_000_000_000,
        "26.3",
    );
    write_world(
        &saves,
        "beta",
        "Beta",
        (0, true, false),
        1_600_000_000_000,
        "1.21.4",
    );
    sunrise_protocol::servers::save(
        &sunrise_client::multiplayer::servers_file(&saves),
        &[sunrise_protocol::servers::ServerEntry::new(
            "Home",
            "localhost:25566",
        )],
    )
    .unwrap();
    super::native_entity_refs::tests::with_client_game(|game| {
        *game.test_title_mut() = Some(game.new_title(saves.clone()));
        let host: &mut dyn ClientHost = game;
        assert_eq!(
            host.saved_worlds(),
            [
                SavedWorld::new(
                    "alpha".into(),
                    "Alpha".into(),
                    1_700_000_000_000,
                    GameMode::Creative,
                    false,
                    true,
                    "26.3".into()
                ),
                SavedWorld::new(
                    "beta".into(),
                    "Beta".into(),
                    1_600_000_000_000,
                    GameMode::Survival,
                    true,
                    false,
                    "1.21.4".into()
                ),
            ]
        );
        assert_eq!(
            host.saved_servers(),
            [SavedServer::new("Home".into(), "localhost:25566".into())]
        );
        assert_eq!(host.world_folder("alpha"), Some(saves.join("alpha")));
        assert_eq!(host.world_folder("missing"), None);
        assert_eq!(host.world_folder("../saves"), None);

        assert_eq!(
            host.rename_world("alpha", "   "),
            Err(SavedWorldError::InvalidName)
        );
        assert_eq!(
            host.rename_world("missing", "Gone"),
            Err(SavedWorldError::MissingFolder)
        );
        assert_eq!(host.rename_world("alpha", "  Renamed  "), Ok(()));
        assert_eq!(host.saved_worlds()[0].name, "Renamed");
        assert_eq!(host.saved_worlds()[0].folder, "alpha");

        let zip = host.backup_world("beta").unwrap();
        assert_eq!(zip.parent(), Some(game_dir.join("backups").as_path()));
        assert!(
            zip.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("_beta.zip"),
            "{}",
            zip.display()
        );
        assert!(std::fs::metadata(&zip).unwrap().len() > 0);

        // A world about to load here is open: nothing changes it.
        game.client.pending_entry.0 = Some(PendingWorldEntry::Local {
            folder: "beta".into(),
            name: None,
            seed: None,
            creative: false,
            create: None,
        });
        let host: &mut dyn ClientHost = game;
        assert_eq!(host.delete_world("beta"), Err(SavedWorldError::WorldOpen));
        assert_eq!(host.backup_world("beta"), Err(SavedWorldError::WorldOpen));
        // Nor can another load start while it waits.
        assert!(!host.request_open_world(OpenWorld::Folder("alpha".into())));
        game.client.pending_entry.0 = None;
        let host: &mut dyn ClientHost = game;
        assert_eq!(host.delete_world("beta"), Ok(()));
        assert_eq!(host.world_folder("beta"), None);
        assert_eq!(host.saved_worlds().len(), 1);

        assert!(!host.request_join_server("  "));
        assert!(!host.request_open_world(OpenWorld::Folder("missing".into())));
        assert!(!host.request_open_world(OpenWorld::Folder("../saves".into())));

        // A world whose level data does not read: the screens' load path asks to recover it,
        // after the hook, without a server.
        std::fs::create_dir_all(saves.join("broken")).unwrap();
        std::fs::write(saves.join("broken").join("level.dat"), b"not nbt").unwrap();
        assert!(host.request_open_world(OpenWorld::Folder("broken".into())));
        assert!(
            !host.request_join_server("localhost:25566"),
            "one load at a time"
        );
        assert!(
            !host.request_open_world(OpenWorld::New {
                name: "Fresh".into(),
                seed: Some(1),
                mode: NewWorldMode::Creative,
            }),
            "one load at a time"
        );
        assert_eq!(
            host.rename_world("broken", "Fixed"),
            Err(SavedWorldError::WorldOpen)
        );
        let batch = HudBatch::scratch([854, 480]);
        assert_eq!(game.title_screen_view(&batch).unwrap().id, "title");
        game.idle(&NoEventLoop);
        assert!(game.error.is_none(), "idle failed: {:?}", game.error);
        assert_eq!(game.title_screen_view(&batch).unwrap().id, "world_recover");
        // The request ran, so the next one is recorded.
        let host: &mut dyn ClientHost = game;
        assert!(host.request_join_server("localhost:25566"));
    });
}
