//! Minecraft 1.20.2: an advancement trigger's entity and location fields are lists of loot conditions.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 2);

/// The condition fields of a trigger that take a loot predicate; before 1.20.2 each could be one entity
/// predicate instead of a list of conditions.
const CONTEXT_KEYS: [&str; 11] = [
    "player",
    "entity",
    "parent",
    "partner",
    "child",
    "zombie",
    "villager",
    "bystander",
    "lightning",
    "projectile",
    "source",
];

/// An entity predicate as the condition list that matches it.
fn wrapped(predicate: Value) -> Value {
    json!([{"condition": "minecraft:entity_properties", "entity": "this", "predicate": predicate}])
}

/// A pre-1.20.2 advancement in the list form, in place: an entity predicate object in a trigger's entity
/// field ([`CONTEXT_KEYS`], and each of `victims`) is an `entity_properties` condition on it, and a
/// `placed_block`, `item_used_on_block` or `allay_drop_item_on_block` trigger's `block`, `state`, `item` and `location` predicates are
/// the `block_state_property`, `match_tool` and `location_check` conditions of its `location` list.
pub fn upgrade_advancement(v: &mut Value) {
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let trigger = c["trigger"].as_str().unwrap_or("");
        let trigger = trigger
            .strip_prefix("minecraft:")
            .unwrap_or(trigger)
            .to_owned();
        let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut) else {
            continue;
        };
        for key in CONTEXT_KEYS {
            if let Some(slot) = conditions.get_mut(key)
                && slot.is_object()
            {
                *slot = wrapped(slot.take());
            }
        }
        if let Some(Value::Array(victims)) = conditions.get_mut("victims") {
            for slot in victims.iter_mut().filter(|s| s.is_object()) {
                *slot = wrapped(slot.take());
            }
        }
        let legacy = matches!(
            trigger.as_str(),
            "placed_block" | "item_used_on_block" | "allay_drop_item_on_block"
        ) && (conditions.get("location").is_some_and(Value::is_object)
            || ["block", "state", "item"]
                .iter()
                .any(|k| conditions.contains_key(*k)));
        if legacy {
            let mut list = Vec::new();
            if let Some(block) = conditions.remove("block") {
                let mut c = json!({"condition": "minecraft:block_state_property", "block": block});
                if let Some(state) = conditions.remove("state") {
                    c["properties"] = state;
                }
                list.push(c);
            }
            conditions.remove("state");
            if let Some(item) = conditions.remove("item") {
                list.push(json!({"condition": "minecraft:match_tool", "predicate": item}));
            }
            match conditions.remove("location") {
                Some(Value::Array(l)) => list.extend(l),
                Some(location) if location.is_object() => list
                    .push(json!({"condition": "minecraft:location_check", "predicate": location})),
                _ => {}
            }
            conditions.insert("location".into(), Value::Array(list));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_predicates_become_condition_lists() {
        let mut a = json!({"criteria": {
            "k": {"trigger": "minecraft:player_killed_entity", "conditions": {
                "player": {"location": {"biome": "m:b"}}, "entity": {"type": "m:a"},
                "killing_blow": {"tags": []}}},
            "v": {"trigger": "minecraft:channeled_lightning", "conditions": {
                "victims": [{"type": "m:v"}, [{"condition": "m:c"}]]}},
            "now": {"trigger": "minecraft:tame_animal", "conditions": {"entity": [{"condition": "m:c"}]}}}});
        upgrade_advancement(&mut a);
        let k = &a["criteria"]["k"]["conditions"];
        assert_eq!(
            k["player"][0]["predicate"],
            json!({"location": {"biome": "m:b"}})
        );
        assert_eq!(k["entity"][0]["condition"], "minecraft:entity_properties");
        assert_eq!(k["killing_blow"], json!({"tags": []}));
        let v = &a["criteria"]["v"]["conditions"]["victims"];
        assert_eq!(v[0][0]["predicate"], json!({"type": "m:v"}));
        assert_eq!(v[1], json!([{"condition": "m:c"}]));
        assert_eq!(
            a["criteria"]["now"]["conditions"]["entity"],
            json!([{"condition": "m:c"}])
        );
    }

    #[test]
    fn block_triggers_take_a_location_list() {
        let mut a = json!({"criteria": {
            "p": {"trigger": "minecraft:placed_block", "conditions": {"block": "m:b", "state": {"age": "2"},
                "item": {"items": ["m:i"]}, "location": {"biome": "m:x"}}},
            "u": {"trigger": "minecraft:item_used_on_block", "conditions": {"location": [{"condition": "m:c"}]}}}});
        upgrade_advancement(&mut a);
        assert_eq!(
            a["criteria"]["p"]["conditions"],
            json!({"location": [
            {"condition": "minecraft:block_state_property", "block": "m:b", "properties": {"age": "2"}},
            {"condition": "minecraft:match_tool", "predicate": {"items": ["m:i"]}},
            {"condition": "minecraft:location_check", "predicate": {"biome": "m:x"}}]})
        );
        assert_eq!(
            a["criteria"]["u"]["conditions"],
            json!({"location": [{"condition": "m:c"}]})
        );
    }
}
