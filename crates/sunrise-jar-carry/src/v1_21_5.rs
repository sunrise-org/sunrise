//! Minecraft 1.21.5: advancement criteria, loot tables and entity predicates took their 26.x shapes.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 5);

/// A tree's ground in 26.3's shape, in place wherever a tree configuration holds the `dirt_provider` and
/// `force_dirt` of 1.21.1 (and an `alter_ground` of podzol is the `podzol_beneath_tree` provider): dirt, not forced, is the `soil_beneath_tree` provider (vanilla's own trees
/// are written that way); a provider that is always placed is `below_trunk_provider` itself. Any other
/// combination has no form in 26.3.
pub fn tree_ground(v: &mut Value) -> Result<(), String> {
    match v {
        Value::Array(a) => a.iter_mut().try_for_each(tree_ground)?,
        Value::Object(o) => {
            if o.contains_key("dirt_provider") && o.contains_key("force_dirt") {
                let provider = o.remove("dirt_provider").unwrap_or_default();
                let forced = o.remove("force_dirt").and_then(|f| f.as_bool());
                let dirt = provider["state"]["Name"].as_str() == Some("minecraft:dirt")
                    && provider["state"].get("Properties").is_none();
                let below = match (forced, dirt) {
                    (Some(false), true) => json!("minecraft:soil_beneath_tree"),
                    (Some(true), _) => provider,
                    _ => return Err("a tree ground with no 26.3 form".into()),
                };
                o.entry("below_trunk_provider").or_insert(below);
            }
            // vanilla's own `alter_ground` of podzol is the `podzol_beneath_tree` provider
            let alter = o
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.ends_with("alter_ground"));
            if alter && o["provider"]["state"]["Name"] == "minecraft:podzol" {
                o.insert("provider".into(), json!("minecraft:podzol_beneath_tree"));
            }
            o.values_mut().try_for_each(tree_ground)?;
        }
        _ => {}
    }
    Ok(())
}

/// A feature's `state_provider` that holds a rule list (`fallback` and `rules`, with no `type`, as a disk
/// of 1.21.1 writes it) as 26.3's `rule_based` provider; with no rules it is its `fallback`, as
/// vanilla's own disks are written. In place.
pub fn rule_based_provider(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(rule_based_provider),
        Value::Object(o) => {
            if let Some(Value::Object(p)) = o.get_mut("state_provider")
                && !p.contains_key("type")
                && p.contains_key("fallback")
                && let Some(rules) = p.get("rules").and_then(Value::as_array)
            {
                if rules.is_empty() {
                    let fallback = p.remove("fallback").unwrap_or_default();
                    o.insert("state_provider".into(), fallback);
                } else {
                    p.insert("type".into(), json!("minecraft:rule_based"));
                }
            }
            o.values_mut().for_each(rule_based_provider);
        }
        _ => {}
    }
}

/// A 1.21.1 advancement in 26.3's shape, in place: an `enter_block`
/// criterion names its block as `blocks`, which 26.3 reads as a block list.
/// 26.3 skips the old `block` field, so the criterion matched any block the
/// player entered (Regions Unexplored's "Downer" on the first dive).
pub fn upgrade_advancement(v: &mut Value) -> bool {
    let mut changed = false;
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let trigger = c.get("trigger").and_then(Value::as_str);
        if !matches!(trigger, Some("minecraft:enter_block" | "enter_block")) {
            continue;
        }
        if let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut)
            && !conditions.contains_key("blocks")
            && let Some(block) = conditions.remove("block")
        {
            conditions.insert("blocks".into(), block);
            changed = true;
        }
    }
    changed | upgrade_trigger_predicates(v)
}

/// The condition fields of a trigger that name a loot predicate: 1.21.1 writes each as a list of
/// conditions, 26.3 as one condition.
const CONTEXT_KEYS: [&str; 12] = [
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
    "location",
];

/// One condition for a list of them: the only one, else `all_of`; each in 26.3's shape.
fn one_condition(mut list: Vec<Value>) -> Value {
    list.iter_mut().for_each(upgrade_condition);
    match <[Value; 1]>::try_from(list) {
        Ok([c]) => c,
        Err(list) => json!({"type": "minecraft:all_of", "terms": list}),
    }
}

