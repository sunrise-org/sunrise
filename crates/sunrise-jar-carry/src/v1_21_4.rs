//! Minecraft 1.21.4: item models moved behind `assets/<ns>/items/<name>.json` definitions, and a model's
//! `overrides` (predicates on item properties, the last match winning) became the definition's
//! `condition`, `select` and `range_dispatch` nodes.
use crate::Version;
use serde_json::{Map, Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 4);

/// The most nodes a translated definition may grow to: an override with several predicates repeats
/// what the earlier ones made once per predicate.
const MAX_NODES: usize = 20_000;

/// An `items/` definition and what its model's overrides left out.
#[derive(Debug)]
pub struct Definition {
    pub json: Value,
    /// Overrides turned into nodes.
    pub translated: usize,
    /// Overrides not turned into nodes, each with why.
    pub left_out: Vec<String>,
}

/// What one old predicate asks of the stack, in 26.3's terms.
enum Test {
    /// A value no stack reaches (a flag asked to be above 1).
    Never,
    Condition(&'static str),
    Select {
        property: &'static str,
        when: Value,
    },
    /// `value >= threshold` of a numeric property: `fields` are its `range_dispatch` keys.
    Range {
        fields: Value,
        threshold: f64,
        compass: bool,
    },
}

/// 1.21.1's trim material numbers (`ItemModelGenerators`), as 26.3's material ids.
const TRIM_MATERIALS: [(f64, &str); 10] = [
    (0.1, "minecraft:quartz"),
    (0.2, "minecraft:iron"),
    (0.3, "minecraft:netherite"),
    (0.4, "minecraft:redstone"),
    (0.5, "minecraft:copper"),
    (0.6, "minecraft:gold"),
    (0.7, "minecraft:emerald"),
    (0.8, "minecraft:diamond"),
    (0.9, "minecraft:lapis"),
    (1.0, "minecraft:amethyst"),
];

/// A flag predicate (`pulling`, `damaged`...): matches when the flag is at least `value`.
fn flag(value: f64, property: &'static str) -> Option<Test> {
    match value {
        v if v <= 0.0 => None,
        v if v <= 1.0 => Some(Test::Condition(property)),
        _ => Some(Test::Never),
    }
}

fn range(property: &str, extra: Value, threshold: f64) -> Test {
    let mut fields = json!({"property": property});
    for (k, v) in extra.as_object().into_iter().flatten() {
        fields[k] = v.clone();
    }
    Test::Range {
        fields,
        threshold,
        compass: false,
    }
}

/// One predicate of an override: `Ok(None)` when it always holds, `Err` when 26.3 has no node for it.
/// `crossbow`: the model also reads `charged` or `firework`, which only a crossbow has: its `pull` is
/// 26.3's `crossbow/pull`, a bow's `use_duration` in twentieths of a second.
fn test(name: &str, value: f64, crossbow: bool) -> Result<Option<Test>, String> {
    Ok(match name {
        "pulling" | "blocking" | "throwing" | "tooting" => flag(value, "minecraft:using_item"),
        "broken" => flag(value, "minecraft:broken"),
        "damaged" => flag(value, "minecraft:damaged"),
        "cast" => flag(value, "minecraft:fishing_rod/cast"),
        "charged" | "firework" => {
            let when = if name == "firework" {
                json!("rocket")
            } else {
                json!(["arrow", "rocket"])
            };
            match value {
                v if v <= 0.0 => None,
                v if v <= 1.0 => Some(Test::Select {
                    property: "minecraft:charge_type",
                    when,
                }),
                _ => Some(Test::Never),
            }
        }
        "trim_type" => {
            let (_, material) = TRIM_MATERIALS
                .iter()
                .find(|(n, _)| *n == value)
                .ok_or_else(|| format!("trim_type {value} is no vanilla material"))?;
            Some(Test::Select {
                property: "minecraft:trim_material",
                when: json!(material),
            })
        }
        "custom_model_data" => Some(range("minecraft:custom_model_data", json!({}), value)),
        "damage" => Some(range("minecraft:damage", json!({}), value)),
        "cooldown" => Some(range("minecraft:cooldown", json!({}), value)),
        "time" => Some(range("minecraft:time", json!({"source": "daytime"}), value)),
        "pull" if crossbow => Some(range("minecraft:crossbow/pull", json!({}), value)),
        "pull" => Some(range(
            "minecraft:use_duration",
            json!({"scale": 0.05}),
            value,
        )),
        "angle" => Some(Test::Range {
            fields: json!({"property": "minecraft:compass"}),
            threshold: value,
            compass: true,
        }),
        other => return Err(format!("predicate {other} has no 26.3 property")),
    })
}

/// `then` where all of `tests` hold, `otherwise` where they don't, in as few nodes as the shapes allow:
/// a flag asked again under the same property takes the earlier node's branches, and a threshold on a
/// property the earlier node already dispatches on joins its entries.
fn build(tests: &[Test], then: &Value, otherwise: &Value) -> Value {
    let Some((test, rest)) = tests.split_first() else {
        return then.clone();
    };
    match test {
        Test::Never => otherwise.clone(),
        Test::Condition(property) => {
            let same = otherwise["type"] == "minecraft:condition"
                && otherwise["property"] == *property
                && otherwise.get("component").is_none();
            let (on_true, on_false) = if same {
                (&otherwise["on_true"], &otherwise["on_false"])
            } else {
                (otherwise, otherwise)
            };
            json!({"type": "minecraft:condition", "property": property,
                "on_true": build(rest, then, on_true), "on_false": on_false})
        }
        Test::Select { property, when } => {
            let inner = build(rest, then, otherwise);
            json!({"type": "minecraft:select", "property": property,
                "cases": [{"when": when, "model": inner}], "fallback": otherwise})
        }
        Test::Range {
            fields,
            threshold,
            compass,
        } => {
            let inner = build(rest, then, otherwise);
            add_range(fields, *compass, *threshold, &inner, otherwise)
        }
    }
}

/// `then` from `threshold` up, `otherwise` below. A compass takes its target from the stack: a lodestone
/// tracker, else the world spawn.
fn add_range(
    fields: &Value,
    compass: bool,
    threshold: f64,
    then: &Value,
    otherwise: &Value,
) -> Value {
    if compass {
        let tracked = otherwise["type"] == "minecraft:condition"
            && otherwise["property"] == "minecraft:has_component";
        let (on_true, on_false) = if tracked {
            (&otherwise["on_true"], &otherwise["on_false"])
        } else {
            (otherwise, otherwise)
        };
        let with = |target: &str| {
            let mut f = fields.clone();
            f["target"] = json!(target);
            f
        };
        return json!({"type": "minecraft:condition", "property": "minecraft:has_component",
            "component": "minecraft:lodestone_tracker",
            "on_true": add_range(&with("lodestone"), false, threshold, then, on_true),
            "on_false": add_range(&with("spawn"), false, threshold, then, on_false)});
    }
    let mut node = fields.as_object().cloned().unwrap_or_default();
    node.insert("type".into(), json!("minecraft:range_dispatch"));
    // An earlier node over the same property: its entries below the threshold stay, those at or over it
    // are `then`'s now.
    let earlier = otherwise.as_object().filter(|o| {
        let own: Map<String, Value> = o
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "entries" | "fallback"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        own == node
    });
    let (mut entries, fallback) = match earlier {
        Some(o) => (
            o["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["threshold"].as_f64().is_some_and(|t| t < threshold))
                .cloned()
                .collect(),
            o["fallback"].clone(),
        ),
        None => (Vec::new(), otherwise.clone()),
    };
    entries.push(json!({"threshold": threshold, "model": then}));
    node.insert("entries".into(), Value::Array(entries));
    node.insert("fallback".into(), fallback);
    Value::Object(node)
}

fn size(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.iter().map(size).sum::<usize>(),
        Value::Object(o) => 1 + o.values().map(size).sum::<usize>(),
        _ => 0,
    }
}

/// The definition of the item whose model is `base` (`ns:item/name`), from that model's JSON: the model
/// as it was, then each override in file order laid over it, since 1.21.1 let the last one that matched win.
pub fn item_definition(base: &str, model_json: &Value) -> Definition {
    let list = model_json["overrides"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let crossbow = list.iter().any(|o| {
        let p = &o["predicate"];
        p.get("charged").is_some() || p.get("firework").is_some()
    });
    let mut out = model(base);
    let mut left_out = Vec::new();
    let mut translated = 0;
    for (i, o) in list.iter().enumerate() {
        let parsed: Result<(Vec<Test>, &str), String> =
            match (o["model"].as_str(), o["predicate"].as_object()) {
                (None, _) => Err("it names no model".into()),
                (_, None) => Err("it has no predicate".into()),
                (Some(target), Some(p)) => p
                    .iter()
                    .map(|(k, v)| match v.as_f64() {
                        Some(v) => test(k, v, crossbow),
                        None => Err(format!("predicate {k} is not a number")),
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(|t| (t.into_iter().flatten().collect(), target)),
            };
        let (mut tests, target) = match parsed {
            Ok(parsed) => parsed,
            Err(why) => {
                left_out.push(format!("override {i}: {why}"));
                continue;
            }
        };
        if tests.iter().any(|t| matches!(t, Test::Never)) {
            continue;
        }
        // Flags and cases first, thresholds innermost, where `build` joins them to the earlier node's.
        tests.sort_by_key(|t| matches!(t, Test::Range { .. }));
        if size(&out) * (tests.len() + 1) > MAX_NODES {
            left_out.push(format!("override {i}: too many predicates to combine"));
            continue;
        }
        out = build(&tests, &model(target), &out);
        translated += 1;
    }
    Definition {
        json: json!({"model": out}),
        translated,
        left_out,
    }
}

/// Whether `model` is a Forge or NeoForge `separate_transforms` model.
pub fn is_separate_transforms(model: &Value) -> bool {
    matches!(
        model["loader"].as_str(),
        Some("neoforge:separate_transforms" | "forge:separate_transforms")
    )
}

/// The definition node of a `separate_transforms` item model `id` (`ns:item/name`) and the models it needs
/// as `(suffix, json)`, written as `ns:item/name<suffix>`: a `select` on the display context with each
/// `perspectives` model as a case and `base` as the fallback. An inline model takes the outer model's
/// `parent`, `display` and `textures` where it has none of its own; a model named by a string is used as it is.
pub fn separate_transforms(id: &str, outer: &Value) -> (Value, Vec<(String, Value)>) {
    let mut models = Vec::new();
    let mut leaf = |suffix: &str, m: &Value| match m.as_str() {
        Some(named) => model(named),
        None => {
            let mut child = m.clone();
            if let Some(o) = child.as_object_mut() {
                for key in ["parent", "display"] {
                    if !o.contains_key(key)
                        && let Some(v) = outer.get(key)
                    {
                        o.insert(key.into(), v.clone());
                    }
                }
                if let Some(Value::Object(outer)) = outer.get("textures") {
                    let t = o.entry("textures").or_insert_with(|| json!({}));
                    if let Some(t) = t.as_object_mut() {
                        for (k, v) in outer {
                            t.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
            }
            models.push((suffix.to_owned(), child));
            model(&format!("{id}{suffix}"))
        }
    };
    let fallback = match outer.get("base") {
        Some(base) => leaf("_base", base),
        None => json!({"type": "minecraft:empty"}),
    };
    let cases: Vec<Value> = outer["perspectives"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(view, m)| json!({"when": view, "model": leaf(&format!("_{view}"), m)}))
        .collect();
    let node = json!({"type": "minecraft:select", "property": "minecraft:display_context",
        "cases": cases, "fallback": fallback});
    (node, models)
}

fn model(id: &str) -> Value {
    json!({"type": "minecraft:model", "model": id})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn leaf(m: &str) -> Value {
        json!({"type": "minecraft:model", "model": m})
    }

    /// What a stack shows to the item model: numbers and flags by property, texts by property.
    #[derive(Default)]
    struct Stack {
        num: BTreeMap<&'static str, f64>,
        text: BTreeMap<&'static str, &'static str>,
        lodestone: bool,
    }

    /// The model a definition node picks for `s`, as 26.3's node types define it.
    fn pick(node: &Value, s: &Stack) -> String {
        let num = |p: &Value| s.num.get(p.as_str().unwrap()).copied().unwrap_or(0.0);
        match node["type"].as_str().unwrap() {
            "minecraft:model" => node["model"].as_str().unwrap().to_owned(),
            "minecraft:condition" if node["property"] == "minecraft:has_component" => {
                pick(&node[if s.lodestone { "on_true" } else { "on_false" }], s)
            }
            "minecraft:condition" => pick(
                &node[if num(&node["property"]) != 0.0 {
                    "on_true"
                } else {
                    "on_false"
                }],
                s,
            ),
            "minecraft:select" => {
                let value = s.text.get(node["property"].as_str().unwrap());
                let hit = node["cases"].as_array().unwrap().iter().find(|c| {
                    let when = c["when"]
                        .as_array()
                        .cloned()
                        .unwrap_or_else(|| vec![c["when"].clone()]);
                    when.iter().any(|w| w.as_str() == value.copied())
                });
                pick(hit.map_or(&node["fallback"], |c| &c["model"]), s)
            }
            "minecraft:range_dispatch" => {
                let v = num(&node["property"]) * node["scale"].as_f64().unwrap_or(1.0);
                let hit = node["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|e| e["threshold"].as_f64().unwrap() <= v);
                pick(hit.map_or(&node["fallback"], |e| &e["model"]), s)
            }
            other => panic!("{other}"),
        }
    }

    /// 1.21.1's rule, written out: the last override whose predicates all hold wins, else the model.
    fn old_pick(
        overrides: &[(&[(&str, f64)], &str)],
        base: &str,
        value: &dyn Fn(&str) -> f64,
    ) -> String {
        let hit = overrides
            .iter()
            .rev()
            .find(|(predicate, _)| predicate.iter().all(|(k, at)| value(k) >= *at));
        hit.map_or(base, |(_, m)| m).to_owned()
    }

    fn model_json(overrides: &[(&[(&str, f64)], &str)]) -> Value {
        let list: Vec<Value> = overrides
            .iter()
            .map(|(p, m)| json!({"predicate": p.iter().cloned().collect::<BTreeMap<_, _>>(), "model": m}))
            .collect();
        json!({"parent": "item/generated", "overrides": list})
    }

    /// 1.21.1's bow: pulling, then pull at two thresholds. The result is 26.3's own bow.json: a
    /// `condition` on `using_item` over a `range_dispatch` on `use_duration` (scale 0.05).
    #[test]
    fn a_bow_becomes_vanillas_bow_json() {
        let overrides: [(&[(&str, f64)], &str); 3] = [
            (&[("pulling", 1.0)], "m:item/bow_pulling_0"),
            (&[("pulling", 1.0), ("pull", 0.65)], "m:item/bow_pulling_1"),
            (&[("pulling", 1.0), ("pull", 0.9)], "m:item/bow_pulling_2"),
        ];
        let d = item_definition("m:item/bow", &model_json(&overrides));
        assert_eq!((d.translated, d.left_out.len()), (3, 0));
        assert_eq!(
            d.json,
            json!({"model": {"type": "minecraft:condition", "property": "minecraft:using_item",
                "on_false": leaf("m:item/bow"),
                "on_true": {"type": "minecraft:range_dispatch", "property": "minecraft:use_duration",
                    "scale": 0.05, "fallback": leaf("m:item/bow_pulling_0"),
                    "entries": [{"threshold": 0.65, "model": leaf("m:item/bow_pulling_1")},
                        {"threshold": 0.9, "model": leaf("m:item/bow_pulling_2")}]}}})
        );
        for pulling in [0.0, 1.0] {
            for step in 0..=20 {
                let pull = f64::from(step) / 20.0;
                let mut s = Stack::default();
                s.num.insert("minecraft:using_item", pulling);
                s.num.insert("minecraft:use_duration", pull / 0.05);
                let old = |k: &str| if k == "pulling" { pulling } else { pull };
                assert_eq!(
                    pick(&d.json["model"], &s),
                    old_pick(&overrides, "m:item/bow", &old),
                    "{pulling} {pull}"
                );
            }
        }
    }

    #[test]
    fn custom_model_data_overrides_are_one_range_dispatch_where_the_last_match_wins() {
        // Listed out of order: from 2 up the later override wins, 3's too.
        let overrides: [(&[(&str, f64)], &str); 3] = [
            (&[("custom_model_data", 1.0)], "m:item/a"),
            (&[("custom_model_data", 3.0)], "m:item/c"),
            (&[("custom_model_data", 2.0)], "m:item/b"),
        ];
        let d = item_definition("m:item/wand", &model_json(&overrides));
        assert_eq!(
            d.json,
            json!({"model": {"type": "minecraft:range_dispatch", "property": "minecraft:custom_model_data",
                "fallback": leaf("m:item/wand"),
                "entries": [{"threshold": 1.0, "model": leaf("m:item/a")},
                    {"threshold": 2.0, "model": leaf("m:item/b")}]}})
        );
        for v in 0..5 {
            let mut s = Stack::default();
            s.num.insert("minecraft:custom_model_data", f64::from(v));
            let old = |_: &str| f64::from(v);
            assert_eq!(
                pick(&d.json["model"], &s),
                old_pick(&overrides, "m:item/wand", &old),
                "{v}"
            );
        }
    }

    #[test]
    fn a_compass_dispatches_on_the_lodestone_or_the_spawn() {
        let overrides: [(&[(&str, f64)], &str); 2] = [
            (&[("angle", 0.0)], "m:item/c0"),
            (&[("angle", 0.5)], "m:item/c1"),
        ];
        let d = item_definition("m:item/compass", &model_json(&overrides));
        let s = d.json.to_string();
        assert!(s.contains("lodestone") && s.contains("spawn"), "{s}");
        for lodestone in [false, true] {
            for angle in [0.0, 0.25, 0.5, 0.75] {
                let mut stack = Stack {
                    lodestone,
                    ..Stack::default()
                };
                stack.num.insert("minecraft:compass", angle);
                assert_eq!(
                    pick(&d.json["model"], &stack),
                    old_pick(&overrides, "m:item/compass", &|_| angle)
                );
            }
        }
    }

    #[test]
    fn flags_trims_and_unknown_predicates() {
        let item = json!({"overrides": [
            {"predicate": {"trim_type": 0.2}, "model": "m:item/iron_trim"},
            {"predicate": {"trim_type": 0.55}, "model": "m:item/mod_trim"},
            {"predicate": {"m:mana": 1}, "model": "m:item/charged"},
            {"predicate": {"damaged": 0}, "model": "m:item/always"},
            {"predicate": {"blocking": 2}, "model": "m:item/never"}]});
        let d = item_definition("m:item/helmet", &item);
        assert_eq!(d.translated, 2);
        assert_eq!(d.left_out.len(), 2);
        assert!(d.left_out[0].contains("0.55"), "{:?}", d.left_out);
        assert!(d.left_out[1].contains("m:mana"), "{:?}", d.left_out);
        // The `damaged: 0` override always matches, so it replaces everything before it.
        assert_eq!(d.json, json!({"model": leaf("m:item/always")}));
        let trims = item_definition(
            "m:item/helmet",
            &json!({"overrides": [{"predicate": {"trim_type": 0.2}, "model": "m:item/iron_trim"}]}),
        );
        let mut s = Stack::default();
        s.text.insert("minecraft:trim_material", "minecraft:iron");
        assert_eq!(pick(&trims.json["model"], &s), "m:item/iron_trim");
        s.text.insert("minecraft:trim_material", "minecraft:gold");
        assert_eq!(pick(&trims.json["model"], &s), "m:item/helmet");
    }

    #[test]
    fn a_model_with_no_overrides_is_its_model() {
        let d = item_definition("m:item/gem", &json!({"parent": "item/generated"}));
        assert_eq!(d.json, json!({"model": leaf("m:item/gem")}));
        assert_eq!(d.translated, 0);
    }

    #[test]
    fn a_crossbow_pulls_by_its_own_property_and_charges_by_type() {
        let x = json!({"overrides": [
            {"predicate": {"pulling": 1, "pull": 0.58}, "model": "m:item/p1"},
            {"predicate": {"charged": 1}, "model": "m:item/arrow"},
            {"predicate": {"charged": 1, "firework": 1}, "model": "m:item/rocket"}]});
        let d = item_definition("m:item/x", &x);
        let s = d.json.to_string();
        assert!(s.contains("minecraft:crossbow/pull"), "{s}");
        assert!(!s.contains("use_duration"), "{s}");
        let mut stack = Stack::default();
        stack.text.insert("minecraft:charge_type", "rocket");
        assert_eq!(pick(&d.json["model"], &stack), "m:item/rocket");
        stack.text.insert("minecraft:charge_type", "arrow");
        assert_eq!(pick(&d.json["model"], &stack), "m:item/arrow");
        stack.text.insert("minecraft:charge_type", "none");
        assert_eq!(pick(&d.json["model"], &stack), "m:item/x");
    }

    #[test]
    fn separate_transforms_become_a_display_context_select() {
        let model = json!({"loader": "neoforge:separate_transforms", "parent": "item/handheld",
            "display": {"gui": {"scale": [1, 1, 1]}},
            "base": {"parent": "m:item/book", "textures": {"book": "m:item/b"}},
            "perspectives": {"gui": {"parent": "item/generated", "textures": {"layer0": "m:item/g"}},
                "head": "m:item/open"}});
        assert!(is_separate_transforms(&model));
        let (node, models) = separate_transforms("m:item/b", &model);
        assert_eq!(
            node,
            json!({"type": "minecraft:select", "property": "minecraft:display_context",
                "cases": [
                    {"when": "gui", "model": leaf("m:item/b_gui")},
                    {"when": "head", "model": leaf("m:item/open")}],
                "fallback": leaf("m:item/b_base")})
        );
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].0, "_base");
        assert_eq!(models[0].1["display"]["gui"]["scale"], json!([1, 1, 1]));
        assert_eq!(models[1].1["parent"], "item/generated");
    }
}
