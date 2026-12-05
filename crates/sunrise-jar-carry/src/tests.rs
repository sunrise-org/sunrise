use super::*;
use serde_json::json;
use std::io::Write;

fn write_jar(path: &Path, files: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, text) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

const NEOFORGE: &str =
    "[[mods]]\nmodId=\"m\"\n[[dependencies.m]]\nmodId=\"minecraft\"\nversionRange=\"[1.21.1]\"\n";

fn json_at(dir: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap()
}

/// A 1.21.1 jar: plural folders on a 1.20 one, `{"item"}` ingredients, a model with overrides.
fn fixture(dir: &Path, metadata: (&str, &str)) -> PathBuf {
    let jar = dir.join("m.jar");
    let shaped = r##"{"type":"minecraft:crafting_shaped","pattern":["#"],"key":{"#":{"item":"m:gem"}},
        "result":{"id":"m:block","count":1}}"##;
    write_jar(
        &jar,
        &[
            metadata,
            ("data/m/recipe/block.json", shaped),
            (
                "data/m/recipe/mana.json",
                r#"{"type":"m:infuse","ingredient":{"item":"m:gem"}}"#,
            ),
            (
                "data/m/recipe/jei_only.json",
                r#"{"type":"minecraft:smelting","ingredient":{"item":"m:gem"},"result":{"id":"m:gem"},
                    "neoforge:conditions":[{"type":"neoforge:mod_loaded","modid":"jei"}]}"#,
            ),
            (
                "data/m/recipe/geckolib_too.json",
                r#"{"type":"minecraft:smelting","ingredient":{"item":"m:gem"},"result":{"id":"m:gem"},
                    "neoforge:conditions":[{"type":"neoforge:mod_loaded","modid":"geckolib"}]}"#,
            ),
            (
                "data/m/recipe/old_result.json",
                r#"{"type":"minecraft:smelting","ingredient":"m:gem","result":{"item":"m:gem"}}"#,
            ),
            (
                "assets/m/models/item/bow.json",
                r#"{"parent":"item/generated","overrides":[
                    {"predicate":{"pulling":1},"model":"m:item/bow_pulling_0"}]}"#,
            ),
            (
                "assets/m/models/item/bow_pulling_0.json",
                r#"{"parent":"item/generated"}"#,
            ),
            ("assets/m/lang/en_us.json", r#"{"item.m.bow":"Bow"}"#),
            ("data/m/../escape.json", "{}"),
            ("META-INF/MANIFEST.MF", "x"),
        ],
    );
    jar
}