/// An advancement's trigger conditions in 26.3's shape, in place: the loot predicates a trigger names
/// are one condition ([`CONTEXT_KEYS`]; a trigger's `victims` list holds one each), and the entities in
/// damage predicates are entity predicates in 26.3's keys. Whether anything changed.
fn upgrade_trigger_predicates(v: &mut Value) -> bool {
    let before = v.clone();
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut) else {
            continue;
        };
        for key in CONTEXT_KEYS {
            if let Some(slot) = conditions.get_mut(key)
                && slot.is_array()
                && let Value::Array(list) = slot.take()
            {
                *slot = one_condition(list);
            }
        }
        if let Some(Value::Array(victims)) = conditions.get_mut("victims") {
            for victim in victims {
                match victim.take() {
                    Value::Array(list) => *victim = one_condition(list),
                    mut single => {
                        upgrade_condition(&mut single);
                        *victim = single;
                    }
                }
            }
        }
        // `killing_blow` and `damage` are damage predicates, whose `type` holds the entities.
        for key in ["killing_blow", "damage"] {
            if let Some(p) = conditions.get_mut(key) {
                damage_predicate(p);
                if let Some(t) = p.get_mut("type") {
                    damage_predicate(t);
                }
            }
        }
    }
    *v != before
}

/// A damage source predicate in 26.3's shape, in place: `direct_entity` and `source_entity` are entity
/// predicates, and a damage type tag is named with its `#`.
fn damage_predicate(p: &mut Value) {
    for key in ["direct_entity", "source_entity"] {
        if let Some(e) = p.get_mut(key) {
            upgrade_entity_predicate(e);
        }
    }
    for tag in p
        .get_mut("tags")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(Value::String(id)) = tag.get_mut("id")
            && !id.starts_with('#')
        {
            id.insert(0, '#');
        }
    }
}

/// An item modifier file (a function, or a list of them) in 26.3's shape, in place.
pub fn upgrade_item_modifier(v: &mut Value) {
    let functions = match v {
        Value::Array(list) => list.iter_mut().collect::<Vec<_>>(),
        one => vec![one],
    };
    for f in functions {
        rename_kind(f, "function");
        type_function_numbers(f);
        upgrade_loot(f);
    }
}

/// A predicate file (a loot condition, or a list of them) in 26.3's shape, in place.
pub fn upgrade_predicate(v: &mut Value) {
    match v.take() {
        Value::Array(list) => *v = one_condition(list),
        mut one => {
            upgrade_condition(&mut one);
            *v = one;
        }
    }
}

/// 1.21.1's `minecraft:potion_contents` item predicate, a potion or a list of them, is 26.3's
/// `{"potions": ...}`, in place anywhere in `v`.
pub fn potion_predicates(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(potion_predicates),
        Value::Object(o) => {
            if let Some(Value::Object(p)) = o.get_mut("predicates")
                && let Some(potions) = p.get_mut("minecraft:potion_contents")
                && matches!(potions, Value::String(_) | Value::Array(_))
            {
                *potions = json!({"potions": potions.take()});
            }
            o.values_mut().for_each(potion_predicates);
        }
        _ => {}
    }
}

/// A `smithing_trim` recipe names its trim pattern in 26.3 (`pattern`); 1.21.4 and before took it from
/// the template item, `<namespace>:<pattern>_armor_trim_smithing_template`, in place. `false` when the
/// template names no pattern that way.
pub fn smithing_trim_pattern(recipe: &mut Value) -> bool {
    let kind = recipe["type"].as_str().unwrap_or("");
    if kind.strip_prefix("minecraft:").unwrap_or(kind) != "smithing_trim"
        || recipe.get("pattern").is_some()
    {
        return true;
    }
    let pattern = recipe["template"].as_str().and_then(|t| {
        let (ns, name) = t.split_once(':').unwrap_or(("minecraft", t));
        let pattern = name.strip_suffix("_armor_trim_smithing_template")?;
        Some(format!("{ns}:{pattern}"))
    });
    match pattern {
        Some(p) => {
            recipe["pattern"] = json!(p);
            true
        }
        None => false,
    }
}

