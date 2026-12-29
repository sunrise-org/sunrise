//! Saplings of content mods, loaded from the resources written for them.
use super::{ContentMod, test_fixtures};
use std::fs;
use sunrise_world::{level::Behaviours, registry::BlockRegistry};

/// A mod's sapling grows the trees of the vanilla one it copies.
#[test]
#[ignore = "daily"]
fn a_content_sapling_keeps_its_templates_grower() {
    let base = crate::prepared_test_root::prepared_root(&[
        sunrise_core::prepared_test_support::SERVER_INPUTS,
        sunrise_core::prepared_test_support::WORLDGEN_INPUTS,
        &["gameplay-facts.json"],
    ]);
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("grove");
    let blocks = dir.join("data/grove/sunrise/block");
    fs::create_dir_all(&blocks).unwrap();
    fs::write(
        dir.join("sunrise-mod.toml"),
        "id = \"grove\"\nname = \"Grove\"\nversion = \"0.1.0\"\napi = \"0.2\"\nside = \"both\"\ncapabilities = [\"registries\"]\n",
    )
    .unwrap();
    for (name, template) in [
        ("elm_sapling", "minecraft:oak_sapling"),
        ("shoot", "minecraft:mangrove_propagule"),
        ("gloom", "minecraft:dark_oak_sapling"),
    ] {
        let block = format!(r#"{{"template": "{template}"}}"#);
        fs::write(blocks.join(format!("{name}.json")), block).unwrap();
    }
    let package = sunrise_mod_package::Package::read(&dir).unwrap();
    let mods = [ContentMod {
        id: "grove".into(),
        content: sunrise_mod_package::content::Content::read(&dir, &package.manifest).unwrap(),
        jars: Vec::new(),
    }];
    let out = scratch.path().join("out");
    let root = test_fixtures::resource_root_fixture(&base, scratch.path(), &mods, &out).unwrap();
    let facts = fs::File::open(root.join("facts.json")).unwrap();
    let (registry, _) = BlockRegistry::from_facts_json_with_flags(facts).unwrap();
    let behaviours = Behaviours::load(&registry, &root).unwrap();
    let grower = |name: &str| {
        let state = registry.default_state(name).unwrap();
        behaviours.data(state).feature.as_deref()
    };
    for (copy, template, trees) in [
        ("grove:elm_sapling", "minecraft:oak_sapling", "oak"),
        ("grove:shoot", "minecraft:mangrove_propagule", "mangrove"),
        ("grove:gloom", "minecraft:dark_oak_sapling", "dark_oak"),
    ] {
        assert_eq!(grower(template), Some(trees));
        assert_eq!(grower(copy), Some(trees), "{copy}");
    }
}
