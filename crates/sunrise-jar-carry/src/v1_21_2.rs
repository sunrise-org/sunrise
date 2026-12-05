//! Minecraft 1.21.2: recipe ingredients became plain ids and `#tags`.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 2);

/// A recipe type in the `minecraft` namespace: 26.3 assumes it for a type with no namespace.
pub fn minecraft_type(kind: &str) -> bool {
    kind.starts_with("minecraft:") || !kind.contains(':')
}

/// A 1.21.1 ingredient (`{"item": id}`, `{"tag": t}` or a list of those) as
/// 26.3's (`"id"`, `"#t"`, `["id", ...]`); `None` for what has no 26.3 form
/// (custom ingredient types, tags inside lists).
pub fn ingredient(v: &Value) -> Option<Value> {
    match v {
        Value::String(_) => Some(v.clone()),
        Value::Object(o) if o.len() == 1 => {
            if let Some(Value::String(id)) = o.get("item") {
                Some(json!(id))
            } else if let Some(Value::String(tag)) = o.get("tag") {
                Some(json!(format!("#{tag}")))
            } else {
                None
            }
        }
        Value::Array(list) => {
            let ids: Option<Vec<Value>> = list
                .iter()
                .map(|x| {
                    x.get("item")
                        .filter(|_| x.as_object().is_some_and(|o| o.len() == 1))
                        .cloned()
                })
                .collect();
            match ids? {
                ids if ids.len() == 1 => ids.into_iter().next(),
                ids => Some(Value::Array(ids)),
            }
        }
        _ => None,
    }
}

/// A vanilla recipe upgraded in place; `false` (unchanged) when it is not
/// a vanilla type or one of its ingredients has no 26.3 form.
pub fn upgrade_recipe(recipe: &mut Value) -> bool {
    let kind = recipe["type"].as_str().unwrap_or("");
    if !minecraft_type(kind) || recipe.get("neoforge:conditions").is_some() {
        return false;
    }
    let mut out = recipe.clone();
    if let Some(key) = out.get_mut("key").and_then(Value::as_object_mut) {
        for v in key.values_mut() {
            let Some(new) = ingredient(v) else {
                return false;
            };
            *v = new;
        }
    }
    if let Some(list) = out.get_mut("ingredients").and_then(Value::as_array_mut) {
        for v in list.iter_mut() {
            let Some(new) = ingredient(v) else {
                return false;
            };
            *v = new;
        }
    }
    for field in ["ingredient", "base", "addition", "template"] {
        if let Some(v) = out.get_mut(field) {
            let Some(new) = ingredient(v) else {
                return false;
            };
            *v = new;
        }
    }
    *recipe = out;
    true
}

/// A 1.21.1 advancement in 26.3's shape, in place: `recipe_unlocked` names its `recipes` (a recipe id
/// or a list of them), and `killed_by_crossbow` is `killed_by_arrow` with the crossbow it fired from.
pub fn upgrade_advancement(v: &mut Value) {
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let trigger = c["trigger"].as_str().unwrap_or("");
        let trigger = trigger
            .strip_prefix("minecraft:")
            .unwrap_or(trigger)
            .to_owned();
        let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut) else {
            if trigger == "killed_by_crossbow" {
                c["trigger"] = json!("minecraft:killed_by_arrow");
                c["conditions"] = json!({"fired_from_weapon": {"items": "minecraft:crossbow"}});
            }
            continue;
        };
        match trigger.as_str() {
            "recipe_unlocked" => {
                if let Some(r) = conditions.remove("recipe") {
                    conditions.entry("recipes").or_insert(r);
                }
            }
            "recipe_crafted" | "crafter_recipe_crafted" => {
                if let Some(r) = conditions.remove("recipe_id") {
                    conditions.entry("recipes").or_insert(r);
                }
            }
            "killed_by_crossbow" => {
                conditions
                    .entry("fired_from_weapon")
                    .or_insert(json!({"items": "minecraft:crossbow"}));
                c["trigger"] = json!("minecraft:killed_by_arrow");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upgrades_ingredients() {
        let mut r = json!({"type": "minecraft:crafting_shaped", "pattern": ["##"],
            "key": {"#": {"item": "gem:gem"}, "s": {"tag": "c:rods/wooden"}},
            "result": {"id": "gem:gem_block", "count": 1}});
        assert!(upgrade_recipe(&mut r));
        assert_eq!(r["key"], json!({"#": "gem:gem", "s": "#c:rods/wooden"}));
        let mut custom = json!({"type": "gem:infuse", "ingredient": {"item": "gem:gem"}});
        assert!(!upgrade_recipe(&mut custom));
        let mut tag_list = json!({"type": "minecraft:smelting",
            "ingredient": [{"tag": "c:ores"}, {"item": "gem:gem"}]});
        assert!(!upgrade_recipe(&mut tag_list));
    }

    #[test]
    fn advancement_triggers_take_their_26_3_names() {
        let mut a = json!({"criteria": {
            "r": {"trigger": "minecraft:recipe_unlocked", "conditions": {"recipe": "m:a"}},
            "x": {"trigger": "minecraft:killed_by_crossbow", "conditions": {"unique_entity_types": 2}},
            "c": {"trigger": "minecraft:recipe_crafted", "conditions": {"recipe_id": "m:b"}},
            "bare": {"trigger": "minecraft:killed_by_crossbow"}}});
        upgrade_advancement(&mut a);
        assert_eq!(a["criteria"]["r"]["conditions"], json!({"recipes": "m:a"}));
        assert_eq!(
            a["criteria"]["x"],
            json!({"trigger": "minecraft:killed_by_arrow", "conditions": {
            "unique_entity_types": 2, "fired_from_weapon": {"items": "minecraft:crossbow"}}})
        );
        assert_eq!(a["criteria"]["c"]["conditions"], json!({"recipes": "m:b"}));
        assert_eq!(
            a["criteria"]["bare"]["trigger"],
            "minecraft:killed_by_arrow"
        );
    }
}
