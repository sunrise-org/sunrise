//! Minecraft 1.20.5: item stacks became components; a recipe result names its item as `id`.
use crate::{
    Version,
    snbt::{self, Snbt},
};
use serde_json::{Map, Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 5);

/// A recipe result naming its item as `item`, as before 1.20.5; 26.3 reads only `id`
/// (or a bare id), and a recipe it can't decode fails the whole data load.
pub fn result_before_1_20_5(recipe: &Value) -> bool {
    let r = &recipe["result"];
    r.get("item").is_some() && r.get("id").is_none()
}

/// A 1.20 recipe in 26.3's shape, in place: the result is an item stack naming `id` with its NBT as
/// `components` ([`item_stack`]); a stonecutting recipe's bare result with its sibling `count` is a
/// stack (26.3 reads a bare id as one item and ignores the `count`).
pub fn upgrade_recipe(recipe: &mut Value) {
    let stonecutting = recipe["type"]
        .as_str()
        .is_some_and(|t| t.strip_prefix("minecraft:").unwrap_or(t) == "stonecutting");
    if stonecutting
        && recipe["result"].is_string()
        && let Some(count) = recipe.as_object_mut().and_then(|o| o.remove("count"))
    {
        recipe["result"] = json!({"id": recipe["result"], "count": count});
    }
    if let Some(result) = recipe.get_mut("result") {
        item_stack(result);
    }
}

/// A 1.20 item stack `{"item", "count", "nbt"}` as 26.3's `{"id", "count", "components"}`, in place;
/// anything else (a bare id, a stack already naming `id`) stays.
pub fn item_stack(v: &mut Value) {
    let Some(o) = v.as_object_mut() else {
        return;
    };
    let Some(item) = o.remove("item") else {
        return;
    };
    o.insert("id".into(), item);
    if let Some(nbt) = o.remove("nbt") {
        let components = components(nbt);
        if !components.is_empty() {
            o.insert("components".into(), Value::Object(components));
        }
    }
}

/// Item NBT (SNBT text or a JSON object) as 26.3's components: the keys 1.20.5's data fixer turned into
/// a component of their own become it (`Enchantments`, `StoredEnchantments`, `Potion`,
/// `CustomPotionColor`, `display.Name`/`Lore`/`color`, `Damage`, `Unbreakable`, `CustomModelData`,
/// `RepairCost`, `BlockEntityTag`/`EntityTag` with an `id`), the rest is `minecraft:custom_data`.
// What stays custom_data goes on as SNBT text when the NBT came as text, so its number types stay (26.3's
// custom_data reads a compound or SNBT text).
fn components(nbt: Value) -> Map<String, Value> {
    let (raw, tag) = match nbt {
        Value::String(text) => match snbt::parse(&text) {
            Some(raw) => (Some(raw.clone()), raw.to_json()),
            None => (None, Value::String(text)),
        },
        other => (None, other),
    };
    let mut out = Map::new();
    let Value::Object(mut tag) = tag else {
        out.insert(DATA.into(), tag);
        return out;
    };
    let mut put = |key: &str, v: Value| out.insert(format!("minecraft:{key}"), v);
    for (old, new) in [
        ("Enchantments", "enchantments"),
        ("StoredEnchantments", "stored_enchantments"),
    ] {
        if let Some(Value::Array(list)) = tag.remove(old) {
            let levels: Map<String, Value> = list
                .iter()
                .filter_map(|e| {
                    Some((
                        e["id"].as_str()?.to_owned(),
                        json!(e["lvl"].as_i64()?.max(1)),
                    ))
                })
                .collect();
            put(new, Value::Object(levels));
        }
    }
    let potion = tag.remove("Potion");
    let color = tag.remove("CustomPotionColor");
    if potion.is_some() || color.is_some() {
        let mut contents = Map::new();
        contents.extend(potion.map(|p| ("potion".to_owned(), p)));
        contents.extend(color.map(|c| ("custom_color".to_owned(), c)));
        put("potion_contents", Value::Object(contents));
    }
    // Zero is the default of both, and 26.3's own data has no component for it where 1.20 wrote one.
    for (old, new) in [("Damage", "damage"), ("RepairCost", "repair_cost")] {
        if let Some(n) = tag.remove(old).filter(|n| n.as_f64() != Some(0.0)) {
            put(new, n);
        }
    }
    if let Some(u) = tag.remove("Unbreakable")
        && u != json!(0)
        && u != json!(false)
    {
        put("unbreakable", json!({}));
    }
    // Block and entity data name their type as `id` in 26.3's components; without one they stay NBT.
    for (old, new) in [
        ("BlockEntityTag", "block_entity_data"),
        ("EntityTag", "entity_data"),
    ] {
        if tag.get(old).is_some_and(|t| t["id"].is_string())
            && let Some(data) = tag.remove(old)
        {
            put(new, data);
        }
    }
    if let Some(n) = tag.remove("CustomModelData").and_then(|n| n.as_f64()) {
        put("custom_model_data", json!({"floats": [n]}));
    }
    if let Some(Value::Object(mut display)) = tag.remove("display") {
        if let Some(Value::String(name)) = display.remove("Name") {
            put("custom_name", text(&name));
        }
        if let Some(Value::Array(lore)) = display.remove("Lore") {
            let lines = lore.iter().filter_map(Value::as_str).map(text).collect();
            put("lore", Value::Array(lines));
        }
        if let Some(c) = display.remove("color") {
            put("dyed_color", c);
        }
        if !display.is_empty() {
            tag.insert("display".into(), Value::Object(display));
        }
    }
    if !tag.is_empty() {
        let rest = match raw {
            Some(raw) => Value::String(restrict(raw, &tag).to_text()),
            None => Value::Object(tag),
        };
        out.insert(DATA.into(), rest);
    }
    out
}