/// A 1.21.1 loot table in 26.3's shape, in place: `conditions` lists become
/// one `condition` (`all_of` for several), `functions` become `modifier`,
/// and conditions and functions name their kind in `type`. A tool match on
/// silk touch alone, or on shears alone, becomes 26.3's
/// `minecraft:tool/can_silk_touch` or `minecraft:tool/can_shear`. Number
/// providers written as a bare `{min, max}` get their `type`
/// ([`type_number`]).
pub fn upgrade_loot(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(upgrade_loot),
        Value::Object(o) => {
            if let Some(Value::Array(pools)) = o.get_mut("pools") {
                for pool in pools {
                    for key in ["rolls", "bonus_rolls"] {
                        if let Some(n) = pool.get_mut(key) {
                            type_number(n);
                        }
                    }
                }
            }
            if let Some(Value::Array(mut list)) = o.remove("conditions") {
                list.iter_mut().for_each(upgrade_condition);
                let one = match <[Value; 1]>::try_from(list) {
                    Ok([c]) => c,
                    Err(list) => json!({"type": "minecraft:all_of", "terms": list}),
                };
                o.insert("condition".to_owned(), one);
            }
            if let Some(Value::Array(mut list)) = o.remove("functions") {
                for f in &mut list {
                    rename_kind(f, "function");
                    type_function_numbers(f);
                    upgrade_loot(f);
                }
                o.insert("modifier".to_owned(), Value::Array(list));
            }
            for (k, x) in o.iter_mut() {
                if k != "condition" && k != "modifier" {
                    upgrade_loot(x);
                }
            }
        }
        _ => {}
    }
}

/// A number provider in 26.3's shape, in place. 1.21.1 read a `{min, max}`
/// with no `type` as a uniform one (NumberProviders.CODEC's fallback to
/// UniformGenerator); 26.3 dispatches on `type` alone and refuses the table.
/// Bounds nested in a uniform or binomial one get theirs too.
fn type_number(v: &mut Value) {
    let Some(o) = v.as_object_mut() else {
        return;
    };
    if !o.contains_key("type") && o.contains_key("min") && o.contains_key("max") {
        o.insert("type".to_owned(), json!("minecraft:uniform"));
    }
    let kind = o.get("type").and_then(Value::as_str).unwrap_or_default();
    let bounds: &[&str] = match kind.strip_prefix("minecraft:").unwrap_or(kind) {
        "uniform" => &["min", "max"],
        "binomial" => &["n", "p"],
        _ => &[],
    };
    for key in bounds {
        if let Some(b) = o.get_mut(*key) {
            type_number(b);
        }
    }
}

/// The number providers of one loot function ([`type_number`]): the fields
/// its 1.21.1 codec reads with NumberProviders.CODEC. Range bounds such as
/// `limit_count`'s are providers too, the range itself is not.
fn type_function_numbers(f: &mut Value) {
    let kind = f["type"].as_str().unwrap_or_default().to_owned();
    let Some(f) = f.as_object_mut() else {
        return;
    };
    let mut each = |list: &str, key: &str| {
        for x in f
            .get_mut(list)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(n) = x.get_mut(key) {
                type_number(n);
            }
        }
    };
    match kind.strip_prefix("minecraft:").unwrap_or(&kind) {
        "set_stew_effect" => each("effects", "duration"),
        "set_attributes" => each("modifiers", "amount"),
        "set_enchantments" => {
            for level in f
                .get_mut("enchantments")
                .and_then(Value::as_object_mut)
                .into_iter()
                .flatten()
            {
                type_number(level.1);
            }
        }
        "limit_count" => {
            if let Some(limit) = f.get_mut("limit") {
                for key in ["min", "max"] {
                    if let Some(n) = limit.get_mut(key) {
                        type_number(n);
                    }
                }
            }
        }
        k => {
            let key = match k {
                "set_count" | "enchanted_count_increase" => "count",
                "set_damage" => "damage",
                "enchant_with_levels" => "levels",
                "set_ominous_bottle_amplifier" => "amplifier",
                _ => return,
            };
            if let Some(n) = f.get_mut(key) {
                type_number(n);
            }
        }
    }
}

/// `{"<key>": kind, ...}` as `{"type": kind, ...}`.
fn rename_kind(v: &mut Value, key: &str) {
    if let Some(o) = v.as_object_mut()
        && !o.contains_key("type")
        && let Some(kind) = o.remove(key)
    {
        o.insert("type".to_owned(), kind);
    }
}

