//! Minecraft 1.21.9: `chain` became `iron_chain`, in blocks, items, models and textures.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 9);

/// Block and item ids vanilla renamed after 1.21.1, as its datafixers
/// rename them in worlds (DataVersion 4541: the chain became the iron chain
/// when copper chains came in). A data file naming the old id fails to load
/// in 26.3: a recipe, a loot entry, a processor's block match.
const RENAMED_IDS: [(&str, &str); 1] = [("minecraft:chain", "minecraft:iron_chain")];

/// Every string of a data file that is a renamed id ([`RENAMED_IDS`]) set to
/// the new one, in place; whether any was.
pub fn renamed_ids(v: &mut Value) -> bool {
    match v {
        Value::String(s) => match RENAMED_IDS.iter().find(|(old, _)| s == old) {
            Some((_, new)) => {
                *s = (*new).to_owned();
                true
            }
            None => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |c, x| renamed_ids(x) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| renamed_ids(x) | c),
        _ => false,
    }
}

/// Every string of a model or block state file that is a renamed id's block or
/// item model or texture (`minecraft:block/chain`, `item/chain`) set to the
/// new one's, in place; whether any was. 26.3 has only `iron_chain`'s.
pub fn renamed_assets(v: &mut Value) -> bool {
    match v {
        Value::String(s) => {
            let path = s.strip_prefix("minecraft:").unwrap_or(s);
            let renamed = RENAMED_IDS.iter().find_map(|(old, new)| {
                let (old, new) = (
                    old.strip_prefix("minecraft:")?,
                    new.strip_prefix("minecraft:")?,
                );
                ["block/", "item/"].iter().find_map(|kind| {
                    (path.strip_prefix(kind)? == old).then(|| format!("minecraft:{kind}{new}"))
                })
            });
            renamed.map(|new| *s = new).is_some()
        }
        Value::Array(a) => a.iter_mut().fold(false, |c, x| renamed_assets(x) | c),
        Value::Object(o) => {
            // 1.21.1's `template_farmland` (`dirt`, `top`) is 26.3's indented cube, its dirt the side and bottom.
            let farmland = o.get("parent").and_then(Value::as_str).is_some_and(|p| {
                p.strip_prefix("minecraft:").unwrap_or(p) == "block/template_farmland"
            });
            if farmland {
                o.insert(
                    "parent".into(),
                    json!("minecraft:block/template_cube_bottom_top_indented"),
                );
                if let Some(t) = o.get_mut("textures").and_then(Value::as_object_mut)
                    && let Some(dirt) = t.get("dirt").cloned()
                {
                    t.entry("side").or_insert(dirt.clone());
                    t.entry("bottom").or_insert(dirt);
                }
            }
            // A block state variant: 1.21.1's Gson read `"true"` and `"90"`, 26.3's codec does not.
            let mut typed = false;
            if o.contains_key("model") {
                for (key, v) in o.iter_mut() {
                    let new = match (key.as_str(), v.as_str()) {
                        ("uvlock", Some(s)) => s.parse::<bool>().ok().map(Value::from),
                        ("x" | "y" | "weight", Some(s)) => s.parse::<i64>().ok().map(Value::from),
                        _ => None,
                    };
                    typed |= new.map(|new| *v = new).is_some();
                }
            }
            o.values_mut()
                .fold(farmland | typed, |c, x| renamed_assets(x) | c)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renames_ids_vanilla_renamed() {
        let mut recipe = json!({"type": "minecraft:crafting_shaped", "pattern": ["c"],
            "key": {"c": {"item": "minecraft:chain"}}, "result": {"id": "m:sign", "count": 1}});
        assert!(renamed_ids(&mut recipe));
        assert_eq!(recipe["key"]["c"]["item"], "minecraft:iron_chain");
        let mut rule = json!({"input_predicate": {"predicate_type": "minecraft:block_match",
            "block": "minecraft:chain"}, "output_state": {"id": "minecraft:chain",
            "properties": {"axis": "y"}}});
        assert!(renamed_ids(&mut rule));
        assert_eq!(rule["input_predicate"]["block"], "minecraft:iron_chain");
        assert_eq!(rule["output_state"]["id"], "minecraft:iron_chain");
        // Only whole ids: other blocks and mods' own chains stay.
        let mut other = json!([
            "minecraft:chain_command_block",
            "m:chain",
            "minecraft:iron_chain"
        ]);
        assert!(!renamed_ids(&mut other));
    }

    /// Tom's Simple Storage writes `"uvlock": "true"`: 1.21.1 read a block state variant with Gson, which
    /// took strings for booleans and numbers; 26.3's codec does not, and the whole block state failed.
    #[test]
    fn block_state_variants_take_strings_as_their_booleans_and_numbers() {
        let mut state = json!({"multipart": [{"apply": {"uvlock": "true", "x": "90",
            "model": "t:block/cable"}, "when": {"x": "1", "down": "false"}}],
            "variants": {"": [{"model": "t:a", "y": 180, "weight": "3"}]}});
        assert!(renamed_assets(&mut state));
        assert_eq!(
            state,
            json!({"multipart": [{"apply": {"uvlock": true, "x": 90, "model": "t:block/cable"},
                "when": {"x": "1", "down": "false"}}],
                "variants": {"": [{"model": "t:a", "y": 180, "weight": 3}]}})
        );
    }

    /// 1.21.1's farmland template (`dirt` and `top`) is 26.3's `template_cube_bottom_top_indented`, whose
    /// dirt is its `side` and `bottom` (26.3's farmland model).
    #[test]
    fn farmland_template_is_26_3s_indented_cube() {
        let mut model = json!({"parent": "block/template_farmland",
            "textures": {"dirt": "minecraft:block/gravel", "top": "m:block/raked"}});
        assert!(renamed_assets(&mut model));
        assert_eq!(
            model,
            json!({"parent": "minecraft:block/template_cube_bottom_top_indented", "textures": {
                "dirt": "minecraft:block/gravel", "side": "minecraft:block/gravel",
                "bottom": "minecraft:block/gravel", "top": "m:block/raked"}})
        );
    }
}
