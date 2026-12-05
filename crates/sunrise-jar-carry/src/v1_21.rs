//! Minecraft 1.21 (pack format 45): the data folders took singular names, enchantments became data,
//! location predicates name `biomes` and `structures`, attribute modifiers an `id`, and the loaders
//! shared the `c:` convention tags.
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

/// Forge's 1.20 convention tag groups (`forge:<group>/<name>`) and the group 1.21's `c:` tags (NeoForge's
/// and Fabric's, one set) put the same items in; a group missing here (`plates`, `gears`...) has no `c:`
/// convention tag in either loader's 1.21 list.
const FORGE_GROUPS: [(&str, &str); 38] = [
    ("barrels", "barrels"),
    ("bones", "bones"),
    ("bookshelves", "bookshelves"),
    ("chests", "chests"),
    ("cobblestone", "cobblestones"),
    ("crops", "crops"),
    ("dusts", "dusts"),
    ("dyes", "dyes"),
    ("eggs", "eggs"),
    ("end_stones", "end_stones"),
    ("ender_pearls", "ender_pearls"),
    ("feathers", "feathers"),
    ("fence_gates", "fence_gates"),
    ("fences", "fences"),
    ("gems", "gems"),
    ("glass", "glass_blocks"),
    ("glass_panes", "glass_panes"),
    ("gravel", "gravels"),
    ("gunpowder", "gunpowders"),
    ("ingots", "ingots"),
    ("leather", "leathers"),
    ("mushrooms", "mushrooms"),
    ("netherrack", "netherracks"),
    ("nuggets", "nuggets"),
    ("obsidian", "obsidians"),
    ("ores", "ores"),
    ("raw_materials", "raw_materials"),
    ("rods", "rods"),
    ("sand", "sands"),
    ("sandstone", "sandstone"),
    ("seeds", "seeds"),
    ("shulker_boxes", "shulker_boxes"),
    ("slimeballs", "slime_balls"),
    ("stone", "stones"),
    ("storage_blocks", "storage_blocks"),
    ("string", "strings"),
    ("stripped_logs", "stripped_logs"),
    ("stripped_woods", "stripped_woods"),
];

/// The 1.21 name of a convention tag written for 1.20 (`forge:ingots/iron` is `c:ingots/iron`,
/// Fabric's `c:iron_ingots` too), without its `#`; `None` for a tag that is none or has no 1.21 name.
pub fn convention_tag(tag: &str) -> Option<String> {
    let (ns, path) = tag.split_once(':')?;
    match ns {
        "forge" => {
            let (group, rest) = path
                .split_once('/')
                .map_or((path, None), |(g, r)| (g, Some(r)));
            let (_, new) = FORGE_GROUPS.iter().find(|(old, _)| *old == group)?;
            Some(match rest {
                Some(r) => format!("c:{new}/{r}"),
                None => format!("c:{new}"),
            })
        }
        // Fabric's 1.20 names put the material first: `iron_ingots`, `raw_iron_ores`.
        "c" if !path.contains('/') => {
            for (suffix, group) in [
                ("_ingots", "ingots"),
                ("_nuggets", "nuggets"),
                ("_dusts", "dusts"),
            ] {
                if let Some(material) = path.strip_suffix(suffix).filter(|m| !m.is_empty()) {
                    return Some(format!("c:{group}/{material}"));
                }
            }
            let material = path.strip_suffix("_ores").filter(|m| !m.is_empty())?;
            Some(match material.strip_prefix("raw_") {
                Some(raw) => format!("c:raw_materials/{raw}"),
                None => format!("c:ores/{material}"),
            })
        }
        _ => None,
    }
}

/// Every convention tag a data file names (`#forge:...` anywhere, a `tag` field) set to its 1.21 name, in
/// place. A `forge:` tag with no 1.21 name stays and is added to `unmapped`.
pub fn convention_tags(v: &mut Value, unmapped: &mut Vec<String>) {
    let mut name = |s: &mut String, hash: bool| {
        let tag = s.strip_prefix('#').filter(|_| hash).unwrap_or(s);
        match convention_tag(tag) {
            Some(new) => *s = if hash { format!("#{new}") } else { new },
            None if tag.starts_with("forge:") => {
                let note = format!("tag {tag} has no 1.21 `c:` convention name");
                if !unmapped.contains(&note) {
                    unmapped.push(note);
                }
            }
            None => {}
        }
    };
    fn walk(v: &mut Value, name: &mut dyn FnMut(&mut String, bool)) {
        match v {
            Value::String(s) if s.starts_with('#') => name(s, true),
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, name)),
            Value::Object(o) => {
                for (k, x) in o.iter_mut() {
                    match x {
                        Value::String(s) if k == "tag" => name(s, false),
                        _ => walk(x, name),
                    }
                }
            }
            _ => {}
        }
    }
    walk(v, &mut name);
}