/// One 1.21.1 loot condition in 26.3's shape.
fn upgrade_condition(c: &mut Value) {
    rename_kind(c, "condition");
    if let Some(term) = c.get_mut("term") {
        upgrade_condition(term);
    }
    if let Some(Value::Array(terms)) = c.get_mut("terms") {
        terms.iter_mut().for_each(upgrade_condition);
    }
    let kind = c["type"]
        .as_str()
        .map(|k| k.strip_prefix("minecraft:").unwrap_or(k).to_owned());
    match kind.as_deref() {
        // 26.3's `match_block` matches a block predicate: `blocks` and the `state` it must be in.
        Some("block_state_property") => {
            if let Some(o) = c.as_object_mut() {
                o.insert("type".into(), json!("minecraft:match_block"));
                if let Some(b) = o.remove("block") {
                    o.insert("blocks".into(), b);
                }
                if let Some(mut p) = o.remove("properties") {
                    // Java's reader took `true` and `3` where 26.3 wants the string.
                    for v in p.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                        if v.is_boolean() || v.is_number() {
                            *v = json!(v.to_string());
                        }
                    }
                    o.insert("state".into(), p);
                }
            }
        }
        Some("alternative") => c["type"] = json!("minecraft:any_of"),
        // A reference to a predicate file is that file's id.
        Some("reference") => {
            if let Some(name) = c["name"].as_str().map(str::to_owned) {
                *c = json!(name);
                return;
            }
        }
        Some("value_check") => {
            c["type"] = json!("minecraft:int_value_check");
            if let Some(o) = c.as_object_mut()
                && let Some(r) = o.remove("range")
            {
                o.insert("test".into(), r);
            }
        }
        _ => {}
    }
    if c["type"] == "minecraft:match_tool"
        && let Some(named) = named_tool_condition(&c["predicate"])
    {
        *c = json!(named);
    }
    match c["type"].as_str() {
        Some("minecraft:entity_properties") => {
            if let Some(p) = c.get_mut("predicate") {
                upgrade_entity_predicate(p);
            }
        }
        Some("minecraft:damage_source_properties") => {
            if let Some(p) = c.get_mut("predicate") {
                damage_predicate(p);
            }
        }
        _ => {}
    }
}

/// The fields of a 1.21 entity predicate that are, in 26.3, sub-predicates
/// keyed by their registry name (`minecraft:<field>`), as 26.3's own data
/// writes them (`"minecraft:flags": {"is_on_fire": true}`).
const ENTITY_FIELDS: [&str; 15] = [
    "distance",
    "movement",
    "location",
    "stepping_on",
    "movement_affected_by",
    "effects",
    "nbt",
    "flags",
    "equipment",
    "periodic_tick",
    "team",
    "slots",
    "components",
    "predicates",
    "type_specific",
];

/// Entity predicates nested in an entity predicate (1.21 field names).
const ENTITY_NESTED: [&str; 3] = ["vehicle", "passenger", "targeted_entity"];

/// Kinds of 1.21's `type_specific` whose `variant` 26.3 matches as a component
/// (`"minecraft:components": {"minecraft:cat/variant": ...}`).
const VARIANT_KINDS: [&str; 14] = [
    "axolotl",
    "cat",
    "chicken",
    "cow",
    "fox",
    "frog",
    "horse",
    "llama",
    "mooshroom",
    "painting",
    "parrot",
    "pig",
    "rabbit",
    "wolf",
];

