//! A jar's world generation (`worldgen/`, `dimension/`, `dimension_type/`): files are converted one by
//! one to the shape of the last version before 26.3's rework (the `v1_*` modules), then all together by
//! [`crate::v26_3::upgrade_pack`], which needs the pack as a whole (noise settings read the density
//! functions they reach).
use crate::v26_3::features;
use crate::{Report, Version, v1_19, v1_19_3, v1_19_4, v1_21, v1_21_5, v1_21_11, v26_3};
use serde_json::Value;
use std::collections::BTreeMap;

/// Whether `name` (`data/<ns>/<rest>`) is a world generation file, as a dimension or a worldgen registry's.
pub(crate) fn is_file(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("data/")
        .and_then(|r| r.split_once('/'))
        .map(|(_, r)| r)
    else {
        return false;
    };
    name.ends_with(".json")
        && (rest.starts_with("worldgen/")
            || rest.starts_with("dimension/")
            || rest.starts_with("dimension_type/"))
}

/// The registry and id (`ns:path`) a world generation file defines, from `data/<ns>/<registry>/<path>.json`
/// (`worldgen/` registries by their own name, `dimension` and `dimension_type` as they are).
fn defines(name: &str) -> Option<(&str, String)> {
    let rest = name.strip_prefix("data/")?.strip_suffix(".json")?;
    let (ns, rest) = rest.split_once('/')?;
    let (registry, path) = match rest.strip_prefix("worldgen/") {
        Some(r) => r.split_once('/')?,
        None => rest.split_once('/')?,
    };
    let registry = match registry {
        "configured_feature" => "feature",
        r => r,
    };
    Some((registry, format!("{ns}:{path}")))
}

/// The registries whose files name an entry of the key's registry: a world generation file that names
/// a left out one cannot load, so it is left out too.
fn referrers(registry: &str) -> &'static [&'static str] {
    match registry {
        "feature" => &["placed_feature", "feature"],
        "placed_feature" => &["biome", "feature"],
        "structure" => &["structure_set"],
        "template_pool" => &["structure", "template_pool"],
        "processor_list" => &["template_pool"],
        "noise_settings" => &["dimension"],
        "dimension_type" => &["dimension"],
        "biome" => &["dimension"],
        _ => &[],
    }
}

/// `name` as 26.3 names it (what the report is keyed by).
fn named(name: &str) -> String {
    v26_3::RENAMED_FOLDERS
        .iter()
        .fold(name.to_owned(), |n, (old, new)| {
            n.replacen(&format!("/{old}/"), &format!("/{new}/"), 1)
        })
}

fn names(v: &Value, id: &str) -> bool {
    match v {
        Value::String(s) => s == id,
        Value::Array(a) => a.iter().any(|x| names(x, id)),
        Value::Object(o) => o.values().any(|x| names(x, id)),
        _ => false,
    }
}

/// Feature types 26.3 has not (and no composition of its features stands in for).
const GONE_FEATURES: [&str; 4] = [
    "dripstone_cluster",
    "forest_rock",
    "ice_spike",
    "pointed_dripstone",
];
/// Feature types that 26.3 reads a field of that the old ones had no field for: (type, field).
const NEW_FIELDS: [(&str, &str); 4] = [
    ("huge_fungus", "replaceable_blocks"),
    ("huge_red_mushroom", "can_place_on"),
    ("huge_brown_mushroom", "can_place_on"),
    ("large_dripstone", "replaceable_blocks"),
];

/// Why a feature, or a placed feature holding one, has no 26.3 form: it is (or holds, at any depth) a
/// feature of a type 26.3 writes as data or lacks, or one 26.3 reads a field of that it has none for.
fn unsupported(v: &Value) -> Option<String> {
    match v {
        Value::Array(a) => a.iter().find_map(unsupported),
        Value::Object(o) => {
            if let Some(t) = o.get("type").and_then(Value::as_str) {
                let t = t.strip_prefix("minecraft:").unwrap_or(t);
                let config = o.get("config").unwrap_or(v);
                let why = if features::REPLACED_FEATURES.contains(&t) {
                    Some("26.3 writes it as data".to_owned())
                } else if GONE_FEATURES.contains(&t) {
                    Some("26.3 has no such feature".to_owned())
                } else {
                    NEW_FIELDS
                        .iter()
                        .find(|(ty, field)| *ty == t && config.get(field).is_none())
                        .map(|(_, field)| {
                            format!("26.3 requires {field}, which the old code fixed in place")
                        })
                };
                if let Some(why) = why {
                    return Some(format!("feature {t} has no 26.3 form: {why}"));
                }
            }
            o.values().find_map(unsupported)
        }
        _ => None,
    }
}

