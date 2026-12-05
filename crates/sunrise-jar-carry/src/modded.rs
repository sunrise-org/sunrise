//! What 26.3 would refuse in loot tables, item modifiers and predicates: a loot function, condition or entry
//! of a type a mod registers. Like a recipe of such a type, it is left out with a note, and a port that
//! registers the type carries it back. A condition is never dropped alone: that would widen what it guards,
//! so the entry, pool or function it guards goes with it.
use serde_json::Value;

fn modded(v: &Value) -> Option<&str> {
    v["type"]
        .as_str()
        .filter(|t| !t.starts_with("minecraft:") && t.contains(':'))
}

/// A condition that names, or nests, a type a mod registers. A reference to a predicate file is a string.
fn bad_condition(c: &Value) -> Option<String> {
    if let Some(t) = modded(c) {
        return Some(t.to_owned());
    }
    if let Some(term) = c.get("term") {
        return bad_condition(term);
    }
    c["terms"]
        .as_array()
        .and_then(|l| l.iter().find_map(bad_condition))
}

/// Drops the entries of `list` that `bad` rejects, noting each.
fn retain(
    list: &mut Vec<Value>,
    what: &str,
    notes: &mut Vec<String>,
    bad: impl Fn(&Value) -> Option<String>,
) {
    list.retain(|x| match bad(x) {
        Some(why) => {
            notes.push(format!("{what} dropped: {why}"));
            false
        }
        None => true,
    });
}

/// `v`'s own `condition` or a function of a type no mod-less game has.
fn function_bad(f: &Value) -> Option<String> {
    if let Some(t) = modded(f) {
        return Some(format!("function {t} is a mod's"));
    }
    f.get("condition")
        .and_then(bad_condition)
        .map(|t| format!("function guarded by condition {t}, a mod's"))
}

fn modifier(v: &mut Value, notes: &mut Vec<String>) {
    if let Some(Value::Array(list)) = v.get_mut("modifier") {
        retain(list, "loot function", notes, function_bad);
    }
}

fn entry_bad(e: &Value) -> Option<String> {
    if let Some(t) = modded(e) {
        return Some(format!("entry of type {t}, a mod's"));
    }
    e.get("condition")
        .and_then(bad_condition)
        .map(|t| format!("entry guarded by condition {t}, a mod's"))
}

fn entries(list: &mut Vec<Value>, notes: &mut Vec<String>) {
    retain(list, "loot entry", notes, entry_bad);
    for e in list {
        modifier(e, notes);
        if let Some(Value::Array(children)) = e.get_mut("children") {
            entries(children, notes);
        }
    }
}

/// A loot table in 26.3's shape.
pub fn loot_table(v: &mut Value, notes: &mut Vec<String>) {
    modifier(v, notes);
    let Some(Value::Array(pools)) = v.get_mut("pools") else {
        return;
    };
    retain(pools, "loot pool", notes, |p| {
        p.get("condition")
            .and_then(bad_condition)
            .map(|t| format!("pool guarded by condition {t}, a mod's"))
    });
    for p in pools {
        modifier(p, notes);
        if let Some(Value::Array(list)) = p.get_mut("entries") {
            entries(list, notes);
        }
    }
}

/// An item modifier file (a function, or a list of them) in 26.3's shape; `Err` when nothing of it is left to load.
pub fn item_modifier(v: &mut Value, notes: &mut Vec<String>) -> Result<(), String> {
    match v {
        Value::Array(list) => retain(list, "item modifier function", notes, function_bad),
        one => {
            if let Some(why) = function_bad(one) {
                return Err(why);
            }
        }
    }
    Ok(())
}

/// A predicate file in 26.3's shape; `Err` when it names a mod's condition.
pub fn predicate(v: &Value) -> Result<(), String> {
    let bad = match v {
        Value::Array(list) => list.iter().find_map(bad_condition),
        one => bad_condition(one),
    };
    bad.map_or(Ok(()), |t| Err(format!("condition {t} is a mod's")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mod_types_are_dropped_with_what_they_guard() {
        let mut t = json!({"type": "minecraft:chest", "modifier": [{"type": "m:f"}],
            "pools": [
              {"condition": {"type": "m:c"}, "entries": [{"type": "minecraft:item", "name": "a"}]},
              {"entries": [
                {"type": "m:entry"},
                {"type": "minecraft:item", "name": "b", "condition": {"type": "minecraft:inverted", "term": {"type": "m:c"}}},
                {"type": "minecraft:item", "name": "c", "modifier": [
                  {"type": "minecraft:set_count", "count": 1},
                  {"type": "m:randomize"},
                  {"type": "minecraft:set_count", "count": 2, "condition": {"type": "m:c"}}]},
                {"type": "minecraft:alternatives", "children": [{"type": "m:entry"}, {"type": "minecraft:item", "name": "d"}]}]}]});
        let mut notes = Vec::new();
        loot_table(&mut t, &mut notes);
        assert_eq!(
            t,
            json!({"type": "minecraft:chest", "modifier": [], "pools": [
              {"entries": [
                {"type": "minecraft:item", "name": "c", "modifier": [{"type": "minecraft:set_count", "count": 1}]},
                {"type": "minecraft:alternatives", "children": [{"type": "minecraft:item", "name": "d"}]}]}]})
        );
        assert_eq!(notes.len(), 7);
    }

    #[test]
    fn modifier_and_predicate_files() {
        let mut notes = Vec::new();
        let mut list = json!([{"type": "m:f"}, {"type": "minecraft:set_count", "count": 1}]);
        assert!(item_modifier(&mut list, &mut notes).is_ok());
        assert_eq!(list, json!([{"type": "minecraft:set_count", "count": 1}]));
        assert!(item_modifier(&mut json!({"type": "m:f"}), &mut notes).is_err());
        assert!(predicate(&json!({"type": "m:c"})).is_err());
        assert!(predicate(&json!({"type": "minecraft:random_chance", "chance": 0.5})).is_ok());
    }
}