/// A 1.21 entity predicate in 26.3's shape, in place: `type` is
/// `minecraft:entity_type`, every other field `minecraft:<field>`, `vehicle`,
/// `passenger` and `targeted_entity` recursively; `type_specific {"type": k,
/// ...}` is `minecraft:type_specific/<k>` (`slime` is `cube_mob`), a variant
/// kind's `variant` and a sheep's `color` go to `minecraft:components`. The
/// game's loot code reads only these keys, so an old-shaped predicate never
/// matched. A predicate already in 26.3's shape stays as it is.
fn upgrade_entity_predicate(p: &mut Value) {
    let Some(o) = p.as_object_mut() else {
        return;
    };
    let key = |f: &str| format!("minecraft:{f}");
    if let Some(t) = o.remove("type") {
        o.insert(key("entity_type"), t);
    }
    for f in ENTITY_NESTED {
        if let Some(mut inner) = o.remove(f) {
            upgrade_entity_predicate(&mut inner);
            o.insert(key(f), inner);
        }
    }
    for f in ENTITY_FIELDS {
        if let Some(v) = o.remove(f) {
            o.insert(key(f), v);
        }
    }
    let Some(Value::Object(mut ts)) = o.remove("minecraft:type_specific") else {
        return;
    };
    let kind = ts.remove("type");
    let kind = kind.as_ref().and_then(Value::as_str).unwrap_or("any");
    let kind = match kind.trim_start_matches("minecraft:") {
        "slime" => "cube_mob",
        k => k,
    };
    let component = match kind {
        k if VARIANT_KINDS.contains(&k) => {
            ts.remove("variant").map(|v| (format!("{k}/variant"), v))
        }
        "sheep" => ts.remove("color").map(|v| ("sheep/color".to_owned(), v)),
        _ => None,
    };
    if let Some((name, v)) = component {
        let components = o.entry(key("components")).or_insert_with(|| json!({}));
        if let Some(c) = components.as_object_mut() {
            c.insert(key(&name), v);
        }
    }
    // A player's `looking_at`, a lightning bolt's `entity_struck`.
    for f in ["looking_at", "entity_struck"] {
        if let Some(v) = ts.get_mut(f) {
            upgrade_entity_predicate(v);
        }
    }
    // A variant kind with nothing else to match is the component alone.
    if !ts.is_empty() || !(kind == "any" || VARIANT_KINDS.contains(&kind)) {
        o.insert(key(&format!("type_specific/{kind}")), Value::Object(ts));
    }
}

