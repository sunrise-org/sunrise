//! Minecraft 1.21 (pack format 45): the data folders took singular names, and enchantments became data.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 0);
/// The data folders 1.21 renamed to the singular, before and after: the tag folders in
/// 24w19a, the others in 24w21a (pack format 45).
const RENAMED_IN_1_21: [(&str, &str); 13] = [
    ("recipes", "recipe"),
    ("loot_tables", "loot_table"),
    ("structures", "structure"),
    ("advancements", "advancement"),
    ("predicates", "predicate"),
    ("item_modifiers", "item_modifier"),
    ("functions", "function"),
    ("tags/blocks", "tags/block"),
    ("tags/items", "tags/item"),
    ("tags/entity_types", "tags/entity_type"),
    ("tags/fluids", "tags/fluid"),
    ("tags/game_events", "tags/game_event"),
    ("tags/functions", "tags/function"),
];

/// Data files mostly in folders named as before 1.21 (`recipes/`, `loot_tables/`,
/// `tags/blocks/`, `structures/`...): the game doesn't read them, so the carry moves them
/// to 1.21's names ([`renamed_in_1_21`]). Some 1.21 jars keep a stale plural folder beside the new one, and some
/// 1.20 jars hold a tag folder or two in the singular, so the larger share decides.
pub fn old_layout(names: &[String]) -> bool {
    let (mut old, mut new) = (0usize, 0usize);
    for n in names {
        let p: Vec<&str> = n.split('/').collect();
        // Files only: a folder entry (`data/m/recipes/`) is no vote.
        if p.len() < 4 || p[0] != "data" || n.ends_with('/') {
            continue;
        }
        let folder = if p[2] == "tags" && p.len() > 4 {
            format!("tags/{}", p[3])
        } else {
            p[2].to_owned()
        };
        old += usize::from(RENAMED_IN_1_21.iter().any(|(before, _)| *before == folder));
        new += usize::from(RENAMED_IN_1_21.iter().any(|(_, after)| *after == folder));
    }
    old > new
}

/// The 1.21 name of a data file in a folder 1.21 renamed (`data/m/recipes/a.json` is
/// `data/m/recipe/a.json`, `data/c/tags/items/a.json` is `data/c/tags/item/a.json`);
/// `None` for any other entry.
pub fn renamed_in_1_21(name: &str) -> Option<String> {
    let (ns, rest) = name.strip_prefix("data/")?.split_once('/')?;
    RENAMED_IN_1_21.iter().find_map(|(before, after)| {
        let file = rest.strip_prefix(before)?.strip_prefix('/')?;
        (!file.is_empty() && !file.ends_with('/')).then(|| format!("data/{ns}/{after}/{file}"))
    })
}