/// `raw` with only the compound entries `keep` still holds, at every depth.
fn restrict(raw: Snbt, keep: &Map<String, Value>) -> Snbt {
    let Snbt::Compound(entries) = raw else {
        return raw;
    };
    let kept = entries
        .into_iter()
        .filter_map(|(k, v)| {
            let held = keep.get(&k)?;
            let v = match held {
                Value::Object(inner) => restrict(v, inner),
                _ => v,
            };
            Some((k, v))
        })
        .collect();
    Snbt::Compound(kept)
}

const DATA: &str = "minecraft:custom_data";

/// A text component NBT stored as JSON text.
fn text(json_text: &str) -> Value {
    serde_json::from_str(json_text).unwrap_or_else(|_| json!({"text": json_text}))
}

/// A 1.20 item predicate in 26.3's shape, in place: `tag` is `items: "#tag"`; `durability`,
/// `enchantments`, `stored_enchantments`, `potion` and `nbt` match as `predicates` on their component.
/// A predicate already in 26.3's shape names none of these and stays.
pub fn item_predicate(p: &mut Value) {
    let Some(o) = p.as_object_mut() else {
        return;
    };
    let mut predicates = Map::new();
    if let Some(Value::String(tag)) = o.remove("tag")
        && !o.contains_key("items")
    {
        o.insert("items".into(), json!(format!("#{tag}")));
    }
    if let Some(d) = o.remove("durability") {
        predicates.insert("minecraft:damage".into(), json!({"durability": d}));
    }
    for (old, new) in [
        ("enchantments", "minecraft:enchantments"),
        ("stored_enchantments", "minecraft:stored_enchantments"),
    ] {
        if let Some(Value::Array(mut list)) = o.remove(old) {
            for e in &mut list {
                if let Some(id) = e.as_object_mut().and_then(|e| e.remove("enchantment")) {
                    e["enchantments"] = id;
                }
            }
            predicates.insert(new.into(), Value::Array(list));
        }
    }
    if let Some(potion) = o.remove("potion") {
        predicates.insert(
            "minecraft:potion_contents".into(),
            json!({"potions": potion}),
        );
    }
    if let Some(nbt) = o.remove("nbt") {
        predicates.insert(DATA.into(), nbt);
    }
    if !predicates.is_empty() {
        match o.entry("predicates").or_insert_with(|| json!({})) {
            Value::Object(existing) => existing.extend(predicates),
            other => *other = Value::Object(predicates),
        }
    }
}

/// The item predicates anywhere in `v` that sit where 1.20 data puts them: a `match_tool` condition's
/// `predicate`, an entity predicate's `equipment` slots.
fn predicates_in(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(predicates_in),
        Value::Object(o) => {
            let kind = o
                .get("condition")
                .or_else(|| o.get("type"))
                .and_then(Value::as_str);
            if kind.is_some_and(|k| k.strip_prefix("minecraft:").unwrap_or(k) == "match_tool")
                && let Some(p) = o.get_mut("predicate")
            {
                item_predicate(p);
            }
            if let Some(Value::Object(slots)) = o.get_mut("equipment") {
                slots.values_mut().for_each(item_predicate);
            }
            o.values_mut().for_each(predicates_in);
        }
        _ => {}
    }
}