#[test]
fn the_version_comes_from_the_loader_then_the_pack_then_the_folders() {
    let dir = tempfile::tempdir().unwrap();
    let at = |files: &[(&str, &str)]| {
        let jar = dir.path().join("v.jar");
        write_jar(&jar, files);
        source_version(&jar).unwrap()
    };
    assert_eq!(
        at(&[("META-INF/neoforge.mods.toml", NEOFORGE)]),
        Some(Version::new(1, 21, 1))
    );
    assert_eq!(
        at(&[("fabric.mod.json", r#"{"depends":{"minecraft":">=1.20.1"}}"#)]),
        Some(Version::new(1, 20, 1))
    );
    assert_eq!(
        at(&[("pack.mcmeta", r#"{"pack":{"pack_format":34}}"#)]),
        Some(Version::new(1, 21, 0))
    );
    assert_eq!(
        at(&[("data/m/recipes/a.json", "{}")]),
        Some(Version::new(1, 20, 0))
    );
    assert_eq!(at(&[("data/m/recipe/a.json", "{}")]), None);
    // 26.3 and later, and a jar that says nothing, load as they are.
    let new = "[[dependencies.m]]\nmodId=\"minecraft\"\nversionRange=\"[26.3,)\"\n";
    let jar = dir.path().join("new.jar");
    write_jar(&jar, &[("META-INF/neoforge.mods.toml", new)]);
    assert!(!needs_conversion(&jar).unwrap());
    write_jar(&jar, &[("META-INF/neoforge.mods.toml", NEOFORGE)]);
    assert!(needs_conversion(&jar).unwrap());
}

#[test]
fn a_1_21_1_jar_is_carried_as_26_3_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let jar = fixture(dir.path(), ("META-INF/neoforge.mods.toml", NEOFORGE));
    let out = dir.path().join("out");
    let report = carry_jar(&jar, &out, &|id| id == "geckolib").unwrap();
    assert_eq!(report.source, "1.21.1");
    assert_eq!(
        json_at(&out, "data/m/recipe/block.json")["key"],
        json!({"#": "m:gem"})
    );
    // Conditions that hold are gone from the file; the others' files stay out.
    let kept = json_at(&out, "data/m/recipe/geckolib_too.json");
    assert!(kept.get("neoforge:conditions").is_none());
    assert_eq!(kept["ingredient"], "m:gem");
    for gone in ["mana", "jei_only", "old_result"] {
        assert!(
            !out.join(format!("data/m/recipe/{gone}.json")).exists(),
            "{gone}"
        );
        assert!(
            report
                .left_out
                .contains_key(&format!("data/m/recipe/{gone}.json"))
        );
    }
    // The bow's override is a definition node, and the model that is only a look has a definition too.
    let bow = json_at(&out, "assets/m/items/bow.json");
    assert_eq!(bow["model"]["type"], "minecraft:condition");
    assert_eq!(bow["model"]["on_true"]["model"], "m:item/bow_pulling_0");
    assert_eq!(
        (report.item_definitions, report.overrides_translated),
        (2, 1)
    );
    // Files that need nothing are copied; the unsafe path and jar metadata are not.
    assert!(out.join("assets/m/lang/en_us.json").exists());
    assert!(!out.join("data/escape.json").exists() && !dir.path().join("escape.json").exists());
    assert!(!out.join("META-INF").exists());
    assert!(report.left_out["data/m/../escape.json"].contains("not safe"));
}

#[test]
fn a_1_20_jar_gets_1_21_folder_names_unless_it_holds_them() {
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("old.jar");
    write_jar(
        &jar,
        &[
            (
                "data/m/recipes/a.json",
                r#"{"type":"crafting_shapeless","ingredients":[{"item":"m:g"}],"result":{"id":"m:b"}}"#,
            ),
            ("data/m/recipes/b.json", "{}"),
            (
                "data/m/recipe/b.json",
                r#"{"type":"minecraft:crafting_shapeless","ingredients":["m:g"],"result":{"id":"m:c"}}"#,
            ),
        ],
    );
    let out = dir.path().join("out");
    let report = carry_jar(&jar, &out, &|_| true).unwrap();
    assert_eq!(report.folders_renamed, 1);
    let a = json_at(&out, "data/m/recipe/a.json");
    assert_eq!(
        (a["type"].as_str(), &a["ingredients"]),
        (Some("minecraft:crafting_shapeless"), &json!(["m:g"]))
    );
    assert_eq!(json_at(&out, "data/m/recipe/b.json")["result"]["id"], "m:c");
    // The plural copy stays where it was, unread as in a 1.21 jar.
    assert!(out.join("data/m/recipes/b.json").exists());
    assert!(!out.join("data/m/recipes/a.json").exists());
}

#[test]
fn a_carried_folder_is_built_once_and_again_when_the_version_changes() {
    let dir = tempfile::tempdir().unwrap();
    let jar = fixture(dir.path(), ("META-INF/neoforge.mods.toml", NEOFORGE));
    let dest = dir.path().join("abc.carried");
    assert!(ensure_carried(&jar, &dest, &|_| true).unwrap().is_some());
    assert!(dest.join("assets/m/items/bow.json").exists());
    fs::write(dest.join("marker"), "").unwrap();
    assert!(ensure_carried(&jar, &dest, &|_| true).unwrap().is_none());
    assert!(dest.join("marker").exists());
    fs::write(dest.join(STAMP), "0").unwrap();
    assert!(ensure_carried(&jar, &dest, &|_| true).unwrap().is_some());
    assert!(!dest.join("marker").exists());
    let siblings: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(
        !siblings
            .iter()
            .any(|n| n.to_string_lossy().contains("building")),
        "{siblings:?}"
    );
}

#[test]
fn the_copy_is_rebuilt_when_a_mod_a_condition_asked_about_is_loaded_or_not() {
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("c.jar");
    write_jar(
        &jar,
        &[
            ("META-INF/neoforge.mods.toml", NEOFORGE),
            (
                "data/m/recipe/create_only.json",
                r#"{"type":"minecraft:smelting","ingredient":"m:gem","result":{"id":"m:gem"},
                    "neoforge:conditions":[{"type":"neoforge:mod_loaded","modid":"create"}]}"#,
            ),
        ],
    );
    let dest = dir.path().join("abc.carried");
    let recipe = dest.join("data/m/recipe/create_only.json");
    assert!(ensure_carried(&jar, &dest, &|_| false).unwrap().is_some());
    assert!(!recipe.exists());
    assert!(ensure_carried(&jar, &dest, &|_| false).unwrap().is_none());
    assert!(
        ensure_carried(&jar, &dest, &|id| id == "create")
            .unwrap()
            .is_some()
    );
    assert!(recipe.exists());
    assert!(
        ensure_carried(&jar, &dest, &|id| id == "create")
            .unwrap()
            .is_none()
    );
    // Create removed again: the recipe goes.
    assert!(ensure_carried(&jar, &dest, &|_| false).unwrap().is_some());
    assert!(!recipe.exists());
}

/// A 1.18.2 jar: old folder names, a structure feature, tree and biome shapes, a dimension type, an
/// advancement with the flat location trigger, a model texture outside the block atlas's folders and a
/// legacy font provider.
#[test]
fn a_1_18_2_jar_is_carried_as_26_3_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("old.jar");
    let toml = "[[dependencies.m]]\nmodId=\"minecraft\"\nversionRange=\"[1.18.2]\"\n";
    let biome = |features: &str| {
        format!(
            r#"{{"precipitation":"rain","category":"forest","temperature":0.8,"downfall":0.4,
            "effects":{{"sky_color":1,"fog_color":2,"water_color":3,"water_fog_color":4}},
            "spawners":{{}},"spawn_costs":{{}},"carvers":{{}},"features":{features}}}"#
        )
    };
    let (fine, cut) = (
        biome("[]"),
        biome(r#"[[],[],[],[],[],[],[],[],[],["m:k"]]"#),
    );
    write_jar(
        &jar,
        &[
            ("META-INF/mods.toml", toml),
            (
                "data/m/recipes/gem.json",
                r##"{"type":"minecraft:crafting_shaped","pattern":["#"],"key":{"#":{"item":"m:gem"}},
                "result":{"item":"m:block"}}"##,
            ),
            (
                "data/m/advancements/loc.json",
                r#"{"criteria":{"c":{"trigger":"minecraft:location",
                "conditions":{"location":{"feature":"m:s"}}},
                "h":{"trigger":"minecraft:player_hurt_entity",
                "conditions":{"damage":{"type":{"is_projectile":true}}}}}}"#,
            ),
            (
                "data/m/worldgen/configured_structure_feature/mine.json",
                r##"{"type":"minecraft:mineshaft","config":{"probability":0.004,"type":"mesa"},
                "biomes":"#m:b"}"##,
            ),
            ("data/m/worldgen/biome/b.json", &fine),
            ("data/m/worldgen/biome/c.json", &cut),
            (
                "data/m/worldgen/configured_feature/oak.json",
                r#"{"type":"minecraft:tree","config":{"force_dirt":false,
                "dirt_provider":{"type":"minecraft:simple_state_provider","state":{"Name":"minecraft:dirt"}},
                "trunk_provider":{"type":"minecraft:simple_state_provider","state":{"Name":"minecraft:oak_log"}},
                "foliage_provider":{"type":"minecraft:simple_state_provider","state":{"Name":"minecraft:oak_leaves"}},
                "ignore_vines":false,"decorators":[],"minimum_size":{"type":"minecraft:two_layers_feature_size"},
                "trunk_placer":{"type":"minecraft:straight_trunk_placer","base_height":4,"height_rand_a":2,"height_rand_b":0},
                "foliage_placer":{"type":"minecraft:blob_foliage_placer","radius":2,"offset":0,"height":3}}}"#,
            ),
            (
                "data/m/worldgen/configured_feature/kelp.json",
                r#"{"type":"minecraft:kelp","config":{}}"#,
            ),
            (
                "data/m/worldgen/placed_feature/k.json",
                r#"{"feature":"m:kelp","placement":[]}"#,
            ),
            (
                "data/m/dimension_type/d.json",
                r#"{"ultrawarm":false,"natural":true,"coordinate_scale":1.0,"has_skylight":true,
                "has_ceiling":false,"ambient_light":0.0,"piglin_safe":false,"bed_works":true,
                "respawn_anchor_works":false,"has_raids":true,"logical_height":384,"min_y":-64,
                "height":384,"infiniburn":"minecraft:infiniburn_overworld","effects":"minecraft:overworld"}"#,
            ),
            (
                "assets/m/models/block/x.json",
                r#"{"textures":{"all":"m:custom/stuff"}}"#,
            ),
            ("assets/m/textures/custom/stuff.png", "png"),
            (
                "assets/minecraft/font/default.json",
                r#"{"providers":[{"type":"legacy_unicode","sizes":"m:s","template":"m:t"},
                {"type":"bitmap","file":"m:f.png","height":8,"chars":["a"]}]}"#,
            ),
        ],
    );
    let out = dir.path().join("out");
    let report = carry_jar(&jar, &out, &|_| false).unwrap();
    assert_eq!(report.source, "1.18.2");
    // Recipes and advancements: folder names, 26.3 shapes.
    assert_eq!(
        json_at(&out, "data/m/recipe/gem.json")["key"],
        json!({"#": "m:gem"})
    );
    let adv = json_at(&out, "data/m/advancement/loc.json");
    assert_eq!(
        adv["criteria"]["c"]["conditions"]["player"]["predicate"]["minecraft:location"]["structures"],
        "m:s"
    );
    assert_eq!(
        adv["criteria"]["h"]["conditions"]["damage"]["type"]["tags"],
        json!([{"id": "#minecraft:is_projectile", "expected": true}])
    );
    // World generation: structure, biome, tree, dimension type.
    let mine = json_at(&out, "data/m/worldgen/structure/mine.json");
    assert_eq!(
        (mine["mineshaft_type"].as_str(), mine["step"].as_str()),
        (Some("mesa"), Some("underground_structures"))
    );
    let b = json_at(&out, "data/m/worldgen/biome/b.json");
    assert!(b.get("category").is_none() && b.get("precipitation").is_none());
    assert_eq!(b["has_precipitation"], true);
    let oak = json_at(&out, "data/m/worldgen/feature/oak.json");
    assert_eq!(oak["below_trunk_provider"], "minecraft:soil_beneath_tree");
    let d = json_at(&out, "data/m/dimension_type/d.json");
    assert_eq!(d["monster_spawn_block_light_limit"], 0);
    assert_eq!(d["infiniburn"], "#minecraft:infiniburn_overworld");
    // A feature 26.3 writes as data is left out with what names it.
    for gone in [
        "data/m/worldgen/feature/kelp.json",
        "data/m/worldgen/placed_feature/k.json",
        "data/m/worldgen/biome/c.json",
    ] {
        assert!(!out.join(gone).exists(), "{gone}");
        assert!(report.left_out.contains_key(gone), "{gone}");
    }
    // The model's texture folder is in the block atlas; the legacy font provider is not carried.
    let atlas = json_at(&out, "assets/minecraft/atlases/blocks.json");
    assert_eq!(
        atlas["sources"],
        json!([{"type": "minecraft:directory", "source": "custom", "prefix": "custom/"}])
    );
    let font = json_at(&out, "assets/minecraft/font/default.json");
    assert_eq!(font["providers"].as_array().unwrap().len(), 1);
    assert!(
        report.partial["assets/minecraft/font/default.json"]
            .iter()
            .any(|n| n.contains("legacy_unicode"))
    );
}

