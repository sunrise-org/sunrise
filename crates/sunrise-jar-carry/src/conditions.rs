//! Loader load conditions on a data file (`neoforge:conditions`, `forge:conditions`,
//! `fabric:load_conditions`): 26.3 has none, so a file's conditions are settled when it is carried.
use serde_json::Value;

const KEYS: [&str; 3] = [
    "neoforge:conditions",
    "forge:conditions",
    "fabric:load_conditions",
];

/// Whether `file`'s conditions hold with the mods `loaded`; the keys are removed from it, as 26.3 has no
/// use for them. A file with none passes. A condition this does not know fails, so its file stays out.
pub fn settle(file: &mut Value, loaded: &dyn Fn(&str) -> bool) -> bool {
    let legacy = legacy(file);
    let Some(o) = file.as_object_mut() else {
        return true;
    };
    KEYS.iter()
        .copied()
        .chain(legacy.then_some("conditions"))
        .filter_map(|k| o.remove(k))
        .all(|list| match &list {
            Value::Array(list) => list.iter().all(|c| holds(c, loaded)),
            one => holds(one, loaded),
        })
}

pub fn present(file: &Value) -> bool {
    KEYS.iter().any(|k| file.get(*k).is_some()) || legacy(file)
}

/// Forge 1.18.2 to 1.20.1 keep a file's conditions under a plain top-level `conditions`, as objects with a `type`;
/// a loot condition is named `condition`, so a list of those is not this.
fn legacy(file: &Value) -> bool {
    file["conditions"].as_array().is_some_and(|l| {
        !l.is_empty()
            && l.iter()
                .all(|c| c.get("type").is_some() && c.get("condition").is_none())
    })
}

/// One condition: NeoForge and Forge name it `type`, Fabric `condition`; the three loaders' namespaces
/// share the names this knows.
fn holds(c: &Value, loaded: &dyn Fn(&str) -> bool) -> bool {
    let kind = c["type"].as_str().or_else(|| c["condition"].as_str());
    let Some((ns, name)) = kind.map(|k| k.split_once(':').unwrap_or(("", k))) else {
        return false;
    };
    if !matches!(ns, "neoforge" | "forge" | "fabric" | "") {
        return false;
    }
    let all = |key: &str| {
        c[key]
            .as_array()
            .map(|l| l.iter().all(|x| holds(x, loaded)))
    };
    let mods = |all: bool| {
        let ids = c["values"].as_array()?;
        let mut loaded_ids = ids.iter().map(|v| v.as_str().is_some_and(loaded));
        Some(if all {
            loaded_ids.all(|b| b)
        } else {
            loaded_ids.any(|b| b)
        })
    };
    match name {
        "true" => true,
        "false" => false,
        "mod_loaded" => c["modid"].as_str().is_some_and(loaded),
        "not" => !holds(&c["value"], loaded),
        "and" => all("values").unwrap_or(false),
        "or" => c["values"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| holds(x, loaded))),
        "all_mods_loaded" => mods(true).unwrap_or(false),
        "any_mods_loaded" => mods(false).unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conditions_are_settled_against_the_loaded_mods() {
        let loaded = |id: &str| id == "geckolib";
        let mut kept = json!({"type": "minecraft:crafting_shapeless", "neoforge:conditions": [
            {"type": "neoforge:and", "values": [
                {"type": "neoforge:mod_loaded", "modid": "geckolib"},
                {"type": "neoforge:not", "value": {"type": "neoforge:mod_loaded", "modid": "jei"}}]}]});
        assert!(settle(&mut kept, &loaded));
        assert_eq!(kept, json!({"type": "minecraft:crafting_shapeless"}));
        for dropped in [
            json!({"neoforge:conditions": [{"type": "neoforge:mod_loaded", "modid": "jei"}]}),
            json!({"forge:conditions": [{"type": "forge:false"}]}),
            json!({"forge:conditions": [{"type": "forge:or", "values": []}]}),
            // Unknown: dropped.
            json!({"neoforge:conditions": [{"type": "m:config_flag", "flag": "x"}]}),
            json!({"fabric:load_conditions": [{"condition": "fabric:all_mods_loaded",
                "values": ["geckolib", "jei"]}]}),
        ] {
            assert!(!settle(&mut dropped.clone(), &loaded), "{dropped}");
        }
        let mut fabric = json!({"fabric:load_conditions": [{"condition": "fabric:any_mods_loaded",
            "values": ["jei", "geckolib"]}, {"condition": "fabric:true"}]});
        assert!(settle(&mut fabric, &loaded));
        assert!(settle(&mut json!({"type": "minecraft:smelting"}), &loaded));
        // Forge 1.20.1's plain `conditions`; loot conditions (`condition`) are left alone.
        let mut forge = json!({"type": "minecraft:smelting",
            "conditions": [{"type": "forge:mod_loaded", "modid": "geckolib"}]});
        assert!(settle(&mut forge, &loaded));
        assert_eq!(forge, json!({"type": "minecraft:smelting"}));
        let absent = json!({"conditions": [{"type": "forge:mod_loaded", "modid": "jei"}]});
        assert!(!settle(&mut absent.clone(), &loaded));
        let mut loot = json!({"conditions": [{"condition": "minecraft:survives_explosion"}]});
        assert!(!present(&loot) && settle(&mut loot, &loaded));
    }
}
