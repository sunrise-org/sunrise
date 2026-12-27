use crate::game::ServerGame;
use crate::game::native_entity_refs::tests::with_game_role;
use std::path::Path;
use sunrise_core::prepared_test_support::{SERVER_INPUTS, WORLDGEN_INPUTS};
use sunrise_gameplay_common::execution_role::ExecutionRole;
use sunrise_java_properties::Properties;
use sunrise_server_files::properties::{ServerProperties, SystemEntropy};
use sunrise_sim::save::Level;

const IMPROVEMENTS: &str = "minecart_improvements";
const OTHER_FEATURE_PACKS: [&str; 2] = ["redstone_experiments", "trade_rebalance"];

/// Opens and saves the world at `dir` as a dedicated start with these properties does.
fn start(dir: &Path, properties: &[(&str, &str)], check: impl FnOnce(&ServerGame<'_>)) {
    let mut file = Properties::default();
    file.put("level-seed", "1".into());
    for (key, value) in properties {
        file.put(key, (*value).into());
    }
    let props = ServerProperties::new(file, &mut SystemEntropy::default()).unwrap();
    let root = crate::prepared_test_root::prepared_root(&[SERVER_INPUTS, WORLDGEN_INPUTS]);
    with_game_role(root, ExecutionRole::DedicatedServer, |game| {
        game.with_turn(|game, lp| {
            let new_world = game.prepare_world_metadata(lp, dir, &props, true).unwrap();
            let request = game.world_request(dir, "world", &props, new_world).unwrap();
            game.load_world(lp, request).unwrap();
            check(game);
            game.save_game_with(lp, true).unwrap();
        });
    });
}

/// `level.dat`'s enabled packs, disabled packs and feature flags.
fn saved(dir: &Path) -> (Vec<String>, Vec<String>, Vec<String>) {
    let level = Level::read(dir).unwrap();
    let (enabled, disabled) = level.data_packs.clone().unwrap();
    (enabled, disabled, level.enabled_features.to_vec())
}

fn world_pack(dir: &Path, name: &str) {
    let pack = dir.join("datapacks").join(name);
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"description":"fixture","min_format":[121,0],"max_format":[121,0]}}"#,
    )
    .unwrap();
}

#[test]
#[ignore = "daily"]
fn initial_enabled_packs_turns_an_experiment_on_in_a_new_world() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("world");
    std::fs::create_dir_all(&dir).unwrap();
    let packs = [("initial-enabled-packs", "vanilla,minecart_improvements")];
    start(&dir, &packs, |game| {
        assert_eq!(game.server.fns.0.enabled, [IMPROVEMENTS]);
        assert_eq!(
            game.common.level.enabled_features.to_vec(),
            ["minecraft:minecart_improvements", "minecraft:vanilla"]
        );
        assert!(game.common.ui.rules.get("max_minecart_speed").is_some());
    });
    let (enabled, disabled, features) = saved(&dir);
    assert_eq!(enabled, ["vanilla", IMPROVEMENTS]);
    assert_eq!(disabled, OTHER_FEATURE_PACKS);
    assert_eq!(
        features,
        ["minecraft:minecart_improvements", "minecraft:vanilla"]
    );
    start(&dir, &[], |game| {
        assert_eq!(game.server.fns.0.enabled, [IMPROVEMENTS]);
    });
}

#[test]
#[ignore = "daily"]
fn initial_disabled_packs_leaves_a_world_pack_off_in_a_new_world() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("world");
    world_pack(&dir, "kept");
    world_pack(&dir, "off");
    let packs = [("initial-disabled-packs", "file/off")];
    start(&dir, &packs, |game| {
        assert_eq!(game.server.fns.0.enabled, ["file/kept"]);
        assert!(!game.server.cmds.0.vanilla_disabled);
        assert!(game.common.ui.rules.get("max_minecart_speed").is_none());
    });
    let (enabled, disabled, features) = saved(&dir);
    assert_eq!(enabled, ["vanilla", "file/kept"]);
    assert_eq!(
        disabled,
        [
            "file/off",
            IMPROVEMENTS,
            "redstone_experiments",
            "trade_rebalance"
        ]
    );
    assert_eq!(features, ["minecraft:vanilla"]);
}

#[test]
#[ignore = "daily"]
fn an_existing_world_keeps_its_packs_whatever_the_properties_say() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("world");
    world_pack(&dir, "kept");
    start(&dir, &[], |_| {});
    let before = saved(&dir);
    let changed = [
        ("initial-enabled-packs", "vanilla,minecart_improvements"),
        ("initial-disabled-packs", "file/kept"),
    ];
    start(&dir, &changed, |game| {
        assert_eq!(game.server.fns.0.enabled, ["file/kept"]);
        assert_eq!(
            game.common.level.enabled_features.to_vec(),
            ["minecraft:vanilla"]
        );
    });
    assert_eq!(saved(&dir), before);
}