/// A 1.20 advancement in 26.3's shape, in place: the display icon is an item stack ([`item_stack`]);
/// a trigger's `item` and `rod`, and `inventory_changed`'s `items`, are item predicates
/// ([`item_predicate`]); so are those inside entity predicates and loot conditions.
pub fn upgrade_advancement(v: &mut Value) {
    if let Some(icon) = v.pointer_mut("/display/icon") {
        item_stack(icon);
    }
    let criteria = v.get_mut("criteria").and_then(Value::as_object_mut);
    for c in criteria.into_iter().flat_map(|o| o.values_mut()) {
        let inventory = c["trigger"]
            .as_str()
            .is_some_and(|t| t.strip_prefix("minecraft:").unwrap_or(t) == "inventory_changed");
        let Some(conditions) = c.get_mut("conditions").and_then(Value::as_object_mut) else {
            continue;
        };
        for key in ["item", "rod"] {
            if let Some(p) = conditions.get_mut(key) {
                item_predicate(p);
            }
        }
        if inventory && let Some(Value::Array(items)) = conditions.get_mut("items") {
            items.iter_mut().for_each(item_predicate);
        }
    }
    predicates_in(v);
}

/// A 1.20 loot table in 26.3's shape, in place: `set_nbt` and `copy_nbt` are `set_custom_data` and
/// `copy_custom_data`, `set_lore`'s `replace` is its `mode`, and the item predicates in conditions
/// and entity predicates are 26.3's ([`item_predicate`]).
pub fn upgrade_loot(v: &mut Value) {
    functions(v);
    predicates_in(v);
}