/// The 1.21 file of a tag file written for 1.20 (`data/forge/tags/item/ingots/iron.json` is
/// `data/c/tags/item/ingots/iron.json`); `None` for any other file. `name` has its 1.21 folder names.
pub fn convention_path(name: &str) -> Option<String> {
    let rest = name.strip_prefix("data/")?;
    let (ns, rest) = rest.split_once("/tags/")?;
    let (kind, file) = rest.split_once('/')?;
    let tag = convention_tag(&format!("{ns}:{}", file.strip_suffix(".json")?))?;
    Some(format!(
        "data/c/tags/{kind}/{}.json",
        tag.strip_prefix("c:")?
    ))
}

/// The location predicates of 1.21 name `biomes` and `structures` where 1.20's named one `biome` and
/// one `structure`; in place wherever a file holds a location predicate (an entity predicate's
/// `location`, `stepping_on` and `movement_affected_by`, a trigger's `start_position`, a
/// `location_check` condition's `predicate`).
pub fn locations(v: &mut Value) {
    fn rename(p: &mut Value) {
        let Some(o) = p.as_object_mut() else {
            return;
        };
        for (old, new) in [("biome", "biomes"), ("structure", "structures")] {
            if !o.contains_key(new)
                && let Some(x) = o.remove(old)
            {
                o.insert(new.into(), x);
            }
        }
        // A block's `tag` is `blocks` naming that tag.
        for (field, set) in [("block", "blocks"), ("fluid", "fluids")] {
            if let Some(Value::Object(b)) = o.get_mut(field)
                && !b.contains_key(set)
                && let Some(Value::String(t)) = b.remove("tag")
            {
                b.insert(set.into(), Value::String(format!("#{t}")));
            }
        }
    }
    match v {
        Value::Array(a) => a.iter_mut().for_each(locations),
        Value::Object(o) => {
            let check = o
                .get("condition")
                .or_else(|| o.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|k| k.strip_prefix("minecraft:").unwrap_or(k) == "location_check");
            for (k, x) in o.iter_mut() {
                if matches!(
                    k.as_str(),
                    "location" | "stepping_on" | "movement_affected_by" | "start_position"
                ) || (check && k == "predicate")
                {
                    rename(x);
                }
                locations(x);
            }
        }
        _ => {}
    }
}

/// An id 1.21's attribute modifiers name by resource location, from the `name` 1.20's gave them.
fn modifier_id(name: &str) -> String {
    let id: String = name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.-/".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() { "modifier".into() } else { id }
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
            // Looting is an enchantment like any other in 1.21: a count bonus and a chance bonus name it.
            if matches!(kind, Some("looting_enchant")) {
                o.insert(
                    "function".into(),
                    json!("minecraft:enchanted_count_increase"),
                );
                o.insert("enchantment".into(), json!("minecraft:looting"));
            }
            let condition = o.get("condition").and_then(Value::as_str);
            if condition.is_some_and(|c| {
                c.strip_prefix("minecraft:").unwrap_or(c) == "random_chance_with_looting"
            }) {
                let chance = o.remove("chance").and_then(|c| c.as_f64()).unwrap_or(0.0);
                let per_level = o
                    .remove("looting_multiplier")
                    .and_then(|c| c.as_f64())
                    .unwrap_or(0.0);
                // Vanilla's data writes these as the Java floats they were.
                let float = |f: f32| json!(format!("{f}").parse::<f64>().unwrap_or_default());
                o.insert(
                    "condition".into(),
                    json!("minecraft:random_chance_with_enchanted_bonus"),
                );
                o.insert("unenchanted_chance".into(), json!(chance));
                o.insert("enchanted_chance".into(), json!({"type": "minecraft:linear",
                    "base": float(chance as f32 + per_level as f32), "per_level_above_first": per_level}));
                o.insert("enchantment".into(), json!("minecraft:looting"));
            }
            if matches!(kind, Some("set_attributes"))
                && let Some(Value::Array(modifiers)) = o.get_mut("modifiers")
            {
                for m in modifiers.iter_mut().filter_map(Value::as_object_mut) {
                    if let Some(Value::String(name)) = m.remove("name") {
                        m.insert("id".into(), json!(modifier_id(&name)));
                        m.remove("uuid");
                    }
                }
            }
            o.values_mut().for_each(upgrade_loot);
        }
        _ => {}
    }
}