/// The enchantments a 1.20 `enchant_with_levels` or `enchant_randomly` could pick, as 1.21's `options`
/// (a registry list or `#tag`): the old `enchantments` list, else the discoverable ones; treasure
/// enchantments only with `treasure: true`. Vanilla's own 1.21 data writes the same tags for them.
pub fn upgrade_loot(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(upgrade_loot),
        Value::Object(o) => {
            let kind = o.get("function").and_then(Value::as_str);
            let kind = kind.map(|k| k.strip_prefix("minecraft:").unwrap_or(k).to_owned());
            let kind = kind.as_deref();
            if matches!(kind, Some("enchant_randomly" | "enchant_with_levels"))
                && !o.contains_key("options")
            {
                let treasure = o.remove("treasure") == Some(json!(true));
                let list = o.remove("enchantments");
                let options = match list {
                    Some(Value::Array(mut ids)) if ids.len() == 1 => ids.remove(0),
                    Some(list) => list,
                    None if treasure || kind == Some("enchant_randomly") => {
                        json!("#minecraft:on_random_loot")
                    }
                    None => json!("#minecraft:in_enchanting_table"),
                };
                o.insert("options".into(), options);
            }
            o.values_mut().for_each(upgrade_loot);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1.21 named every data folder in the singular, tags' too; a jar holding only
    /// the plural ones is made for 1.20 or older, whichever of them it ships.
    #[test]
    fn old_layout_reads_every_folder_1_21_renamed() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        for old in [
            "data/m/recipes/a.json",
            "data/m/loot_tables/blocks/a.json",
            "data/m/structures/a.nbt",
            "data/m/advancements/a.json",
            "data/m/tags/blocks/a.json",
            "data/c/tags/items/a.json",
            "data/m/tags/entity_types/a.json",
            "data/m/functions/a.mcfunction",
        ] {
            assert!(
                old_layout(&names(&[old, "assets/m/lang/en_us.json"])),
                "{old}"
            );
        }
        for new in [
            "data/m/recipe/a.json",
            "data/m/structure/a.nbt",
            "data/m/tags/block/a.json",
        ] {
            assert!(!old_layout(&names(&[new])), "{new}");
            // A stale plural folder beside the singular ones is a 1.21 jar.
            assert!(
                !old_layout(&names(&[new, "data/m/tags/blocks/a.json"])),
                "{new}"
            );
        }
        // A 1.20 jar with a tag folder misnamed in the singular (Prominence II's
        // forcemaster-class-mod: 49 files in plural folders, 3 in `tags/entity_type/`).
        assert!(old_layout(&names(&[
            "data/m/recipes/a.json",
            "data/m/recipes/b.json",
            "data/m/tags/items/a.json",
            "data/m/tags/entity_type/a.json",
        ])));
        // Folder entries are no files: a 1.21 jar listing its stale plural folders.
        assert!(!old_layout(&names(&[
            "data/m/recipes/",
            "data/m/tags/blocks/",
            "data/m/recipe/a.json",
        ])));
        // Folders 1.21 kept as they were say nothing either way.
        assert!(!old_layout(&names(&["data/m/worldgen/structure/a.json"])));
        assert!(!old_layout(&names(&["assets/m/lang/en_us.json"])));
    }

    /// Every folder 1.21 renamed, as the Minecraft Wiki's 24w19a and 24w21a notes list them,
    /// maps to its singular name; folders 1.21 kept and folder entries map to nothing.
    #[test]
    fn renames_each_folder_1_21_renamed() {
        for (old, new) in [
            ("data/m/recipes/a.json", "data/m/recipe/a.json"),
            (
                "data/m/loot_tables/blocks/a.json",
                "data/m/loot_table/blocks/a.json",
            ),
            ("data/m/structures/a/b.nbt", "data/m/structure/a/b.nbt"),
            ("data/m/advancements/a.json", "data/m/advancement/a.json"),
            ("data/m/predicates/a.json", "data/m/predicate/a.json"),
            (
                "data/m/item_modifiers/a.json",
                "data/m/item_modifier/a.json",
            ),
            (
                "data/m/functions/a.mcfunction",
                "data/m/function/a.mcfunction",
            ),
            ("data/m/tags/blocks/a.json", "data/m/tags/block/a.json"),
            ("data/c/tags/items/a.json", "data/c/tags/item/a.json"),
            (
                "data/m/tags/entity_types/a.json",
                "data/m/tags/entity_type/a.json",
            ),
            ("data/m/tags/fluids/a.json", "data/m/tags/fluid/a.json"),
            (
                "data/m/tags/game_events/a.json",
                "data/m/tags/game_event/a.json",
            ),
            (
                "data/minecraft/tags/functions/load.json",
                "data/minecraft/tags/function/load.json",
            ),
        ] {
            assert_eq!(renamed_in_1_21(old).as_deref(), Some(new), "{old}");
        }
        for kept in [
            "data/m/recipe/a.json",
            "data/m/tags/block/a.json",
            "data/m/tags/worldgen/biome/a.json",
            "data/m/tags/blocksmith/a.json",
            "data/m/worldgen/structure/a.json",
            "data/m/recipes/",
            "assets/m/recipes/a.json",
        ] {
            assert_eq!(renamed_in_1_21(kept), None, "{kept}");
        }
    }

    #[test]
    fn enchantment_functions_name_their_options() {
        let mut t = json!({"pools": [{"entries": [{"functions": [
            {"function": "minecraft:enchant_randomly"},
            {"function": "minecraft:enchant_randomly", "enchantments": ["minecraft:soul_speed"]},
            {"function": "minecraft:enchant_randomly", "enchantments": ["m:a", "m:b"]},
            {"function": "minecraft:enchant_with_levels", "levels": 30, "treasure": true},
            {"function": "minecraft:enchant_with_levels", "levels": 5},
            {"function": "minecraft:enchant_with_levels", "levels": 5, "options": "#m:t"},
            {"function": "minecraft:set_count", "treasure": true}]}]}]});
        upgrade_loot(&mut t);
        let f = &t["pools"][0]["entries"][0]["functions"];
        assert_eq!(
            f[0],
            json!({"function": "minecraft:enchant_randomly", "options": "#minecraft:on_random_loot"})
        );
        assert_eq!(f[1]["options"], "minecraft:soul_speed");
        assert_eq!(f[2]["options"], json!(["m:a", "m:b"]));
        assert_eq!(
            f[3],
            json!({"function": "minecraft:enchant_with_levels", "levels": 30, "options": "#minecraft:on_random_loot"})
        );
        assert_eq!(f[4]["options"], "#minecraft:in_enchanting_table");
        assert_eq!(f[5]["options"], "#m:t");
        assert_eq!(
            f[6],
            json!({"function": "minecraft:set_count", "treasure": true})
        );
    }
}
