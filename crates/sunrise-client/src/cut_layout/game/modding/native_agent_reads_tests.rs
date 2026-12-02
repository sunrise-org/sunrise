//! The P11 reads an agent mod answers with (#7300): the open book, every registered key mapping,
//! where the game writes its logs and crash reports and a command's
//! integer result, each through its public host method on a fixture game in a process of its own.
use super::native_entity_refs::tests::{run_fresh_cases, with_client_game};
use mod_api::prelude::{ClientInputClientHost, SavesClientHost, ScreensClientHost};
use mod_api::{
    BlockPos, BookView, Commands, Hooks, KeyMappingId, KeyRegistration, ModEntry, Mods,
    PermissionLevel, Registrar, RegistrationContext,
};
use sunrise_client_gameplay::game::client_side::books::BookScreen;
use sunrise_game_data::text::Text;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

const MODULE: &str = "cut_layout::game::client_side::native_agent_reads_tests::";

/// Runs the test's body in a fresh child process (its own game home and game folder).
fn fresh(test: &str) -> bool {
    run_fresh_cases(
        &format!("{MODULE}{test}"),
        "SUNRISE_AGENT_READS_CHILD",
        &["p11"],
    )
}

/// A written book of three pages, then a lectern's: the page shown follows the page buttons, and
/// only the lectern's screen names a lectern.
#[test]
#[ignore = "daily"]
fn open_book_reads_the_page_count_and_the_lectern() {
    if fresh("open_book_reads_the_page_count_and_the_lectern") {
        return;
    }
    with_client_game(|game| {
        assert_eq!(ScreensClientHost::open_book(&*game), None);
        game.open_book(BookScreen::View {
            pages: ["one", "two", "three"].map(Text::literal).to_vec(),
            page: 0,
            lectern: None,
        });
        assert_eq!(
            ScreensClientHost::open_book(&*game),
            Some(BookView::new(0, 3, None))
        );
        game.book_control(Some("next")).unwrap();
        game.book_control(Some("next")).unwrap();
        game.book_control(Some("next")).unwrap();
        assert_eq!(
            ScreensClientHost::open_book(&*game),
            Some(BookView::new(2, 3, None)),
            "the last page stays the last"
        );
        game.book_control(Some("done")).unwrap();
        assert_eq!(ScreensClientHost::open_book(&*game), None);
        game.open_book(BookScreen::View {
            pages: Vec::new(),
            page: 0,
            lectern: Some((3, 64, -2)),
        });
        assert_eq!(
            ScreensClientHost::open_book(&*game),
            Some(BookView::new(0, 0, Some(BlockPos::new(3, 64, -2))))
        );
    });
}

/// Registers `zoom` on Z with its own label and category.
struct Keys;

#[mod_api::__subscriptions]
impl Hooks for Keys {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        r.register_key_mapping(
            KeyRegistration::new("zoom", "key.keyboard.z")
                .label("key.p11keys.zoom")
                .category("key.categories.p11keys"),
        );
    }
}

/// `Options.keyMappings`: vanilla's mappings first, `key.attack` leading as in vanilla's array
/// with `key.jump` under movement, then the mod's, each with the handle its own resolve returns.
#[test]
#[ignore = "daily"]
fn key_mappings_list_vanilla_then_mod_mappings_with_their_handles() {
    if fresh("key_mappings_list_vanilla_then_mod_mappings_with_their_handles") {
        return;
    }
    let mods: Mods = vec![ModEntry::new("p11keys", Box::new(Keys))].into();
    mod_platform::__private::install(mods.clone());
    sunrise_gameplay_common::game::api_values::install_parts(&mods).unwrap();
    with_client_game(|game| {
        game.apply_settings();
        let rows = ClientInputClientHost::key_mappings(&*game);
        let attack = ClientInputClientHost::vanilla_key_mapping(&*game, "key.attack").unwrap();
        assert_eq!(rows[0].name, "key.attack");
        assert_eq!(rows[0].category, "minecraft:gameplay");
        assert_eq!(rows[0].mapping, KeyMappingId::Vanilla(attack));
        let jump = rows.iter().find(|row| row.name == "key.jump").unwrap();
        assert_eq!(jump.category, "minecraft:movement");

        let (zoom, vanilla) = rows.split_last().unwrap();
        assert!(
            vanilla
                .iter()
                .all(|row| matches!(row.mapping, KeyMappingId::Vanilla(_))),
            "every row before the mod's is vanilla's"
        );
        assert_eq!(zoom.name, "key.p11keys.zoom");
        assert_eq!(zoom.category, "key.categories.p11keys");
        assert_eq!(
            zoom.mapping,
            KeyMappingId::Mod {
                owner: "p11keys".into(),
                id: "zoom".into(),
                mapping: ClientInputClientHost::mod_key_mapping(&*game, "p11keys", "zoom").unwrap(),
            }
        );
    });
}

/// The logs and crash reports go under the game home (`SUNRISE_HOME` in the child), not the
/// game folder the child runs in.
#[test]
#[ignore = "daily"]
fn logs_and_crash_reports_are_under_the_game_home() {
    if fresh("logs_and_crash_reports_are_under_the_game_home") {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("SUNRISE_HOME").unwrap());
    with_client_game(|game| {
        assert_eq!(SavesClientHost::logs_dir(&*game), home.join("logs"));
        assert_eq!(
            SavesClientHost::crash_reports_dir(&*game),
            home.join("crash-reports")
        );
    });
}

/// The console's and an entity's commands return their integer result: a gamerule's value set
/// and queried, 0 for a command that parsed and then failed, and none for a syntax error.
#[test]
#[ignore = "daily"]
fn a_commands_result_is_the_value_execute_store_takes() {
    if fresh("a_commands_result_is_the_value_execute_store_takes") {
        return;
    }
    sunrise_gameplay::game::native_guest_turn_tests::with_guests(|game| {
        let set = Commands::run_command_with_output(game, "gamerule random_tick_speed 7");
        assert!(set.success, "{set:?}");
        assert_eq!(set.result, Some(7));
        let query = Commands::run_command_with_output(game, "/gamerule random_tick_speed");
        assert_eq!(query.result, Some(7));
        let none = Commands::run_command_with_output(game, "kill @e[tag=p11_nobody]");
        assert!(!none.success, "{none:?}");
        assert_eq!(none.result, Some(0));
        let syntax = Commands::run_command_with_output(game, "gamerule no_such_rule");
        assert_eq!(syntax.result, None);

        game.build_registries();
        game.options.dedicated = Some(Vec::new());
        game.world.chunks.insert(
            (0, 0),
            std::sync::Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)),
        );
        let level = game.level(game.dim.id()).unwrap();
        let stand = game
            .level_summon(
                level,
                "minecraft:armor_stand",
                [1.5, 70.0, 1.5],
                Default::default(),
            )
            .unwrap()
            .unwrap();
        let from_stand = game
            .as_guest(12, |game| {
                stand.run_command_with_output(
                    game,
                    "gamerule random_tick_speed",
                    PermissionLevel::from_level(2),
                    false,
                )
            })
            .unwrap();
        assert!(from_stand.success, "{from_stand:?}");
        assert_eq!(from_stand.result, Some(7));
    });
}