/// `files` without the ones that have no 26.3 form ([`REPLACED_FEATURES`]: 26.3 writes those as data) and
/// those that name a file left out, each with its reason in `report.left_out`.
fn leave_out(files: &BTreeMap<String, Vec<u8>>, report: &mut Report) -> BTreeMap<String, Vec<u8>> {
    let mut kept = files.clone();
    let mut gone: Vec<(String, String)> = Vec::new();
    for (name, bytes) in files {
        let Some((registry @ ("feature" | "placed_feature"), id)) = defines(name) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
            continue;
        };
        if let Some(why) = unsupported(&v) {
            report.left_out.insert(named(name), why);
            kept.remove(name);
            gone.push((registry.into(), id));
        }
    }
    while let Some((registry, id)) = gone.pop() {
        let by: Vec<String> = kept
            .iter()
            .filter(|(n, _)| defines(n).is_some_and(|(r, _)| referrers(&registry).contains(&r)))
            .filter(|(_, b)| serde_json::from_slice::<Value>(b).is_ok_and(|v| names(&v, &id)))
            .map(|(n, _)| n.clone())
            .collect();
        for n in by {
            report
                .left_out
                .insert(named(&n), format!("it names {id}, which is left out"));
            kept.remove(&n);
            if let Some((r, i)) = defines(&n) {
                gone.push((r.to_owned(), i));
            }
        }
    }
    kept
}

/// `files` (path inside the jar to bytes, in the shape the `v1_*` modules leave) as 26.3 reads them.
pub(crate) fn finish(
    files: &BTreeMap<String, Vec<u8>>,
    report: &mut Report,
) -> BTreeMap<String, Vec<u8>> {
    let files = &leave_out(files, report);
    let (out, up) = v26_3::upgrade_pack(files);
    report.converted += up.upgraded.values().sum::<usize>();
    let notes: Vec<String> = up
        .lossy
        .iter()
        .map(|(w, n)| format!("not faithful ({n}x): {w}"))
        .chain(
            up.unknown
                .iter()
                .map(|(w, n)| format!("left as it is ({n}x): {w}")),
        )
        .collect();
    if !notes.is_empty() {
        report.partial.insert("world generation".into(), notes);
    }
    out
}

/// The old-version conversions of one world generation file (`name`, as it is named in 26.3's folders):
/// each module's changes, oldest first. The error says why the file has no 26.3 form.
pub(crate) fn convert(
    from: Version,
    name: &str,
    v: &mut Value,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let rest = name
        .strip_prefix("data/")
        .and_then(|r| r.split_once('/'))
        .map_or("", |(_, r)| r);
    let dimension_type = rest.starts_with("dimension_type/");
    if from < v1_19::VERSION && dimension_type {
        v1_19::dimension_type(v);
    }
    if from < v1_19_3::VERSION {
        if rest.starts_with("worldgen/structure/") {
            v1_19_3::structure(v, notes)?;
        } else if rest.starts_with("worldgen/biome/") {
            v1_19_3::biome(v);
        }
    }
    if from < v1_19::VERSION
        && rest.starts_with("worldgen/noise_settings/")
        && v["noise"].get("terrain_shaper").is_some()
    {
        return Err("a 1.18 noise settings file (terrain_shaper) has no 26.3 form".into());
    }
    if from < v1_19_4::VERSION && rest.starts_with("worldgen/biome/") {
        v1_19_4::biome(v);
    }
    if from < v1_21::VERSION {
        v1_21::flat_providers(v);
    }
    if from < v1_21_5::VERSION
        && (rest.starts_with("worldgen/configured_feature/")
            || rest.starts_with("worldgen/feature/"))
    {
        v1_21_5::tree_ground(v)?;
        v1_21_5::rule_based_provider(v);
    }
    if from < v1_21_11::VERSION && dimension_type {
        v1_21_11::dimension_type(v, name == "data/minecraft/dimension_type/the_end.json")?;
    }
    Ok(())
}
