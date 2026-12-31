//! A content mod on a real `sunrise-prepare --server` preparation, which holds no client assets.
use super::dedicated_walk::{boot, resources};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MOD: &[(&str, &str)] = &[
    (
        "sunrise-mod.toml",
        "id = \"cave\"\nname = \"Cave\"\nversion = \"0.1.0\"\nside = \"both\"\n",
    ),
    // No model, texture or blockstate of its own.
    (
        "data/cave/sunrise/block/glow.json",
        r#"{"template":"minecraft:amethyst_block","properties":{"hardness":2.0,"light":7}}"#,
    ),
    // Its own shape and look.
    (
        "data/cave/sunrise/block/beam.json",
        r#"{"template":"minecraft:oak_log","properties":{"occludes":false},"shapes":{"properties":["axis"],"values":{
            "x":[[0,0.25,0.25,1,0.75,0.75]],"y":[[0.25,0,0.25,0.75,1,0.75]],"z":[[0.25,0.25,0,0.75,0.75,1]]}}}"#,
    ),
    (
        "assets/cave/blockstates/beam.json",
        r#"{"variants":{"":{"model":"cave:block/beam"}}}"#,
    ),
    (
        "assets/cave/models/block/beam.json",
        r#"{"parent":"minecraft:block/cube_all","textures":{"all":"minecraft:block/stone"}}"#,
    ),
    (
        "data/cave/loot_table/blocks/glow.json",
        r#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"cave:gem"}]}]}"#,
    ),
    (
        "data/minecraft/tags/block/mineable/pickaxe.json",
        r#"{"values":["cave:glow"]}"#,
    ),
    (
        "data/cave/sunrise/item/gem.json",
        r#"{"template":"minecraft:diamond","max_stack_size":16}"#,
    ),
    (
        "data/cave/sunrise/item/ember.json",
        r#"{"template":"minecraft:snowball"}"#,
    ),
    (
        "data/cave/sunrise/entity_type/ember.json",
        r#"{"template":"minecraft:snowball","item":"cave:ember","damage":2.0}"#,
    ),
    (
        "data/cave/sunrise/fluid/oil.json",
        r#"{"world":{"tick_delay":20}}"#,
    ),
    (
        "data/cave/sunrise/menu/box.json",
        r#"{"slots":9,"data_slots":2}"#,
    ),
];

/// Each command that holds says its number, in this order.
const CHECKS: &[&str] = &[
    "if block 0 200 0 cave:glow",
    "if block 0 200 0 #minecraft:mineable/pickaxe",
    "if block 2 200 0 cave:beam[axis=x]",
    "if block 4 200 0 cave:oil",
    "if entity @e[type=item,nbt={Item:{id:\"cave:gem\",count:1}}]",
    "if entity @e[type=cave:ember]",
    // Inside the closed box: the block's own light, one less beside it.
    "positioned 0 201 0 if predicate {type:\"minecraft:location_check\",predicate:{light:{light:6}}}",
];

/// The checks that held in a new world over `resources`, and the content root's numbered tables.
fn play(resources: &Path) -> (Vec<String>, Vec<Vec<u8>>) {
    let scratch = tempfile::tempdir().unwrap();
    let game = scratch.path().join("server");
    let package = game.join("sunrise-mods/cave");
    for (name, text) in MOD {
        let path = package.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::write(game.join("sunrise-mods.txt"), "mod.cave:true\n").unwrap();
    let (server, _, lines, mut log, mut console) = boot(scratch.path(), resources);
    writeln!(console, "forceload add 0 0").unwrap();
    writeln!(console, "fill -1 199 -1 5 202 1 minecraft:stone hollow").unwrap();
    for (x, block) in [(0, "glow"), (2, "beam[axis=x]"), (4, "oil")] {
        writeln!(console, "setblock {x} 200 0 cave:{block}").unwrap();
    }
    writeln!(
        console,
        "loot spawn 0 210 0 mine 0 200 0 minecraft:iron_pickaxe"
    )
    .unwrap();
    writeln!(console, "summon cave:ember 0 230 0 {{NoGravity:1b}}").unwrap();
    // Light and entities settle in the next ticks; ask until every check has held or time is up.
    let deadline = Instant::now() + Duration::from_secs(45);
    let held = loop {
        for (i, check) in CHECKS.iter().enumerate() {
            writeln!(console, "execute {check} run say held-{i}.").unwrap();
        }
        while let Ok(line) = lines.recv_timeout(Duration::from_secs(1)) {
            log.push(line);
        }
        let held: Vec<String> = CHECKS
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                // A refused command is echoed too, with a mark after it.
                let said = format!("held-{i}.");
                log.iter().any(|line| line.ends_with(&said))
            })
            .map(|(_, check)| (*check).to_owned())
            .collect();
        if held.len() == CHECKS.len() {
            break held;
        }
        assert!(
            Instant::now() < deadline,
            "only {held:?} held\n{}",
            log.join("\n")
        );
    };
    let root = log
        .iter()
        .find_map(|line| line.split_once("Sunrise: content from 1 mod(s) in "))
        .map(|(_, root)| PathBuf::from(root.trim()))
        .expect("the log names the content root");
    let tables = ["facts.json", "registries.json", "gameplay-facts.json"]
        .into_iter()
        .chain(["occlusion.nbt", "cached-collision.nbt", "items.json"])
        .map(|name| std::fs::read(root.join(name)).unwrap())
        .collect();
    drop(server);
    (held, tables)
}

#[test]
#[ignore = "daily"]
fn a_content_mod_plays_the_same_on_a_server_profile() {
    let profile = PathBuf::from(
        std::env::var_os("SUNRISE_TEST_SERVER_PROFILE")
            .expect("daily must prepare the server profile with sunrise-prepare --server"),
    );
    assert!(!profile.join("assets/minecraft/blockstates").exists());
    let (held, tables) = play(&profile);
    assert_eq!(held, CHECKS);
    if let Some(full) = resources() {
        let (full_held, full_tables) = play(&full);
        assert_eq!(held, full_held);
        assert!(tables == full_tables, "the numbered tables differ");
    }
}