/// A tag naming a left-out biome loses that entry (26.3 drops a whole tag with a missing required one),
/// except an entry marked not required.
#[test]
fn tags_lose_entries_of_left_out_files() {
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("t.jar");
    let toml = "[[dependencies.m]]\nmodId=\"minecraft\"\nversionRange=\"[1.18.2]\"\n";
    let biome = r#"{"precipitation":"rain","category":"forest","temperature":0.8,"downfall":0.4,
        "effects":{"sky_color":1,"fog_color":2,"water_color":3,"water_fog_color":4},
        "spawners":{},"spawn_costs":{},"carvers":{},"features":[[],[],[],[],[],[],[],[],[],["m:k"]]}"#;
    write_jar(
        &jar,
        &[
            ("META-INF/mods.toml", toml),
            ("data/m/worldgen/biome/cut.json", biome),
            (
                "data/m/worldgen/configured_feature/kelp.json",
                r#"{"type":"minecraft:kelp","config":{}}"#,
            ),
            (
                "data/m/worldgen/placed_feature/k.json",
                r#"{"feature":"m:kelp","placement":[]}"#,
            ),
            (
                "data/m/tags/worldgen/biome/is_x.json",
                r#"{"values":["m:cut","minecraft:plains",{"id":"m:cut","required":false}]}"#,
            ),
        ],
    );
    let out = dir.path().join("out");
    let report = carry_jar(&jar, &out, &|_| false).unwrap();
    assert!(
        report
            .left_out
            .contains_key("data/m/worldgen/biome/cut.json")
    );
    let tag = "data/m/tags/worldgen/biome/is_x.json";
    assert_eq!(
        json_at(&out, tag)["values"],
        json!(["minecraft:plains", {"id": "m:cut", "required": false}])
    );
    assert!(report.partial[tag][0].contains("m:cut"));
}