fn functions(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(functions),
        Value::Object(o) => {
            let kind = o.get("function").and_then(Value::as_str);
            match kind.map(|k| k.strip_prefix("minecraft:").unwrap_or(k)) {
                Some("set_nbt") => {
                    o.insert("function".into(), json!("minecraft:set_custom_data"));
                }
                Some("copy_nbt") => {
                    o.insert("function".into(), json!("minecraft:copy_custom_data"));
                }
                Some("set_lore") if !o.contains_key("mode") => {
                    let replace = o.remove("replace") == Some(json!(true));
                    o.insert(
                        "mode".into(),
                        json!(if replace { "replace_all" } else { "append" }),
                    );
                }
                _ => {}
            }
            o.values_mut().for_each(functions);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_naming_item_is_the_old_form() {
        assert!(result_before_1_20_5(&json!({"result": {"item": "m:a"}})));
        assert!(!result_before_1_20_5(&json!({"result": {"id": "m:a"}})));
        assert!(!result_before_1_20_5(&json!({"result": "m:a"})));
    }

    #[test]
    fn recipe_results_become_item_stacks() {
        let mut r = json!({"type": "minecraft:crafting_shaped", "result": {"item": "m:sword", "count": 2,
            "nbt": "{Enchantments:[{id:\"minecraft:sharpness\",lvl:5s}],Unbreakable:1b,Damage:3,CustomModelData:7,\
                display:{Name:'{\"text\":\"Blade\"}',Lore:['\"a\"'],color:255},Potion:\"minecraft:healing\",x:{y:1}}"}});
        upgrade_recipe(&mut r);
        assert_eq!(
            r["result"],
            json!({"id": "m:sword", "count": 2, "components": {
            "minecraft:enchantments": {"minecraft:sharpness": 5},
            "minecraft:unbreakable": {}, "minecraft:damage": 3,
            "minecraft:custom_model_data": {"floats": [7.0]},
            "minecraft:custom_name": {"text": "Blade"}, "minecraft:lore": ["a"], "minecraft:dyed_color": 255,
            "minecraft:potion_contents": {"potion": "minecraft:healing"},
            "minecraft:custom_data": "{x:{y:1}}"}})
        );
        // An object `nbt`, plain results, current ones.
        let mut o = json!({"result": {"item": "m:a", "nbt": {"StoredEnchantments": [{"id": "m:e", "lvl": 2}], "k": "v",
            "BlockEntityTag": {"id": "m:chest", "Lock": "x"}, "EntityTag": {"Invulnerable": 1}}}});
        upgrade_recipe(&mut o);
        assert_eq!(
            o["result"]["components"],
            json!({"minecraft:stored_enchantments": {"m:e": 2},
            "minecraft:block_entity_data": {"id": "m:chest", "Lock": "x"},
            "minecraft:custom_data": {"k": "v", "EntityTag": {"Invulnerable": 1}}})
        );
        let mut plain = json!({"type": "minecraft:smelting", "result": "m:ingot"});
        upgrade_recipe(&mut plain);
        assert_eq!(plain["result"], "m:ingot");
        let mut now =
            json!({"result": {"id": "m:a", "count": 1, "components": {"minecraft:damage": 1}}});
        let same = now.clone();
        upgrade_recipe(&mut now);
        assert_eq!(now, same);
        let mut cut = json!({"type": "minecraft:stonecutting", "count": 2, "ingredient": {"item": "m:a"}, "result": "m:slab"});
        upgrade_recipe(&mut cut);
        assert_eq!(cut["result"], json!({"id": "m:slab", "count": 2}));
        assert!(cut.get("count").is_none());
        assert!(!result_before_1_20_5(&r));
    }

    #[test]
    fn item_predicates_match_components() {
        let mut p = json!({"tag": "c:swords", "count": 1, "durability": {"min": 5},
            "enchantments": [{"enchantment": "minecraft:silk_touch", "levels": {"min": 1}}],
            "stored_enchantments": [{"enchantment": "m:e"}], "potion": "minecraft:healing", "nbt": "{a:1}"});
        item_predicate(&mut p);
        assert_eq!(
            p,
            json!({"items": "#c:swords", "count": 1, "predicates": {
            "minecraft:damage": {"durability": {"min": 5}},
            "minecraft:enchantments": [{"enchantments": "minecraft:silk_touch", "levels": {"min": 1}}],
            "minecraft:stored_enchantments": [{"enchantments": "m:e"}],
            "minecraft:potion_contents": {"potions": "minecraft:healing"},
            "minecraft:custom_data": "{a:1}"}})
        );
        let mut now = json!({"items": ["m:a"], "components": {"minecraft:damage": 1}, "predicates": {"minecraft:damage": {}}});
        let same = now.clone();
        item_predicate(&mut now);
        assert_eq!(now, same);
    }

    #[test]
    fn advancements_and_loot_convert_where_items_sit() {
        let mut a = json!({"display": {"icon": {"item": "m:a", "nbt": "{CustomModelData:3}"}},
            "criteria": {
                "i": {"trigger": "minecraft:inventory_changed", "conditions": {"items": [{"tag": "c:gems"}],
                    "player": [{"condition": "minecraft:entity_properties", "predicate": {"equipment": {"mainhand": {"nbt": "{a:1}"}}}}]}},
                "c": {"trigger": "minecraft:consume_item", "conditions": {"item": {"potion": "minecraft:healing"}}},
                "b": {"trigger": "minecraft:brewed_potion", "conditions": {"potion": "minecraft:healing"}}}});
        upgrade_advancement(&mut a);
        assert_eq!(
            a["display"]["icon"],
            json!({"id": "m:a", "components": {"minecraft:custom_model_data": {"floats": [3.0]}}})
        );
        assert_eq!(
            a["criteria"]["i"]["conditions"]["items"],
            json!([{"items": "#c:gems"}])
        );
        assert_eq!(
            a["criteria"]["i"]["conditions"]["player"][0]["predicate"]["equipment"]["mainhand"],
            json!({"predicates": {"minecraft:custom_data": "{a:1}"}})
        );
        assert_eq!(
            a["criteria"]["c"]["conditions"]["item"]["predicates"]["minecraft:potion_contents"],
            json!({"potions": "minecraft:healing"})
        );
        assert_eq!(
            a["criteria"]["b"]["conditions"]["potion"],
            "minecraft:healing"
        );

        let mut t = json!({"pools": [{"conditions": [{"condition": "minecraft:match_tool", "predicate": {"tag": "c:tools"}},
                {"condition": "minecraft:entity_properties", "predicate": {"nbt": "{NoAI:1b}"}}],
            "entries": [{"functions": [
                {"function": "minecraft:set_nbt", "tag": "{a:1}"},
                {"function": "minecraft:copy_nbt", "source": "this", "ops": []},
                {"function": "minecraft:set_lore", "lore": [], "replace": true},
                {"function": "minecraft:set_lore", "lore": []}]}]}]});
        upgrade_loot(&mut t);
        assert_eq!(
            t["pools"][0]["conditions"][0]["predicate"],
            json!({"items": "#c:tools"})
        );
        assert_eq!(
            t["pools"][0]["conditions"][1]["predicate"],
            json!({"nbt": "{NoAI:1b}"})
        );
        let f = &t["pools"][0]["entries"][0]["functions"];
        assert_eq!(f[0]["function"], "minecraft:set_custom_data");
        assert_eq!(f[1]["function"], "minecraft:copy_custom_data");
        assert_eq!(
            (f[2]["mode"].clone(), f[2].get("replace")),
            (json!("replace_all"), None)
        );
        assert_eq!(f[3]["mode"], "append");
    }
}