/// What each int and float provider of world generation held in a `value` object before 1.21 (the
/// `uniform` of a feature's radius, a carver's `yScale`, a placement's `count`), with the keys it
/// held: 1.21 writes them beside `type`. Vanilla 1.20.1's data has the object, 1.21.1's has not.
const WRAPPED_PROVIDERS: [(&str, &[&str]); 7] = [
    ("uniform", &["max_inclusive", "min_inclusive"]),
    ("uniform", &["max_exclusive", "min_inclusive"]),
    ("biased_to_bottom", &["max_inclusive", "min_inclusive"]),
    ("clamped", &["max_inclusive", "min_inclusive", "source"]),
    ("clamped_normal", &["deviation", "max", "mean", "min"]),
    (
        "clamped_normal",
        &["deviation", "max_inclusive", "mean", "min_inclusive"],
    ),
    ("trapezoid", &["max", "min", "plateau"]),
];

/// Moves the `value` object of the world generation providers of [`WRAPPED_PROVIDERS`] up beside
/// their `type`. Only an object that holds exactly the keys its provider holds is touched, so a
/// 1.21 file passes as it is.
pub fn flat_providers(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(flat_providers),
        Value::Object(o) => {
            o.values_mut().for_each(flat_providers);
            let kind = o.get("type").and_then(Value::as_str);
            let kind = kind.map(|k| k.strip_prefix("minecraft:").unwrap_or(k));
            let wrapped = kind.is_some_and(|kind| {
                o.len() == 2
                    && o.get("value")
                        .and_then(Value::as_object)
                        .is_some_and(|inner| {
                            WRAPPED_PROVIDERS.iter().any(|(k, keys)| {
                                *k == kind
                                    && inner.len() == keys.len()
                                    && keys.iter().all(|key| inner.contains_key(*key))
                            })
                        })
            });
            if wrapped && let Some(Value::Object(inner)) = o.remove("value") {
                o.extend(inner);
            }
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

    #[test]
    fn convention_tags_take_their_1_21_names() {
        for (old, new) in [
            ("forge:ingots/iron", "c:ingots/iron"),
            ("forge:ingots", "c:ingots"),
            ("forge:slimeballs", "c:slime_balls"),
            ("forge:glass/colorless", "c:glass_blocks/colorless"),
            ("forge:storage_blocks/raw_iron", "c:storage_blocks/raw_iron"),
            ("c:iron_ingots", "c:ingots/iron"),
            ("c:raw_iron_ores", "c:raw_materials/iron"),
            ("c:iron_ores", "c:ores/iron"),
            ("c:gold_nuggets", "c:nuggets/gold"),
        ] {
            assert_eq!(convention_tag(old).as_deref(), Some(new), "{old}");
        }
        for same in [
            "forge:plates/iron",
            "c:ingots/iron",
            "c:ores",
            "minecraft:logs",
            "c:_ingots",
        ] {
            assert_eq!(convention_tag(same), None, "{same}");
        }
        let mut v = json!({"key": {"i": {"tag": "forge:ingots/iron"}, "p": {"tag": "forge:plates/tin"}},
            "values": ["#forge:ores/tin", "#forge:gears", "m:x"], "tag": "minecraft:logs"});
        let mut unmapped = Vec::new();
        convention_tags(&mut v, &mut unmapped);
        assert_eq!(
            v,
            json!({"key": {"i": {"tag": "c:ingots/iron"}, "p": {"tag": "forge:plates/tin"}},
            "values": ["#c:ores/tin", "#forge:gears", "m:x"], "tag": "minecraft:logs"})
        );
        assert_eq!(
            unmapped,
            [
                "tag forge:plates/tin has no 1.21 `c:` convention name",
                "tag forge:gears has no 1.21 `c:` convention name"
            ]
        );
        assert_eq!(
            convention_path("data/forge/tags/item/ingots/iron.json").as_deref(),
            Some("data/c/tags/item/ingots/iron.json")
        );
        assert_eq!(
            convention_path("data/c/tags/block/iron_ores.json").as_deref(),
            Some("data/c/tags/block/ores/iron.json")
        );
        assert_eq!(convention_path("data/forge/tags/item/plates.json"), None);
        assert_eq!(convention_path("data/c/tags/item/ingots/iron.json"), None);
    }

    #[test]
    fn locations_and_attribute_modifiers() {
        let mut v = json!({"predicate": {"location": {"biome": "m:b", "structure": "m:s"},
            "stepping_on": {"biome": "m:c"}, "nbt": {"biome": "keep"}},
            "c": {"condition": "minecraft:location_check", "predicate": {"biome": "m:d", "biomes": "m:e",
                "block": {"tag": "m:logs"}, "fluid": {"tag": "m:water"}}}});
        locations(&mut v);
        assert_eq!(
            v["predicate"]["location"],
            json!({"biomes": "m:b", "structures": "m:s"})
        );
        assert_eq!(v["predicate"]["stepping_on"], json!({"biomes": "m:c"}));
        assert_eq!(v["predicate"]["nbt"], json!({"biome": "keep"}));
        assert_eq!(
            v["c"]["predicate"],
            json!({"biomes": "m:e", "biome": "m:d", "block": {"blocks": "#m:logs"},
                "fluid": {"fluids": "#m:water"}})
        );
        let mut t = json!({"function": "minecraft:set_attributes", "modifiers": [
            {"name": "Big Hit", "uuid": "x", "attribute": "a", "operation": "addition", "amount": 1, "slot": "mainhand"}]});
        upgrade_loot(&mut t);
        assert_eq!(
            t["modifiers"][0],
            json!({"id": "big_hit", "attribute": "a", "operation": "addition",
            "amount": 1, "slot": "mainhand"})
        );
    }

    #[test]
    fn looting_is_an_enchantment() {
        let mut t = json!({"conditions": [{"condition": "minecraft:random_chance_with_looting",
            "chance": 0.025, "looting_multiplier": 0.01}],
            "functions": [{"function": "minecraft:looting_enchant", "count": {"min": 0, "max": 1}}]});
        upgrade_loot(&mut t);
        assert_eq!(
            t["conditions"][0],
            json!({"condition": "minecraft:random_chance_with_enchanted_bonus",
            "unenchanted_chance": 0.025, "enchantment": "minecraft:looting",
            "enchanted_chance": {"type": "minecraft:linear", "base": 0.035, "per_level_above_first": 0.01}})
        );
        assert_eq!(
            t["functions"][0],
            json!({"function": "minecraft:enchanted_count_increase",
            "enchantment": "minecraft:looting", "count": {"min": 0, "max": 1}})
        );
    }
    #[test]
    fn wrapped_providers_come_up() {
        let mut v = json!({"a": {"type": "minecraft:uniform", "value": {"min_inclusive": 1, "max_inclusive": 2}},
            "b": {"type": "minecraft:clamped", "value": {"source": {"type": "minecraft:uniform",
                "value": {"min_inclusive": -1, "max_inclusive": 3}}, "min_inclusive": 0, "max_inclusive": 2}},
            "c": {"type": "minecraft:constant", "value": 4}, "d": {"type": "minecraft:uniform", "value": 4},
            "e": {"type": "minecraft:weighted_state_provider", "value": {"min_inclusive": 1, "max_inclusive": 2}}});
        let once = {
            flat_providers(&mut v);
            v.clone()
        };
        assert_eq!(
            once,
            json!({"a": {"type": "minecraft:uniform", "min_inclusive": 1, "max_inclusive": 2},
                "b": {"type": "minecraft:clamped", "source": {"type": "minecraft:uniform",
                    "min_inclusive": -1, "max_inclusive": 3}, "min_inclusive": 0, "max_inclusive": 2},
                "c": {"type": "minecraft:constant", "value": 4}, "d": {"type": "minecraft:uniform", "value": 4},
                "e": {"type": "minecraft:weighted_state_provider", "value": {"min_inclusive": 1, "max_inclusive": 2}}})
        );
        flat_providers(&mut v);
        assert_eq!(v, once);
    }
}