/// 26.3's named tool conditions for the 1.21.1 predicates they replace.
fn named_tool_condition(predicate: &Value) -> Option<&'static str> {
    let keys: Vec<&str> = predicate.as_object()?.keys().map(String::as_str).collect();
    match keys.as_slice() {
        ["predicates"] => {
            let list = predicate["predicates"]["minecraft:enchantments"].as_array()?;
            let [e] = list.as_slice() else {
                return None;
            };
            let silk = e["enchantments"] == "minecraft:silk_touch"
                && e["levels"]["min"].as_u64().unwrap_or(1) <= 1
                && e["levels"].get("max").is_none()
                && predicate["predicates"].as_object()?.len() == 1;
            silk.then_some("minecraft:tool/can_silk_touch")
        }
        ["items"] => {
            let items = &predicate["items"];
            let shears = items == "minecraft:shears" || *items == json!(["minecraft:shears"]);
            shears.then_some("minecraft:tool/can_shear")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rule_list_provider_is_rule_based() {
        let mut v =
            json!({"config": {"state_provider": {"fallback": {"Name": "m:a"}, "rules": []}}});
        super::rule_based_provider(&mut v);
        assert_eq!(v["config"]["state_provider"], json!({"Name": "m:a"}));
        let mut v =
            json!({"state_provider": {"fallback": {"Name": "m:a"}, "rules": [{"then": 1}]}});
        super::rule_based_provider(&mut v);
        assert_eq!(v["state_provider"]["type"], "minecraft:rule_based");
    }

    #[test]
    fn a_tree_ground_takes_26_3s_provider() {
        let dirt =
            json!({"type": "minecraft:simple_state_provider", "state": {"Name": "minecraft:dirt"}});
        let mut v = json!({"type": "minecraft:tree", "config": {"dirt_provider": dirt, "force_dirt": false}});
        super::tree_ground(&mut v).unwrap();
        assert_eq!(
            v["config"],
            json!({"below_trunk_provider": "minecraft:soil_beneath_tree"})
        );
        let rooted = json!({"type": "minecraft:simple_state_provider", "state": {"Name": "minecraft:rooted_dirt"}});
        let mut v = json!({"config": {"dirt_provider": rooted.clone(), "force_dirt": true}});
        super::tree_ground(&mut v).unwrap();
        assert_eq!(v["config"]["below_trunk_provider"], rooted);
        let mut v = json!({"config": {"dirt_provider": rooted, "force_dirt": false}});
        assert!(super::tree_ground(&mut v).is_err());
        let podzol = json!({"type": "minecraft:simple_state_provider", "state": {"Name": "minecraft:podzol"}});
        let mut v = json!({"decorators": [{"type": "minecraft:alter_ground", "provider": podzol}]});
        super::tree_ground(&mut v).unwrap();
        assert_eq!(
            v["decorators"][0]["provider"],
            "minecraft:podzol_beneath_tree"
        );
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn enter_block_criteria_name_their_blocks() {
        let mut a = json!({"criteria": {
            "dive": {"trigger": "minecraft:enter_block",
                "conditions": {"block": "m:giant_lily_pad"}},
            "swim": {"trigger": "minecraft:enter_block",
                "conditions": {"blocks": ["minecraft:water"]}},
            "has": {"trigger": "minecraft:recipe_unlocked",
                "conditions": {"recipe": "m:boat"}}}});
        assert!(upgrade_advancement(&mut a));
        assert_eq!(
            a["criteria"]["dive"]["conditions"],
            json!({"blocks": "m:giant_lily_pad"})
        );
        assert_eq!(
            a["criteria"]["swim"]["conditions"],
            json!({"blocks": ["minecraft:water"]})
        );
        assert_eq!(
            a["criteria"]["has"]["conditions"],
            json!({"recipe": "m:boat"})
        );
        // Already 26.3's: unchanged.
        assert!(!upgrade_advancement(&mut a));
        assert!(!upgrade_advancement(&mut json!({"parent": "m:root"})));
    }

    #[test]
    fn upgrades_loot_tables() {
        let mut slab = json!({"type": "minecraft:block", "pools": [{"rolls": 1.0, "entries": [{
            "type": "minecraft:item", "name": "m:slab",
            "functions": [{"function": "minecraft:set_count", "count": 2.0, "add": false,
                "conditions": [{"condition": "minecraft:block_state_property", "block": "m:slab",
                    "properties": {"type": "double"}}]},
                {"function": "minecraft:explosion_decay"}]}]}]});
        upgrade_loot(&mut slab);
        assert_eq!(
            slab["pools"][0]["entries"][0]["modifier"][0],
            json!({"type": "minecraft:set_count", "count": 2.0, "add": false,
                "condition": {"type": "minecraft:match_block", "blocks": "m:slab",
                    "state": {"type": "double"}}})
        );
        let mut kinds = json!([{"condition": "minecraft:alternative", "terms": []},
            {"condition": "minecraft:reference", "name": "m:p"},
            {"condition": "minecraft:value_check", "value": 3, "range": {"min": 1}}]);
        upgrade_predicate(&mut kinds);
        assert_eq!(
            kinds,
            json!({"type": "minecraft:all_of", "terms": [{"type": "minecraft:any_of", "terms": []},
            "m:p", {"type": "minecraft:int_value_check", "value": 3, "test": {"min": 1}}]})
        );
        let silk = json!({"condition": "minecraft:match_tool", "predicate": {"predicates": {
            "minecraft:enchantments": [{"enchantments": "minecraft:silk_touch", "levels": {"min": 1}}]}}});
        let shears = json!({"condition": "minecraft:match_tool", "predicate": {"items": "minecraft:shears"}});
        let mut glass = json!({"pools": [{"conditions": [silk.clone()], "entries": []},
            {"conditions": [{"condition": "minecraft:any_of", "terms": [silk, shears]},
                {"condition": "minecraft:survives_explosion"}], "entries": []}]});
        upgrade_loot(&mut glass);
        assert_eq!(
            glass["pools"][0]["condition"],
            "minecraft:tool/can_silk_touch"
        );
        assert_eq!(
            glass["pools"][1]["condition"],
            json!({"type": "minecraft:all_of", "terms": [
                {"type": "minecraft:any_of", "terms": ["minecraft:tool/can_silk_touch", "minecraft:tool/can_shear"]},
                {"type": "minecraft:survives_explosion"}]})
        );
        // A loot table already in 26.3's shape stays as it is.
        let mut new = glass.clone();
        upgrade_loot(&mut new);
        assert_eq!(new, glass);
    }

    /// Entity predicates in 26.3's keys, as its own tables write them; the
    /// 1.21 shape never matched in the game's loot code.
    #[test]
    fn entity_predicates_get_26_3_keys() {
        let mut t = json!({"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "m:hide",
        "functions": [{"function": "minecraft:furnace_smelt", "conditions": [{
            "condition": "minecraft:entity_properties", "entity": "this",
            "predicate": {"flags": {"is_on_fire": true}}}]}],
        "conditions": [
            {"condition": "minecraft:entity_properties", "entity": "this",
                "predicate": {"type": "minecraft:cow", "vehicle": {"type": "#minecraft:boats"},
                    "type_specific": {"type": "minecraft:frog", "variant": "minecraft:warm"}}},
            {"condition": "minecraft:damage_source_properties", "predicate": {
                "source_entity": {"type": "minecraft:player", "equipment": {"mainhand": {"items": "minecraft:shears"}}},
                "is_direct": true}},
            {"condition": "minecraft:entity_properties", "entity": "attacker",
                "predicate": {"type_specific": {"type": "minecraft:slime", "size": {"min": 2}}}},
            {"condition": "minecraft:entity_properties", "entity": "this",
                "predicate": {"type_specific": {"type": "sheep", "sheared": false, "color": "black"}}}
        ]}]}]});
        upgrade_loot(&mut t);
        let e = &t["pools"][0]["entries"][0];
        assert_eq!(
            e["modifier"][0]["condition"]["predicate"],
            json!({"minecraft:flags": {"is_on_fire": true}})
        );
        let c = &e["condition"]["terms"];
        assert_eq!(
            c[0]["predicate"],
            json!({"minecraft:entity_type": "minecraft:cow",
                "minecraft:vehicle": {"minecraft:entity_type": "#minecraft:boats"},
                "minecraft:components": {"minecraft:frog/variant": "minecraft:warm"}})
        );
        assert_eq!(
            c[1]["predicate"],
            json!({"source_entity": {"minecraft:entity_type": "minecraft:player",
                "minecraft:equipment": {"mainhand": {"items": "minecraft:shears"}}}, "is_direct": true})
        );
        assert_eq!(
            c[2]["predicate"],
            json!({"minecraft:type_specific/cube_mob": {"size": {"min": 2}}})
        );
        assert_eq!(
            c[3]["predicate"],
            json!({"minecraft:type_specific/sheep": {"sheared": false},
                "minecraft:components": {"minecraft:sheep/color": "black"}})
        );
        // Already 26.3's shape: unchanged.
        let again = t.clone();
        upgrade_loot(&mut t);
        assert_eq!(t, again);
    }

    #[test]
    fn types_bare_number_ranges() {
        // When Dungeons Arise's and Structory's chests: rolls and counts as
        // bare ranges, nested in each other or in a binomial.
        let mut chest = json!({"pools": [{"rolls": {"min": 1, "max": 2}, "bonus_rolls": 0,
            "entries": [{"type": "minecraft:item", "name": "minecraft:cod", "functions": [
                {"function": "minecraft:set_count", "count": {"min": 3, "max": {"min": 5, "max": 7}}},
                {"function": "minecraft:enchant_with_levels", "levels": {"type": "minecraft:binomial",
                    "n": {"min": 1, "max": 3}, "p": 0.5}},
                {"function": "minecraft:limit_count", "limit": {"min": {"min": 0, "max": 1}, "max": 4}},
                {"function": "minecraft:set_count", "count": 2,
                    "conditions": [{"condition": "minecraft:match_tool",
                        "predicate": {"count": {"min": 1, "max": 3}}}]}]}]}]});
        upgrade_loot(&mut chest);
        let uniform =
            |min: Value, max: Value| json!({"type": "minecraft:uniform", "min": min, "max": max});
        let pool = &chest["pools"][0];
        assert_eq!(pool["rolls"], uniform(json!(1), json!(2)));
        assert_eq!(pool["bonus_rolls"], 0);
        let modifiers = &pool["entries"][0]["modifier"];
        assert_eq!(
            modifiers[0]["count"],
            uniform(json!(3), uniform(json!(5), json!(7)))
        );
        assert_eq!(modifiers[1]["levels"]["n"], uniform(json!(1), json!(3)));
        // A range stays a range; its bounds are providers.
        assert_eq!(
            modifiers[2]["limit"],
            json!({"min": uniform(json!(0), json!(1)), "max": 4})
        );
        // An item predicate's count is a range too.
        assert_eq!(
            modifiers[3]["condition"]["predicate"]["count"],
            json!({"min": 1, "max": 3})
        );
        // Already typed, it stays as it is.
        let mut again = chest.clone();
        upgrade_loot(&mut again);
        assert_eq!(again, chest);
    }

    #[test]
    fn trigger_predicates_are_single_conditions() {
        let mut a = json!({"criteria": {"c": {"trigger": "minecraft:player_killed_entity", "conditions": {
            "player": [{"condition": "minecraft:entity_properties", "entity": "this",
                "predicate": {"equipment": {"feet": {"items": "m:boots"}}}}],
            "entity": [{"condition": "minecraft:inverted", "term": {"condition": "minecraft:entity_properties",
                "entity": "this", "predicate": {"type": "m:a"}}}, {"condition": "minecraft:alternative", "terms": []}],
            "victims": [[{"condition": "minecraft:entity_properties", "entity": "this", "predicate": {"type": "m:b"}}]],
            "killing_blow": {"direct_entity": {"type": "m:fireball"}, "tags": []}}}}});
        assert!(upgrade_advancement(&mut a));
        let c = &a["criteria"]["c"]["conditions"];
        assert_eq!(
            c["player"],
            json!({"type": "minecraft:entity_properties", "entity": "this",
            "predicate": {"minecraft:equipment": {"feet": {"items": "m:boots"}}}})
        );
        assert_eq!(c["entity"]["type"], "minecraft:all_of");
        assert_eq!(c["entity"]["terms"][0]["type"], "minecraft:inverted");
        assert_eq!(
            c["victims"][0]["predicate"],
            json!({"minecraft:entity_type": "m:b"})
        );
        assert_eq!(
            c["killing_blow"]["direct_entity"],
            json!({"minecraft:entity_type": "m:fireball"})
        );
        // Already one condition: unchanged.
        let mut now = json!({"criteria": {"c": {"trigger": "t", "conditions": {"player": {"type": "minecraft:entity_properties"}}}}});
        let same = now.clone();
        assert!(!upgrade_advancement(&mut now));
        assert_eq!(now, same);
    }

    #[test]
    fn item_modifier_and_predicate_files_convert() {
        let mut m = json!([{"function": "minecraft:set_count", "count": {"min": 1, "max": 2},
            "conditions": [{"condition": "minecraft:random_chance", "chance": 0.5}]}]);
        upgrade_item_modifier(&mut m);
        assert_eq!(m[0]["type"], "minecraft:set_count");
        assert_eq!(m[0]["count"]["type"], "minecraft:uniform");
        assert_eq!(m[0]["condition"]["type"], "minecraft:random_chance");
        let mut p = json!({"condition": "minecraft:inverted", "term": {"condition": "minecraft:random_chance", "chance": 1}});
        upgrade_predicate(&mut p);
        assert_eq!(p["type"], "minecraft:inverted");
        assert_eq!(p["term"]["type"], "minecraft:random_chance");
        let mut list = json!([{"condition": "m:a"}, {"condition": "m:b"}]);
        upgrade_predicate(&mut list);
        assert_eq!(
            list,
            json!({"type": "minecraft:all_of", "terms": [{"type": "m:a"}, {"type": "m:b"}]})
        );
    }

    #[test]
    fn potion_predicates_and_trim_patterns() {
        let mut t = json!({"item": {"predicates": {"minecraft:potion_contents": ["m:a"]}},
            "other": {"predicates": {"minecraft:potion_contents": {"potions": "m:b"}}}});
        potion_predicates(&mut t);
        assert_eq!(
            t["item"]["predicates"]["minecraft:potion_contents"],
            json!({"potions": ["m:a"]})
        );
        assert_eq!(
            t["other"]["predicates"]["minecraft:potion_contents"],
            json!({"potions": "m:b"})
        );
        let mut r = json!({"type": "minecraft:smithing_trim", "template": "m:wild_armor_trim_smithing_template", "base": "#b", "addition": "#a"});
        assert!(smithing_trim_pattern(&mut r));
        assert_eq!(r["pattern"], "m:wild");
        let mut odd = json!({"type": "minecraft:smithing_trim", "template": "m:thing"});
        assert!(!smithing_trim_pattern(&mut odd));
        let mut other = json!({"type": "minecraft:smelting"});
        assert!(smithing_trim_pattern(&mut other));
    }
}
