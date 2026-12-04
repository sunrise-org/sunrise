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
