//! Minecraft 1.19.4: a biome's `precipitation` (`none`, `rain`, `snow`) became the flag
//! `has_precipitation`; rain or snow follows from the temperature where the biome is. Damage sources
//! became data, so a damage predicate's flags became damage type tags, a structure feature a structure,
//! and the `location`, `slept_in_bed` and `hero_of_the_village` triggers took their place as an entity
//! predicate of `player`.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 19, 4);

/// A biome with `has_precipitation` for its `precipitation`.
pub fn biome(v: &mut Value) {
    let Some(o) = v.as_object_mut() else { return };
    if let Some(p) = o.remove("precipitation")
        && !o.contains_key("has_precipitation")
    {
        o.insert(
            "has_precipitation".into(),
            Value::Bool(p.as_str() != Some("none")),
        );
    }
}

/// The damage type tag a damage predicate's flag became; `is_magic` has no tag in 1.19.4.
const DAMAGE_FLAGS: [(&str, &str); 7] = [
    ("bypasses_armor", "minecraft:bypasses_armor"),
    (
        "bypasses_invulnerability",
        "minecraft:bypasses_invulnerability",
    ),
    ("bypasses_magic", "minecraft:bypasses_effects"),
    ("is_explosion", "minecraft:is_explosion"),
    ("is_fire", "minecraft:is_fire"),
    ("is_lightning", "minecraft:is_lightning"),
    ("is_projectile", "minecraft:is_projectile"),
];

/// An entity predicate's `player`, `lightning_bolt` and `fishing_hook` objects and its `catType` texture
/// as the `type_specific` predicate of 1.19.4, in place. `player` is a predicate here only when it holds
/// nothing but player fields: a trigger's `player` field holds an entity predicate or a condition list.
fn type_specific(o: &mut serde_json::Map<String, Value>) {
    const PLAYER: [&str; 6] = [
        "looking_at",
        "gamemode",
        "stats",
        "recipes",
        "advancements",
        "input",
    ];
    if o.contains_key("type_specific") {
        return;
    }
    let player = o
        .get("player")
        .and_then(Value::as_object)
        .is_some_and(|p| p.keys().all(|k| PLAYER.contains(&k.as_str())));
    let (key, kind) = [
        ("player", "player"),
        ("lightning_bolt", "lightning"),
        ("fishing_hook", "fishing_hook"),
    ]
    .into_iter()
    .find(|(k, _)| o.get(*k).is_some_and(Value::is_object) && (*k != "player" || player))
    .unzip();
    if let (Some(key), Some(kind)) = (key, kind)
        && let Some(Value::Object(mut fields)) = o.remove(key)
    {
        fields.insert("type".into(), kind.into());
        o.insert("type_specific".into(), Value::Object(fields));
        return;
    }
    // A cat texture `m:textures/entity/cat/<name>.png` is the variant `m:<name>`.
    if let Some(Value::String(t)) = o.get("catType")
        && let Some((ns, path)) = t.split_once(':')
        && let Some(name) = path
            .strip_prefix("textures/entity/cat/")
            .and_then(|n| n.strip_suffix(".png"))
    {
        let variant = format!("{ns}:{name}");
        o.remove("catType");
        o.insert(
            "type_specific".into(),
            json!({"type": "cat", "variant": variant}),
        );
    }
}

/// An advancement, loot table or predicate in 1.19.4's shape, in place, wherever the old shape sits.
pub fn upgrade(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(upgrade),
        Value::Object(o) => {
            let flags: Vec<_> = DAMAGE_FLAGS
                .iter()
                .filter(|(k, _)| o.get(*k).is_some_and(Value::is_boolean))
                .collect();
            if !flags.is_empty() {
                let mut tags = match o.remove("tags") {
                    Some(Value::Array(t)) => t,
                    _ => Vec::new(),
                };
                for (k, tag) in flags {
                    let expected = o.remove(*k).and_then(|b| b.as_bool()).unwrap_or(true);
                    tags.push(json!({"id": tag, "expected": expected}));
                }
                o.insert("tags".into(), Value::Array(tags));
            }
            type_specific(o);
            for (k, x) in o.iter_mut() {
                if matches!(k.as_str(), "location" | "stepping_on" | "predicate")
                    && let Some(l) = x.as_object_mut()
                    && let Some(f) = l.remove("feature")
                {
                    l.entry("structure").or_insert(f);
                }
                upgrade(x);
            }
        }
        _ => {}
    }
}