#[test]
fn commented_json_is_rewritten_without_comments() {
    let text = "{\n // note\n \"a\": \"x//y\", /* c */ \"b\": 1\n}";
    let mut notes = Vec::new();
    let out = convert(
        CURRENT,
        "data/m/worldgen/processor_list/p.json",
        text.as_bytes(),
        &|_| true,
        &mut notes,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&out).unwrap(),
        json!({"a": "x//y", "b": 1})
    );
}

#[test]
fn block_state_property_values_become_strings() {
    let mut t = json!({"type": "minecraft:block", "pools": [{"rolls": 1, "entries": [],
        "conditions": [{"condition": "minecraft:block_state_property", "block": "m:b",
            "properties": {"ropelogged": false, "age": 3, "type": "double"}}]}]});
    v1_21_5::upgrade_loot(&mut t);
    assert_eq!(
        t["pools"][0]["condition"]["state"],
        json!({"ropelogged": "false", "age": "3", "type": "double"})
    );
}

#[test]
fn separate_transforms_loot_of_mod_types_and_warnings_are_carried() {
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("s.jar");
    let book = r#"{"loader":"neoforge:separate_transforms","parent":"item/handheld",
        "base":{"parent":"m:item/tpl","textures":{"t":"m:item/b"}},
        "perspectives":{"gui":{"parent":"item/generated","textures":{"layer0":"m:item/g"}}},
        "overrides":[{"predicate":{"pulling":1},"model":"m:item/book2"}]}"#;
    let loot = r#"{"type":"minecraft:chest","pools":[{"rolls":1,"entries":[
        {"type":"minecraft:item","name":"m:a","functions":[{"function":"m:rand"},
          {"function":"minecraft:set_count","count":1}]}]}]}"#;
    write_jar(
        &jar,
        &[
            ("META-INF/neoforge.mods.toml", NEOFORGE),
            ("assets/m/models/item/book.json", book),
            ("assets/m/models/item/book2.json", book),
            ("data/m/loot_table/c.json", loot),
        ],
    );
    let dest = dir.path().join("s.carried");
    let report = ensure_carried(&jar, &dest, &|_| true).unwrap().unwrap();
    assert!(!dest.join("assets/m/models/item/book.json").exists());
    assert!(dest.join("assets/m/models/item/book_base.json").exists());
    assert!(dest.join("assets/m/models/item/book_gui.json").exists());
    let def = json_at(&dest, "assets/m/items/book.json");
    let text = def.to_string();
    assert!(text.contains("minecraft:display_context"), "{text}");
    assert!(
        text.contains("m:item/book_gui") && text.contains("m:item/book2_base"),
        "{text}"
    );
    let table = json_at(&dest, "data/m/loot_table/c.json");
    assert_eq!(
        table["pools"][0]["entries"][0]["modifier"],
        json!([{"type": "minecraft:set_count", "count": 1}])
    );
    assert_eq!(report.warnings().len(), 1, "{:?}", report.warnings());
    let kept = fs::read_to_string(dest.join(WARNINGS)).unwrap();
    assert_eq!(kept.lines().count(), 1);
    assert!(report.summary().contains("converted"));
}