/// An advancement's location triggers with the `location` predicate as an entity predicate of `player`.
pub fn upgrade_advancement(v: &mut Value) {
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let trigger = c["trigger"].as_str().unwrap_or("");
        let trigger = trigger.strip_prefix("minecraft:").unwrap_or(trigger);
        if !matches!(trigger, "location" | "slept_in_bed" | "hero_of_the_village") {
            continue;
        }
        let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut) else {
            continue;
        };
        if !conditions.get("location").is_some_and(Value::is_object) {
            continue;
        }
        let location = conditions.remove("location").unwrap_or_default();
        let entry = json!({"condition": "minecraft:entity_properties", "entity": "this",
            "predicate": {"location": location}});
        let player = match conditions.remove("player") {
            Some(Value::Array(mut l)) => {
                l.push(entry);
                l
            }
            Some(p) if p.is_object() => vec![
                json!({"condition": "minecraft:entity_properties", "entity": "this", "predicate": p}),
                entry,
            ],
            _ => vec![entry],
        };
        conditions.insert("player".into(), Value::Array(player));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn precipitation_becomes_a_flag() {
        for (old, flag) in [("rain", true), ("snow", true), ("none", false)] {
            let mut v = json!({"precipitation": old, "temperature": 0.5});
            biome(&mut v);
            assert_eq!(v, json!({"has_precipitation": flag, "temperature": 0.5}));
        }
        let mut v = json!({"has_precipitation": false});
        biome(&mut v);
        assert_eq!(v, json!({"has_precipitation": false}));
    }

    #[test]
    fn type_specific_fields_move_into_their_predicate() {
        let mut v = json!({"a": {"player": {"looking_at": {"type": "m:g"}}, "type": "m:p"},
            "b": {"catType": "minecraft:textures/entity/cat/tabby.png"},
            "c": {"lightning_bolt": {"blocks_set_on_fire": 0}},
            "d": {"player": {"type": "m:x"}}});
        upgrade(&mut v);
        assert_eq!(
            v["a"]["type_specific"],
            json!({"type": "player", "looking_at": {"type": "m:g"}})
        );
        assert_eq!(
            v["b"],
            json!({"type_specific": {"type": "cat", "variant": "minecraft:tabby"}})
        );
        assert_eq!(
            v["c"],
            json!({"type_specific": {"type": "lightning", "blocks_set_on_fire": 0}})
        );
        assert_eq!(v["d"], json!({"player": {"type": "m:x"}}));
    }

    #[test]
    fn damage_flags_and_locations_take_1_19_4_shapes() {
        let mut v = json!({"criteria": {"a": {"trigger": "minecraft:location",
            "conditions": {"location": {"feature": "m:s"}}},
            "b": {"trigger": "minecraft:player_hurt_entity", "conditions": {"damage": {"type":
            {"is_projectile": true, "is_fire": false, "direct_entity": {"type": "m:x"}}}}}}});
        upgrade_advancement(&mut v);
        upgrade(&mut v);
        assert_eq!(
            v["criteria"]["a"]["conditions"],
            json!({"player": [{"condition": "minecraft:entity_properties", "entity": "this",
                "predicate": {"location": {"structure": "m:s"}}}]})
        );
        assert_eq!(
            v["criteria"]["b"]["conditions"]["damage"]["type"],
            json!({"direct_entity": {"type": "m:x"}, "tags": [
                {"id": "minecraft:is_fire", "expected": false},
                {"id": "minecraft:is_projectile", "expected": true}]})
        );
    }
}
