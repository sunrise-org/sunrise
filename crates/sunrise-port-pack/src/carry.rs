//! Step 4, carry-over: a jar's `assets/` and `data/` into a folder content
//! mod (API 0.2) for local use. Files are copied, never code; recipes are
//! upgraded from 1.21.1 to 26.3, item models get their `items/` client
//! definitions, and each blockstate gets a vanilla template guessed from its
//! properties until the oracle's facts replace the guess.
use crate::{jar::JarInfo, oracle::Facts};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use sunrise_jar_carry::{
    v1_20_5::result_before_1_20_5,
    v1_21::renamed_in_1_21,
    v1_21_2::{minecraft_type, upgrade_recipe},
    v1_21_4::item_definition,
    v1_21_5::{upgrade_advancement, upgrade_loot},
    v1_21_9::renamed_assets,
};
pub use sunrise_jar_carry::{v1_21::old_layout, v1_21_9::renamed_ids};
use sunrise_mod_package::manifest::UNRESOLVED_BUILD;

/// What `check` and the report say of a jar made for 1.20 or older that is not carried.
pub const OLD_LAYOUT: &str =
    "Made for Minecraft 1.20 or older: Sunrise ports mods made for 1.21 and later.";

#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// Made for 1.20 or older ([`old_layout`]): its data files were carried under 1.21's
    /// folder names, their JSON as it was.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub old_layout: bool,
    /// Data files moved from a folder 1.21 renamed to its new name ([`renamed_in_1_21`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub folders_renamed: usize,
    pub copied: usize,
    /// Namespaces besides the mod id its content owns ([`extra_namespaces`]),
    /// listed in the manifest's `namespaces`.
    pub namespaces: Vec<String>,
    /// Files outside what a content mod may hold (other namespaces, vanilla
    /// data other than tags), kept in `outside/` for review.
    pub outside: Vec<String>,
    /// Files of the mod's own content the game would refuse, kept in
    /// `outside/` too, with why: a path vanilla does not read (upper case),
    /// JSON that does not parse.
    pub unreadable: BTreeMap<String, String>,
    pub recipes_upgraded: usize,
    pub loot_tables_upgraded: usize,
    /// Advancements whose criteria were rewritten ([`upgrade_advancement`]).
    pub advancements_upgraded: usize,
    /// Blocks whose jar has no loot table but drop themselves in the oracle:
    /// the mod registers that table in code, and carry-over writes it.
    pub loot_tables_added: usize,
    /// Worldgen and structure files (`data/<id>/worldgen/`, `structure/`).
    pub worldgen: usize,
    /// Recipes of a type that isn't a `minecraft:` serializer, moved to `outside/`: one
    /// unregistered type fails 26.3's whole data load, so a code mod that registers the type
    /// carries them back.
    pub recipes_custom: Vec<String>,
    /// Recipes whose result names its item as `item` ([`result_before_1_20_5`]), moved to
    /// `outside/`: 26.3 can't decode them and one such recipe fails the whole data load.
    #[serde(skip_serializing_if = "is_zero")]
    pub recipes_old_result: usize,
    /// Recipes whose result is one of the mod's own items that isn't declared (its block was
    /// left out), moved to `outside/`: vanilla refuses a recipe for an unknown item, and the
    /// game would craft air.
    pub recipes_unregistered: Vec<String>,
    /// Recipes whose NeoForge conditions don't pass (the oracle didn't load them), in `outside/`.
    pub recipes_off: Vec<String>,
    pub item_definitions_added: usize,
    /// Templates and properties came from the NeoForge oracle's facts, not
    /// from guesses.
    pub oracle: bool,
    /// Declared blocks and their templates.
    pub blocks: BTreeMap<String, String>,
    /// What a declared block's template does not reproduce (oracle only).
    pub differences: BTreeMap<String, Vec<String>>,
    /// Blocks left out, and why.
    pub blocks_unknown: BTreeMap<String, String>,
    pub items: usize,
    /// Equipment assets written from 1.21.1 armour materials.
    pub equipment: usize,
    /// Items left out, and why (oracle only).
    pub items_unknown: BTreeMap<String, String>,
    /// Convention (`c:`) tags the recipes use, filled in from the oracle.
    pub convention_tags: usize,
    /// Structure, placement and pool element types rewritten as vanilla's,
    /// and those left as they are.
    pub worldgen_types: crate::worldgen::Upgrade,
    /// The loader's convention biome tags the structures name, carried.
    pub convention_biome_tags: usize,
    /// The jar's version when it couldn't be read as semver: the manifest holds `0.0.0+unresolved.…`,
    /// which no dependency accepts, so it is set by hand before anything depends on the mod.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_unreadable: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The pack around a mod being carried.
pub struct Pack<'a> {
    /// The mods ported along, for the conditions of worldgen modifiers.
    pub loaded: &'a dyn Fn(&str) -> bool,
    /// Every mod of the pack by id, ported or not: their namespaces are theirs.
    pub mods: &'a dyn Fn(&str) -> bool,
    /// The pack's Minecraft version; empty when the jar is carried on its own.
    pub minecraft: &'a str,
}

/// A jar's version as the semver the manifest holds: a leading `<minecraft>-` dropped, an
/// omitted minor and patch padded. One that is still not semver becomes `0.0.0+unresolved.<it>`
/// with the characters outside `[0-9A-Za-z-.]` replaced by `-`, and the flag is false: dependency
/// resolution refuses such a placeholder against every requirement (`manifest::is_unresolved`).
fn manifest_version(jar: &str, minecraft: &str) -> (String, bool) {
    let trimmed = jar
        .strip_prefix(minecraft)
        .and_then(|rest| rest.strip_prefix('-'))
        .filter(|_| !minecraft.is_empty())
        .unwrap_or(jar);
    if let Ok(version) = sunrise_mod_package::manifest::parse_version(trimmed) {
        return (version.to_string(), true);
    }
    let build: Vec<String> = jar
        .split('.')
        .map(|part| {
            let part = part.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-");
            if part.is_empty() {
                "-".to_owned()
            } else {
                part
            }
        })
        .collect();
    let fallback = format!("0.0.0+{UNRESOLVED_BUILD}.{}", build.join("."));
    let readable = sunrise_mod_package::manifest::parse_version(&fallback).is_ok();
    (
        if readable {
            fallback
        } else {
            format!("0.0.0+{UNRESOLVED_BUILD}")
        },
        false,
    )
}

/// Vanilla blocks by their sorted property names.
const TEMPLATES: &[(&str, &str)] = &[
    ("", "minecraft:stone"),
    ("axis", "minecraft:oak_log"),
    ("type,waterlogged", "minecraft:oak_slab"),
    ("facing,half,shape,waterlogged", "minecraft:oak_stairs"),
    ("facing,half,hinge,open,powered", "minecraft:oak_door"),
    (
        "facing,half,open,powered,waterlogged",
        "minecraft:oak_trapdoor",
    ),
    ("east,north,south,waterlogged,west", "minecraft:oak_fence"),
    ("east,north,south,waterlogged,west", "minecraft:glass_pane"),
    (
        "east,north,south,up,waterlogged,west",
        "minecraft:cobblestone_wall",
    ),
    ("facing,in_wall,open,powered", "minecraft:oak_fence_gate"),
    ("face,facing,powered", "minecraft:oak_button"),
    ("powered", "minecraft:oak_pressure_plate"),
    ("facing", "minecraft:carved_pumpkin"),
    ("facing,lit", "minecraft:furnace"),
    ("lit", "minecraft:redstone_lamp"),
    ("waterlogged", "minecraft:chain"),
    ("age", "minecraft:wheat"),
    ("distance,persistent,waterlogged", "minecraft:oak_leaves"),
    ("stage", "minecraft:oak_sapling"),
];

/// A guess without the oracle: the template whose properties include the
/// blockstate's with the fewest left over (a blockstate may leave out what
/// its models ignore, such as `powered` or `waterlogged`), the block's name
/// breaking ties (`_pane`, `_gate`, `_trapdoor`).
pub fn template(name: &str, properties: &BTreeSet<String>) -> Option<&'static str> {
    let fits = TEMPLATES.iter().filter_map(|(k, t)| {
        let have: BTreeSet<&str> = k.split(',').filter(|p| !p.is_empty()).collect();
        properties
            .iter()
            .all(|p| have.contains(p.as_str()))
            .then(|| (have.len() - properties.len(), *t))
    });
    let hint = |t: &str| {
        let kind = t.rsplit('_').next().unwrap_or(t);
        !name.ends_with(&format!("_{kind}"))
    };
    fits.min_by_key(|&(extra, t)| (extra, hint(t)))
        .map(|(_, t)| t)
}

/// [`template`] for a blockstate file. A wall's sides are `none`, `low` or
/// `tall`; sides and `up` that are `true` or `false` are a vine's (Chipped's
/// vines), which the names alone take for a wall.
pub fn block_template(name: &str, blockstate: &Value) -> Option<&'static str> {
    let t = template(name, &properties(blockstate))?;
    let boolean = ["north", "east", "south", "west"]
        .iter()
        .flat_map(|side| values(blockstate, side))
        .any(|v| v == "true" || v == "false");
    Some(if t == "minecraft:cobblestone_wall" && boolean {
        "minecraft:vine"
    } else {
        t
    })
}

/// The values a blockstate file tests a property for.
fn values(blockstate: &Value, property: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for key in blockstate["variants"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
    {
        for pair in key.split(',') {
            if let Some((k, v)) = pair.split_once('=')
                && k == property
            {
                out.insert(v.to_owned());
            }
        }
    }
    for part in blockstate["multipart"].as_array().into_iter().flatten() {
        let when = &part["when"];
        let mut conditions: Vec<&Value> = vec![when];
        for or in ["OR", "AND"] {
            conditions.extend(when[or].as_array().into_iter().flatten());
        }
        for v in conditions.iter().filter_map(|c| c[property].as_str()) {
            out.extend(v.trim_start_matches('!').split('|').map(str::to_owned));
        }
    }
    out
}

/// The property names a blockstate file uses.
pub fn properties(blockstate: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |pairs: &str| {
        for pair in pairs.split(',').filter(|p| !p.is_empty()) {
            out.insert(pair.split('=').next().unwrap_or(pair).to_owned());
        }
    };
    for key in blockstate["variants"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
    {
        add(key);
    }
    for part in blockstate["multipart"].as_array().into_iter().flatten() {
        let when = &part["when"];
        let mut conditions: Vec<&Value> = vec![when];
        for or in ["OR", "AND"] {
            conditions.extend(when[or].as_array().into_iter().flatten());
        }
        for c in conditions {
            for (k, _) in c.as_object().into_iter().flatten() {
                if k != "OR" && k != "AND" {
                    out.insert(k.clone());
                }
            }
        }
    }
    out
}

/// A jar entry's root (`assets` or `data`), namespace and the rest, for
/// the files a content mod may carry.
fn split(name: &str) -> Option<(&str, &str, &str)> {
    let mut parts = name.splitn(3, '/');
    let (root, ns, rest) = (parts.next()?, parts.next()?, parts.next()?);
    let carried = (root == "assets" || root == "data") && !rest.is_empty() && !name.ends_with('/');
    carried.then_some((root, ns, rest))
}

/// Additions to vanilla and convention tags, which every mod may hold.
fn shared_tag(root: &str, ns: &str, rest: &str) -> bool {
    root == "data" && (ns == "minecraft" || ns == "c") && rest.starts_with("tags/")
}

/// Sources a mod adds to vanilla's atlases, which the game appends to vanilla's as a reload does.
fn shared_atlas(root: &str, ns: &str, rest: &str) -> bool {
    root == "assets" && ns == "minecraft" && rest.starts_with("atlases/") && rest.ends_with(".json")
}

/// Where a jar entry goes: `Some(true)` inside the content mod (its own
/// namespaces, additions to vanilla and convention tags and to vanilla's
/// atlases), `Some(false)` to `outside/`, `None` not carried (code, metadata).
fn place(name: &str, owned: &[&str]) -> Option<bool> {
    let (root, ns, rest) = split(name)?;
    Some(owned.contains(&ns) || shared_tag(root, ns, rest) || shared_atlas(root, ns, rest))
}

/// Namespaces no carried mod claims: vanilla's, the convention tags', the
/// game's own and the loaders'.
const NOT_CLAIMED: [&str; 6] = ["minecraft", "c", "sunrise", "forge", "neoforge", "fabric"];

/// The namespaces besides `id` a mod's content owns. Some mods ship their
/// files under other names than their id (Towns and Towers, `t_and_t`,
/// under `kaisyn` and `towns_and_towers`); others ship files for mods they
/// support (`wares`, `morevillagers`) or configure (`cristellib`). A
/// namespace is the mod's when its own files (its id's, its tag additions
/// and the namespaces already claimed) name ids in it, and no mod of the
/// pack (`pack_mod`) has it as its id.
fn extra_namespaces(
    zip: &mut crate::zip_intake::Archive<fs::File>,
    id: &str,
    pack_mod: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut candidates = BTreeSet::new();
    for name in zip.file_names().filter_map(Result::ok) {
        // Tags alone (Farmer's Delight's `create:brittle`) add to another mod's tags: no claim,
        // or two such mods would clash over a namespace neither owns.
        if let Some((root, ns, rest)) = split(&name)
            && ns != id
            && !(root == "data" && rest.starts_with("tags/"))
            && !NOT_CLAIMED.contains(&ns)
            && !pack_mod(ns)
        {
            candidates.insert(ns.to_owned());
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    // The JSON files that could be the mod's, by namespace ("" for tag additions).
    let mut texts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut budget = crate::entry::Budget::archive();
    for i in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(i) else {
            continue;
        };
        let Ok(name) = entry.name().map(|n| n.into_owned()) else {
            continue;
        };
        let Some((root, ns, rest)) = split(&name) else {
            continue;
        };
        let ns = match () {
            _ if shared_tag(root, ns, rest) => String::new(),
            _ if ns == id || candidates.contains(ns) => ns.to_owned(),
            _ => continue,
        };
        if !name.ends_with(".json") {
            continue;
        }
        let declared = entry.size();
        // Too large or past the jar's ceiling: left out, as an unreadable file is.
        if let Ok(bytes) = budget.read(&mut entry, declared, crate::entry::MAX_TEXT) {
            texts.push((ns, bytes));
        }
    }
    let mut owned: BTreeSet<String> = [String::new(), id.to_owned()].into();
    let mut claimed = Vec::new();
    loop {
        let named = candidates.iter().find(|ns| {
            let (id, tag) = (format!("\"{ns}:"), format!("\"#{ns}:"));
            texts.iter().any(|(owner, text)| {
                owned.contains(owner)
                    && (contains(text, id.as_bytes()) || contains(text, tag.as_bytes()))
            })
        });
        let Some(ns) = named.cloned() else {
            break;
        };
        candidates.remove(&ns);
        owned.insert(ns.clone());
        claimed.push(ns);
    }
    claimed.sort();
    claimed
}

/// The namespaces besides `id` the mod in `jar` would own ([`extra_namespaces`]), for the
/// pack to find the ones several mods claim.
pub fn namespaces_claimed(
    jar: &Path,
    id: &str,
    pack_mod: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let file = fs::File::open(jar).map_err(|e| format!("{}: {e}", jar.display()))?;
    let mut zip = crate::zip_intake::open(file).map_err(|e| format!("{}: {e}", jar.display()))?;
    Ok(extra_namespaces(&mut zip, id, pack_mod))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Why the game would refuse a file of the mod's own content, if it would.
/// Vanilla skips such files one by one (an invalid resource path, a data
/// file that does not parse); Sunrise's content loader refuses the whole
/// set, so they stay out of the carry.
fn unreadable(name: &str, bytes: &mut Vec<u8>) -> Option<String> {
    if let Err(e) = sunrise_mod_package::content::check_path(name) {
        return Some(e);
    }
    if !(name.ends_with(".json") || name.ends_with(".mcmeta")) {
        return None;
    }
    // A byte-order mark: Sunrise's JSON readers take the file without it.
    if bytes.starts_with(b"\xEF\xBB\xBF") {
        bytes.drain(..3);
    }
    let mut value: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        // Minecraft reads data files with Gson's lenient reader, which skips
        // comments: YUNG's pools have them. The carry is plain JSON.
        Err(e) => match serde_json::from_slice::<Value>(
            &sunrise_mod_package::content::without_comments(bytes),
        ) {
            Ok(v) => {
                *bytes = serde_json::to_vec_pretty(&v).expect("a parsed value serializes");
                v
            }
            Err(_) => return Some(format!("does not parse as JSON: {e}")),
        },
    };
    // A vanilla or convention tag that replaces is kept: the game honours it
    // as a data pack's, with a warning (docs/modding/src/how-to/content-mods.md). A tag of the mod's own
    // that replaces: no pack before it defines the tag, so it is the same tag
    // added to (Towns and Towers' biome tags).
    let shared_tag = name.starts_with("data/minecraft/tags/") || name.starts_with("data/c/tags/");
    let own_tag = !shared_tag && name.starts_with("data/") && name.contains("/tags/");
    if own_tag && let Some(o) = value.as_object_mut().filter(|o| o.contains_key("replace")) {
        o.remove("replace");
        *bytes = serde_json::to_vec_pretty(&value).expect("a parsed value serializes");
    }
    None
}

/// Item models another item's overrides reach: looks, not items; models that only reach each other stay items.
fn variant_models(overrides: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let targets: BTreeSet<&String> = overrides.values().flatten().collect();
    let mut todo: Vec<&String> = overrides.keys().filter(|m| !targets.contains(m)).collect();
    let mut variants = BTreeSet::new();
    while let Some(m) = todo.pop() {
        for target in overrides.get(m).into_iter().flatten() {
            if variants.insert(target.clone()) {
                todo.push(target);
            }
        }
    }
    variants
}

/// Carries `jar` over into `out/carry/`. With the oracle's `facts`, blocks
/// and items are the ones the mod registers, with the templates and numbers
/// the facts give; `allowed` says which vanilla blocks the game has;
/// `pack` which mods the pack holds and ports along.
pub fn carry(
    jar: &Path,
    info: &JarInfo,
    out: &Path,
    facts: Option<&Facts>,
    allowed: &dyn Fn(&str) -> bool,
    pack: &Pack,
    conventions: &BTreeMap<String, Value>,
) -> Result<Report, String> {
    let loaded = pack.loaded;
    let id = &info.mod_id;
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(format!(
            "mod id {id:?} is not [a-z0-9_]{{1,64}}: rename it before carrying over"
        ));
    }
    let file = fs::File::open(jar).map_err(|e| format!("{}: {e}", jar.display()))?;
    let mut zip = crate::zip_intake::open(file).map_err(|e| format!("{}: {e}", jar.display()))?;
    // The previous harness verdict describes the content we are about to replace.
    let verdict = out.join("harness/result.json");
    if let Err(e) = fs::remove_file(&verdict)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!("{}: {e}", verdict.display()));
    }
    let (inside, outside) = (out.join("carry"), out.join("outside"));
    let _ = fs::remove_dir_all(&inside);
    let _ = fs::remove_dir_all(&outside);
    let mut report = Report::default();
    let names: Vec<String> = zip
        .file_names()
        .map(|name| name.map(|name| name.into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", jar.display()))?;
    // A 1.20 jar's data goes under 1.21's folder names. A file the jar also holds under
    // the new name keeps it, and the plural copy stays where it was, unread as in a 1.21 jar.
    let old = old_layout(&names);
    report.old_layout = old;
    let present: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let rename =
        |name: &str| renamed_in_1_21(name).filter(|new| old && !present.contains(new.as_str()));
    let mut blockstates: BTreeMap<String, Value> = BTreeMap::new();
    let mut item_models = BTreeSet::new();
    let mut item_model_json: BTreeMap<String, Value> = BTreeMap::new();
    // Models another item model's `overrides` switch to (trim looks, a bow's pull): variants, not items.
    let mut model_overrides: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut convention = BTreeSet::new();
    let mut block_loot = BTreeSet::new();
    let mut biome_conventions = BTreeSet::new();
    let set_tags = crate::worldgen::structure_set_tags(&mut zip);
    let processor_data = crate::processors::ProcessorData::read(&mut zip);
    report.namespaces = extra_namespaces(&mut zip, id, pack.mods);
    let owned: Vec<&str> = std::iter::once(id.as_str())
        .chain(report.namespaces.iter().map(String::as_str))
        .collect();
    let mut budget = crate::entry::Budget::archive();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?.into_owned();
        let (name, renamed) = match rename(&name) {
            Some(new) => (new, true),
            None => (name, false),
        };
        let Some(keep) = place(&name, &owned) else {
            continue;
        };
        // `..` or an empty part escapes on every platform; `\` or `:` (a drive or
        // a separator) escapes on Windows.
        if name.split('/').any(|p| p == ".." || p.is_empty()) || name.contains(['\\', ':']) {
            continue;
        }
        report.folders_renamed += usize::from(renamed);
        let declared = entry.size();
        let mut bytes = budget
            .read(&mut entry, declared, crate::entry::MAX_FILE)
            .map_err(|e| format!("{name}: {e}"))?;
        let unreadable = if keep {
            unreadable(&name, &mut bytes)
        } else {
            None
        };
        let off = keep && recipe_off(&name, &bytes, facts, loaded);
        if off {
            report.recipes_off.push(name.clone());
        }
        let broken = if keep && !off {
            recipe_broken(&name, &bytes)
        } else {
            None
        };
        match broken {
            Some(Broken::CustomType) => report.recipes_custom.push(name.clone()),
            Some(Broken::OldResult) => report.recipes_old_result += 1,
            None => {}
        }
        let keep = keep && unreadable.is_none() && !off && broken.is_none();
        if let Some(why) = unreadable {
            report.unreadable.insert(name.clone(), why);
        }
        let dest = if keep {
            report.copied += 1;
            inside.join(&name)
        } else {
            report.outside.push(name.clone());
            outside.join(&name)
        };
        if keep {
            // The path in one of the mod's own namespaces; "" for tag additions.
            let (ns, rel) = match split(&name) {
                Some((_, ns, rest)) if owned.contains(&ns) => (ns, rest),
                _ => ("", ""),
            };
            // Blocks and items are declared under the mod id only.
            let own = ns == id;
            if name.starts_with("data/")
                && (rel.starts_with("worldgen/") || rel.starts_with("structure/"))
            {
                report.worldgen += 1;
            }
            if name.starts_with("assets/")
                && (rel.starts_with("models/") || rel.starts_with("blockstates/"))
                && name.ends_with(".json")
                && let Ok(mut model) = serde_json::from_slice::<Value>(&bytes)
                && renamed_assets(&mut model)
            {
                bytes = serde_json::to_vec_pretty(&model).unwrap_or(bytes);
            }
            if rel.starts_with("recipe/") && name.starts_with("data/") {
                if let Ok(mut recipe) = serde_json::from_slice::<Value>(&bytes) {
                    tags_used(&recipe, &mut convention);
                    let renamed = renamed_ids(&mut recipe);
                    // Kept, so its conditions passed (`recipe_off`): 26.3 has no use for them.
                    if recipe["type"].as_str().is_some_and(minecraft_type) {
                        recipe
                            .as_object_mut()
                            .map(|o| o.remove("neoforge:conditions"));
                    }
                    // The game looks serializers up by their full id.
                    let qualified = match recipe["type"].as_str() {
                        Some(t) if !t.contains(':') => {
                            recipe["type"] = Value::from(format!("minecraft:{t}"));
                            true
                        }
                        _ => false,
                    };
                    let upgraded = upgrade_recipe(&mut recipe);
                    report.recipes_upgraded += usize::from(upgraded);
                    if upgraded || renamed || qualified {
                        bytes = serde_json::to_vec_pretty(&recipe).unwrap_or(bytes);
                    }
                }
            } else if let Some(kind) = rel
                .strip_prefix("worldgen/")
                .and_then(|r| r.split_once('/'))
                .map(|(kind, _)| kind)
                .filter(|_| name.starts_with("data/") && name.ends_with(".json"))
            {
                if let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) {
                    if kind == "structure" {
                        crate::worldgen::convention_tags(&v["biomes"], &mut biome_conventions);
                    }
                    let types = &mut report.worldgen_types;
                    let carried = crate::processors::carry(
                        kind,
                        &mut v,
                        &processor_data,
                        &mut types.processors_carried,
                    );
                    let changed =
                        crate::worldgen::upgrade(kind, &mut v, types, &set_tags) || carried;
                    if changed {
                        bytes = serde_json::to_vec_pretty(&v).unwrap_or(bytes);
                    }
                }
            } else if let Some(path) = rel
                .strip_prefix("lithostitched/worldgen_modifier/")
                .filter(|_| name.starts_with("data/") && name.ends_with(".json"))
            {
                // Additions to other sets and pools, as files the game merges.
                let modifier = serde_json::from_slice::<Value>(&bytes).ok();
                let types = &mut report.worldgen_types;
                let modifier =
                    modifier.and_then(|v| crate::lithostitched::modifier(&v, loaded, types));
                if let Some(("biome_modifier", file)) = &modifier {
                    let to = format!("data/{id}/neoforge/biome_modifier/lithostitched/{path}");
                    write(
                        &inside.join(to),
                        &serde_json::to_vec_pretty(file).unwrap_or_default(),
                    )?;
                } else if let Some((kind, mut added)) = modifier {
                    crate::processors::carry(
                        kind,
                        &mut added,
                        &processor_data,
                        &mut types.processors_carried,
                    );
                    crate::worldgen::upgrade(kind, &mut added, types, &set_tags);
                    let to = format!(
                        "data/{id}/worldgen/{kind}/{}/{path}",
                        crate::worldgen::ADDED
                    );
                    write(
                        &inside.join(to),
                        &serde_json::to_vec_pretty(&added).unwrap_or_default(),
                    )?;
                }
            } else if rel.starts_with("trial_spawner/")
                && name.starts_with("data/")
                && name.ends_with(".json")
            {
                // Trial spawner configs (Moog's arenas): their mobs' NBT.
                if let Ok(mut config) = serde_json::from_slice::<Value>(&bytes)
                    && crate::processors::upgrade_trial_spawner(&mut config)
                {
                    bytes = serde_json::to_vec_pretty(&config).unwrap_or(bytes);
                }
            } else if rel.starts_with("tags/worldgen/biome/") && name.starts_with("data/") {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    crate::worldgen::convention_tags(&v, &mut biome_conventions);
                }
            } else if rel.starts_with("advancement/")
                && name.starts_with("data/")
                && name.ends_with(".json")
            {
                if let Ok(mut advancement) = serde_json::from_slice::<Value>(&bytes)
                    && upgrade_advancement(&mut advancement)
                {
                    report.advancements_upgraded += 1;
                    bytes = serde_json::to_vec_pretty(&advancement).unwrap_or(bytes);
                }
            } else if rel.starts_with("loot_table/") && name.starts_with("data/") {
                if let Some(b) = rel
                    .strip_prefix("loot_table/blocks/")
                    .and_then(|b| b.strip_suffix(".json"))
                    .filter(|_| own)
                {
                    block_loot.insert(b.to_owned());
                }
                if let Ok(mut table) = serde_json::from_slice::<Value>(&bytes) {
                    let before = table.clone();
                    upgrade_loot(&mut table);
                    renamed_ids(&mut table);
                    if table != before {
                        report.loot_tables_upgraded += 1;
                        bytes = serde_json::to_vec_pretty(&table).unwrap_or(bytes);
                    }
                }
            } else if let Some(b) = rel
                .strip_prefix("blockstates/")
                .and_then(|b| b.strip_suffix(".json"))
                .filter(|_| own)
            {
                if let Ok(v) = serde_json::from_slice(&bytes) {
                    blockstates.insert(b.to_owned(), v);
                }
            } else if let Some(m) = rel
                .strip_prefix("models/item/")
                .and_then(|m| m.strip_suffix(".json"))
                .filter(|_| own)
            {
                item_models.insert(m.to_owned());
                let model: Value = serde_json::from_slice(&bytes).unwrap_or_default();
                item_model_json.insert(m.to_owned(), model.clone());
                for o in model["overrides"].as_array().into_iter().flatten() {
                    // A target without a namespace is vanilla's, not the mod's.
                    let target = o["model"].as_str().and_then(|t| t.split_once(':'));
                    if let Some(v) = target
                        .filter(|(ns, _)| *ns == id)
                        .and_then(|(_, path)| path.strip_prefix("item/"))
                        .filter(|v| *v != m)
                    {
                        model_overrides
                            .entry(m.to_owned())
                            .or_default()
                            .insert(v.to_owned());
                    }
                }
            }
        }
        write(&dest, &bytes)?;
    }
    // Entries the mod adds to other structure sets in Java code, for the
    // structures it has.
    for (file, set, entries) in crate::legacy_structure_mods::ctov::code_set_entries(id) {
        let entries: Vec<Value> = entries
            .into_iter()
            .filter(|(s, _)| {
                s.split_once(':').is_some_and(|(ns, path)| {
                    inside
                        .join(format!("data/{ns}/worldgen/structure/{path}.json"))
                        .exists()
                })
            })
            .map(|(structure, weight)| json!({"structure": structure, "weight": weight}))
            .collect();
        if entries.is_empty() {
            continue;
        }
        let added = &mut report.worldgen_types.added_to;
        *added.entry(set.to_owned()).or_default() += entries.len();
        let to = format!(
            "data/{id}/worldgen/structure_set/{}/{file}.json",
            crate::worldgen::ADDED
        );
        let v = json!({"sunrise:add_to": set, "structures": entries});
        write(
            &inside.join(to),
            &serde_json::to_vec_pretty(&v).unwrap_or_default(),
        )?;
    }
    let variants = variant_models(&model_overrides);
    let registered = |m: &str| facts.is_some_and(|f| f.items.contains_key(&format!("{id}:{m}")));
    item_models.retain(|m| !variants.contains(m) || registered(m));
    // 1.21.4 moved item models behind `items/<name>.json` definitions.
    for m in &item_models {
        let def = inside.join(format!("assets/{id}/items/{m}.json"));
        if !def.exists() {
            let definition = item_definition(&format!("{id}:item/{m}"), &item_model_json[m]);
            write(
                &def,
                &serde_json::to_vec_pretty(&definition.json).unwrap_or_default(),
            )?;
            report.item_definitions_added += 1;
        }
    }
    // The loader's convention biome tags the structures and their tags name
    // (NeoForge's `c:is_plains`...): the game has no loader, so they come along.
    for tag in crate::worldgen::with_included(&biome_conventions, conventions) {
        let file = inside.join(format!("data/c/tags/worldgen/biome/{tag}.json"));
        if !file.exists() {
            write(
                &file,
                &serde_json::to_vec_pretty(&conventions[&tag]).unwrap_or_default(),
            )?;
            report.convention_biome_tags += 1;
        }
    }
    let decl = inside.join(format!("data/{id}/sunrise"));
    let write_decl = |kind: &str, name: &str, v: &Value| {
        let text = serde_json::to_vec_pretty(v).unwrap_or_default();
        write(&decl.join(format!("{kind}/{name}.json")), &text)
    };
    if let Some(facts) = facts {
        report.oracle = true;
        let prefix = format!("{id}:");
        let mut declared = BTreeSet::new();
        for (full, block) in facts.blocks.range(prefix.clone()..) {
            let Some(b) = full.strip_prefix(&prefix) else {
                break;
            };
            let Some(choice) = facts.template(full, allowed) else {
                let props: Vec<&str> = block.properties.keys().map(String::as_str).collect();
                let why = format!(
                    "no vanilla {} with properties [{}]",
                    block.vanilla_class().rsplit('.').next().unwrap_or(""),
                    props.join(", ")
                );
                report.blocks_unknown.insert(b.to_owned(), why);
                continue;
            };
            let mut v = json!({"template": choice.template, "properties": choice.properties});
            if block.item == "minecraft:air" {
                v["item"] = json!(false);
            } else if block.item != *full {
                v["item"] = json!(false);
                report
                    .differences
                    .entry(b.to_owned())
                    .or_default()
                    .push(format!("its item is {}", block.item));
            } else {
                declared.insert(full.clone());
                let drop = (!block_loot.contains(b))
                    .then(|| block.drops_itself(full))
                    .flatten();
                if let Some(drop) = drop {
                    let mut entry = json!({"type": "minecraft:item", "name": full});
                    if let crate::oracle::SelfDrop::When(property, value) = drop {
                        entry["condition"] = json!({
                            "type": "minecraft:match_block",
                            "blocks": full,
                            "state": {property: value}
                        });
                    }
                    let table = json!({
                        "type": "minecraft:block",
                        "pools": [{
                            "condition": {"type": "minecraft:survives_explosion"},
                            "entries": [entry],
                            "rolls": 1
                        }],
                        "random_sequence": format!("{id}:blocks/{b}")
                    });
                    let file = inside.join(format!("data/{id}/loot_table/blocks/{b}.json"));
                    write(
                        &file,
                        &serde_json::to_vec_pretty(&table).unwrap_or_default(),
                    )?;
                    report.loot_tables_added += 1;
                }
            }
            write_decl("block", b, &v)?;
            report.blocks.insert(b.to_owned(), choice.template);
            if !choice.differences.is_empty() {
                report
                    .differences
                    .entry(b.to_owned())
                    .or_default()
                    .extend(choice.differences);
            }
        }
        for (full, item) in facts.items.range(prefix.clone()..) {
            let Some(name) = full.strip_prefix(&prefix) else {
                break;
            };
            if declared.contains(full) {
                continue;
            }
            // The block it places must be carried: a vanilla one or one of this mod's declared ones.
            if item.block.as_ref().is_some_and(|b| {
                !b.starts_with("minecraft:")
                    && !b
                        .strip_prefix(&prefix)
                        .is_some_and(|b| report.blocks.contains_key(b))
            }) {
                report
                    .items_unknown
                    .insert(name.to_owned(), "its block is left out".into());
                continue;
            }
            match facts.item(full, &owned) {
                Ok((v, differences)) => {
                    write_decl("item", name, &v)?;
                    report.items += 1;
                    if !differences.is_empty() {
                        report.differences.insert(name.to_owned(), differences);
                    }
                }
                Err(e) => {
                    report.items_unknown.insert(name.to_owned(), e);
                }
            }
        }
        // 26.3 draws worn armour from an equipment asset per material, in the mod's own namespaces.
        let mut materials = BTreeSet::new();
        for (full, item) in facts.items.range(prefix.clone()..) {
            if !full.starts_with(&prefix) {
                break;
            }
            let Some(armor) = &item.armor else { continue };
            let Some((ns, path)) = armor.material.split_once(':') else {
                continue;
            };
            if !owned.contains(&ns) || !materials.insert(armor.material.clone()) {
                continue;
            }
            let Some((asset, copies)) = armor.equipment() else {
                continue;
            };
            for (from, to) in copies {
                if let Ok(bytes) = fs::read(inside.join(&from)) {
                    write(&inside.join(to), &bytes)?;
                }
            }
            let text = serde_json::to_vec_pretty(&asset).unwrap_or_default();
            write(
                &inside.join(format!("assets/{ns}/equipment/{path}.json")),
                &text,
            )?;
            report.equipment += 1;
        }
        // Convention tags are NeoForge's and the pack's: the recipes get the
        // members the oracle saw, those of vanilla and of this mod.
        for tag in &convention {
            let Some(path) = tag.strip_prefix("c:") else {
                continue;
            };
            let file = inside.join(format!("data/c/tags/item/{path}.json"));
            if file.exists() {
                continue;
            }
            if let Some(members) = facts.tag_members("item", tag, id) {
                let v = json!({"values": members});
                write(&file, &serde_json::to_vec_pretty(&v).unwrap_or_default())?;
                report.convention_tags += 1;
            }
        }
    } else {
        for (b, state) in &blockstates {
            match block_template(b, state) {
                Some(t) => {
                    write_decl("block", b, &json!({"template": t}))?;
                    report.blocks.insert(b.clone(), t.to_owned());
                }
                None => {
                    let props: Vec<String> = properties(state).into_iter().collect();
                    let why = format!("no template for properties [{}]", props.join(", "));
                    report.blocks_unknown.insert(b.clone(), why);
                }
            }
        }
        // Without the oracle's classes an armour piece is known by its vanilla armour tag:
        // worn in its slot, one to a stack.
        let armor = tagged_armor(&inside);
        for m in item_models.iter().filter(|m| !blockstates.contains_key(*m)) {
            let mut v = json!({"template": "minecraft:stick"});
            if let Some(slot) = armor.get(&format!("{id}:{m}")) {
                v["max_stack_size"] = json!(1);
                v["components"] = json!({"minecraft:equippable": {"slot": slot}});
            }
            write_decl("item", m, &v)?;
            report.items += 1;
        }
    }
    let owned: Vec<String> = owned.iter().map(|n| n.to_string()).collect();
    let owned: Vec<&str> = owned.iter().map(String::as_str).collect();
    unregistered_recipes(&inside, &outside, id, &owned, &mut report)?;
    let q = |s: &str| toml::Value::String(s.to_owned()).to_string();
    let name = if info.name.is_empty() { id } else { &info.name };
    let (version, readable) = manifest_version(&info.version, pack.minecraft);
    if !readable {
        report.version_unreadable = Some(info.version.clone());
    }
    let mut manifest = format!(
        "# Carried over from {jar} by sunrise-port-pack, for local use only.\n# Licence: {license}\n# Jar version: {jar_version}\nid = {}\nname = {}\nversion = {}\napi = \"0.2\"\nside = \"both\"\ncapabilities = [\"registries\"]\n",
        q(id),
        q(name),
        q(&version),
        // In a `#` comment: a line break from the jar would end it and write keys of its own.
        jar = jar
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .replace(|c: char| c.is_control(), " "),
        jar_version = info.version.replace(|c: char| c.is_control(), " "),
        license = if info.license.is_empty() {
            "not stated".to_owned()
        } else {
            info.license.replace(|c: char| c.is_control(), " ")
        },
    );
    if !report.namespaces.is_empty() {
        let list: Vec<String> = report.namespaces.iter().map(|n| q(n)).collect();
        manifest.push_str(&format!("namespaces = [{}]\n", list.join(", ")));
    }
    write(&inside.join("sunrise-mod.toml"), manifest.as_bytes())?;
    write(
        &out.join("carry-report.json"),
        &serde_json::to_vec_pretty(&report).unwrap_or_default(),
    )?;
    Ok(report)
}

/// A recipe of the mod's whose `neoforge:conditions` fail, so NeoForge never loads it: with the
/// oracle, one it didn't load (a mod's own conditions, such as config flags, are only known
/// there); without, NeoForge's own conditions read as the pack ports mods along.
fn recipe_off(
    name: &str,
    bytes: &[u8],
    facts: Option<&Facts>,
    loaded: &dyn Fn(&str) -> bool,
) -> bool {
    let Some(("data", ns, rest)) = split(name) else {
        return false;
    };
    let Some(path) = rest
        .strip_prefix("recipe/")
        .and_then(|r| r.strip_suffix(".json"))
    else {
        return false;
    };
    let Ok(recipe) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if recipe.get("neoforge:conditions").is_none() {
        return false;
    }
    let prefix = format!("{ns}:");
    let ran = |f: &&Facts| {
        f.recipes
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
    };
    match facts.filter(ran) {
        Some(f) => !f.recipes.contains_key(&format!("{prefix}{path}")),
        None => !crate::lithostitched::conditions_pass(&recipe, loaded),
    }
}

/// Why 26.3 can't decode a recipe file ([`recipe_broken`]).
#[derive(Clone, Copy)]
enum Broken {
    CustomType,
    OldResult,
}

/// Whether `name` is a recipe file 26.3 can't decode: a `type` that isn't a `minecraft`
/// serializer (or has none), or a result before 1.20.5. Run after [`recipe_off`], so a recipe
/// whose own conditions fail is already out; one whose conditions pass is still broken. A
/// recipe that doesn't parse isn't this: it is [`Report::unreadable`].
fn recipe_broken(name: &str, bytes: &[u8]) -> Option<Broken> {
    let Some(("data", _, rest)) = split(name) else {
        return None;
    };
    if !rest.starts_with("recipe/") || !rest.ends_with(".json") {
        return None;
    }
    let recipe = serde_json::from_slice::<Value>(bytes).ok()?;
    if !recipe["type"].as_str().is_some_and(minecraft_type) {
        Some(Broken::CustomType)
    } else if result_before_1_20_5(&recipe) {
        Some(Broken::OldResult)
    } else {
        None
    }
}

/// The item a recipe makes: `result.id` (1.21 and later), `result.item` or a bare id.
fn recipe_result(recipe: &Value) -> Option<&str> {
    let r = &recipe["result"];
    r.as_str()
        .or_else(|| r["id"].as_str())
        .or_else(|| r["item"].as_str())
}

/// Moves the recipes whose result is an undeclared item of the mod's own namespaces from
/// `inside` to `outside` ([`Report::recipes_unregistered`]). The declared items are the blocks
/// with their item and the items under `data/<id>/sunrise/`.
fn unregistered_recipes(
    inside: &Path,
    outside: &Path,
    id: &str,
    owned: &[&str],
    report: &mut Report,
) -> Result<(), String> {
    let decl = inside.join(format!("data/{id}/sunrise"));
    let mut declared = BTreeSet::new();
    for kind in ["block", "item"] {
        for f in fs::read_dir(decl.join(kind))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = f.path();
            let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            let has_item = kind == "item"
                || fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_none_or(|v| v["item"] != json!(false));
            if has_item {
                declared.insert(format!("{id}:{name}"));
            }
        }
    }
    for ns in owned {
        let dir = inside.join(format!("data/{ns}/recipe"));
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for f in fs::read_dir(&d).into_iter().flatten().flatten() {
                let path = f.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let Some(recipe) = fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                else {
                    continue;
                };
                let Some(result) = recipe_result(&recipe) else {
                    continue;
                };
                let unknown = result
                    .split_once(':')
                    .is_some_and(|(n, _)| owned.contains(&n) && !declared.contains(result));
                if !unknown {
                    continue;
                }
                let rel = path.strip_prefix(inside).map_err(|e| e.to_string())?;
                let to = outside.join(rel);
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                fs::rename(&path, &to).map_err(|e| format!("{}: {e}", to.display()))?;
                report.copied = report.copied.saturating_sub(1);
                report
                    .recipes_unregistered
                    .push(rel.to_string_lossy().into_owned());
            }
        }
    }
    report.recipes_unregistered.sort();
    Ok(())
}

/// The items the carried vanilla armour tags (`minecraft:head_armor`...) name, `#tag`s
/// followed through the carried item tags, with the equipment slot each is worn in.
fn tagged_armor(inside: &Path) -> BTreeMap<String, &'static str> {
    fn members(inside: &Path, tag: &str, depth: u8, out: &mut Vec<String>) {
        let Some((ns, path)) = tag.split_once(':') else {
            return;
        };
        let v: Value = fs::read(inside.join(format!("data/{ns}/tags/item/{path}.json")))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for e in v["values"].as_array().into_iter().flatten() {
            let id = e.as_str().or_else(|| e["id"].as_str()).unwrap_or_default();
            match id.strip_prefix('#') {
                Some(t) if depth < 8 => members(inside, t, depth + 1, out),
                Some(_) => {}
                None => out.push(id.to_owned()),
            }
        }
    }
    let mut out = BTreeMap::new();
    for (tag, slot) in [
        ("head_armor", "head"),
        ("chest_armor", "chest"),
        ("leg_armor", "legs"),
        ("foot_armor", "feet"),
    ] {
        let mut ids = Vec::new();
        members(inside, &format!("minecraft:{tag}"), 0, &mut ids);
        for id in ids {
            out.entry(id).or_insert(slot);
        }
    }
    out
}

/// The tags a recipe's ingredients name (`#ns:path` or `{"tag": ...}`).
fn tags_used(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => {
            if let Some(t) = s.strip_prefix('#') {
                out.insert(t.to_owned());
            }
        }
        Value::Array(a) => a.iter().for_each(|x| tags_used(x, out)),
        Value::Object(o) => {
            for (k, x) in o {
                match (k.as_str(), x) {
                    ("tag", Value::String(t)) => {
                        out.insert(t.clone());
                    }
                    ("result", _) => {}
                    _ => tags_used(x, out),
                }
            }
        }
        _ => {}
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn recarry_invalidates_the_verdict_before_replacing_content() {
        use crate::{
            inventory::Record,
            report::{self, Status},
        };

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sunrise-recarry-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("example.jar");
        let payload = br#"{"variants":{"":{"model":"example:block/stone"}}}"#;
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        zip.start_file(
            "assets/example/blockstates/stone.json",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(payload).unwrap();
        zip.finish().unwrap();
        let work = dir.join("work");
        let out = work.join("mods/example");
        let verdict = out.join("harness/result.json");
        let info = crate::jar::JarInfo {
            mod_id: "example".into(),
            version: "1.0.0".into(),
            ..Default::default()
        };
        let run = |source: &Path| {
            carry(
                source,
                &info,
                &out,
                None,
                &|_| true,
                &Pack {
                    loaded: &|_| true,
                    minecraft: "",
                    mods: &|_| false,
                },
                &BTreeMap::new(),
            )
        };
        let records = [Record {
            key: "example".into(),
            class: "content".into(),
            tier: "data".into(),
            ..Default::default()
        }];
        let row = || report::build(&records, &work).pop().unwrap();
        run(&jar).unwrap();
        fs::create_dir_all(verdict.parent().unwrap()).unwrap();
        let green = br#"{"checks":{"blocks":{"passed":1,"failed":0}}}"#;
        let untouched = work.join("mods/untouched/harness/result.json");
        fs::create_dir_all(untouched.parent().unwrap()).unwrap();
        fs::write(&untouched, green).unwrap();
        for aggregate in [false, true] {
            let result = if aggregate {
                br#"{"passed":true,"checks":{"blocks":{"passed":1,"failed":0}}}"#.as_slice()
            } else {
                green.as_slice()
            };
            fs::write(&verdict, result).unwrap();
            assert_eq!(row().status, Status::Ported);
            run(&jar).unwrap();
            assert_eq!(row().status, Status::Partial);
            assert!(row().reason.contains("harness not run"));
            assert!(!verdict.exists());
            assert_eq!(fs::read(&untouched).unwrap(), green);
        }
        fs::write(&verdict, green).unwrap();
        // An invalid archive has not changed the old content, so its evidence stays valid.
        let bad = dir.join("invalid.jar");
        fs::write(&bad, b"not a zip").unwrap();
        assert!(run(&bad).is_err());
        assert_eq!(row().status, Status::Ported);
        assert_eq!(fs::read(&verdict).unwrap(), green);

        // Opening this ZIP succeeds, but reading its payload fails the CRC after mutation starts.
        let mut corrupt = fs::read(&jar).unwrap();
        let offset = corrupt
            .windows(payload.len())
            .position(|w| w == payload)
            .unwrap();
        corrupt[offset] ^= 1;
        fs::write(&bad, corrupt).unwrap();
        assert!(run(&bad).is_err());
        assert_eq!(row().status, Status::Partial);
        assert!(!verdict.exists());
        run(&jar).unwrap();
        fs::write(&verdict, green).unwrap();
        assert_eq!(row().status, Status::Ported);

        // An invalidation error must leave the carried content alone.
        fs::remove_file(&verdict).unwrap();
        fs::create_dir(&verdict).unwrap();
        let sentinel = out.join("carry/keep.txt");
        fs::write(&sentinel, b"keep").unwrap();
        assert!(run(&jar).is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn write_jar(jar: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(jar).unwrap());
        for (name, body) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
    }

    fn carry_alone(jar: &Path, out: &Path) -> Result<Report, String> {
        let info = crate::jar::JarInfo {
            mod_id: "example".into(),
            ..Default::default()
        };
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|_| false,
        };
        carry(jar, &info, out, None, &|_| true, &pack, &BTreeMap::new())
    }

    #[test]
    fn a_jar_version_is_converted_to_semver() {
        for (jar, minecraft, want) in [
            ("26.3-3.6.30+refabricated", "26.3", "3.6.30+refabricated"),
            ("1.2", "26.3", "1.2.0"),
            ("2-rc1", "", "2.0.0-rc1"),
            ("26.3-3.6.30", "", "26.3.0-3.6.30"),
            ("v1 beta!", "26.3", "0.0.0+unresolved.v1-beta-"),
        ] {
            let (version, readable) = manifest_version(jar, minecraft);
            assert_eq!(version, want, "{jar}");
            assert_eq!(readable, !want.starts_with("0.0.0+unresolved"), "{jar}");
        }
    }

    #[test]
    fn a_version_that_cannot_be_read_is_kept_in_the_comment_and_reported_for_hand_editing() {
        use crate::{
            inventory::Record,
            report::{self, Status},
        };
        let dir = temp_dir("version");
        let jar = dir.join("example.jar");
        write_jar(
            &jar,
            &[(
                "assets/example/blockstates/stone.json",
                br#"{"variants":{"":{"model":"example:block/stone"}}}"#,
            )],
        );
        let work = dir.join("work");
        let out = work.join("mods/example");
        let info = crate::jar::JarInfo {
            mod_id: "example".into(),
            version: "build 7\nid = \"evil\"".into(),
            ..Default::default()
        };
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "26.3",
            mods: &|_| false,
        };
        let report = carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        assert_eq!(
            report.version_unreadable.as_deref(),
            Some(info.version.as_str())
        );
        let manifest = fs::read_to_string(out.join("carry/sunrise-mod.toml")).unwrap();
        let parsed = sunrise_mod_package::Manifest::parse(&manifest).unwrap();
        assert_eq!(parsed.id, "example");
        assert_eq!(
            parsed.version.to_string(),
            "0.0.0+unresolved.build-7-id----evil-"
        );
        assert!(manifest.contains("# Jar version: build 7 id = \"evil\"\n"));
        let records = [Record {
            key: "example".into(),
            class: "content".into(),
            tier: "data".into(),
            ..Default::default()
        }];
        let row = report::build(&records, &work).pop().unwrap();
        assert_eq!(row.status, Status::Partial);
        assert!(
            row.reason.contains("set the version by hand"),
            "{}",
            row.reason
        );
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("sunrise-{tag}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A jar made for 1.20 or older names its data folders as before 1.21 (`recipes/`,
    /// `loot_tables/`, `tags/blocks/`), which 26.3 does not read. The carry moves them to
    /// 1.21's names. Their JSON stays 1.20's (a recipe result naming `item`, which 26.3
    /// skips), so the report counts the mod as partial and says why.
    #[test]
    fn a_jar_made_for_1_20_is_carried_under_1_21_folder_names_as_partial() {
        use crate::{
            inventory::Record,
            report::{self, Status},
        };

        let dir = temp_dir("old");
        let jar = dir.join("old.jar");
        let old_recipe = br#"{"type":"minecraft:crafting_shapeless","ingredients":[{"item":"minecraft:stone"}],"result":{"item":"example:stone"}}"#;
        let tag_1_20 = br#"{"values":["example:stone","example:old"]}"#;
        let tag_1_21 = br#"{"values":["example:stone"]}"#;
        write_jar(
            &jar,
            &[
                (
                    "assets/example/blockstates/stone.json",
                    br#"{"variants":{"":{"model":"example:block/stone"}}}"#,
                ),
                ("data/example/recipes/stone.json", old_recipe),
                (
                    "data/example/recipes/cobble.json",
                    br#"{"type":"minecraft:crafting_shapeless","ingredients":[{"item":"minecraft:stone"}],"result":{"id":"minecraft:cobblestone"}}"#,
                ),
                (
                    "data/example/loot_tables/blocks/stone.json",
                    br#"{"type":"minecraft:block","pools":[]}"#,
                ),
                ("data/example/structures/hut.nbt", b"\x0a\0\0\0"),
                (
                    "data/example/advancements/root.json",
                    br#"{"criteria":{"never":{"trigger":"minecraft:impossible"}}}"#,
                ),
                ("data/minecraft/tags/blocks/mineable/pickaxe.json", tag_1_20),
                // The same tag under 1.21's name too: that copy is the one the game reads.
                ("data/minecraft/tags/block/mineable/pickaxe.json", tag_1_21),
            ],
        );
        let work = dir.join("work");
        let out = work.join("mods/example");
        let report = carry_alone(&jar, &out).unwrap();
        assert!(report.old_layout);
        assert_eq!(report.folders_renamed, 5);
        let carried = out.join("carry/data");
        for moved in [
            "example/recipe/cobble.json",
            "example/loot_table/blocks/stone.json",
            "example/structure/hut.nbt",
            "example/advancement/root.json",
        ] {
            assert!(carried.join(moved).exists(), "{moved}");
        }
        for gone in [
            "example/recipes",
            "example/loot_tables",
            "example/structures",
        ] {
            assert!(!carried.join(gone).exists(), "{gone}");
        }
        let pickaxe = |folder: &str| {
            fs::read(carried.join(format!("minecraft/tags/{folder}/mineable/pickaxe.json")))
                .unwrap()
        };
        assert_eq!(pickaxe("block"), tag_1_21);
        assert_eq!(pickaxe("blocks"), tag_1_20);
        // The 1.20 result can't be decoded: moved out as it was, not counted as upgraded.
        assert_eq!(report.recipes_upgraded, 1);
        assert_eq!(report.recipes_old_result, 1);
        assert!(!carried.join("example/recipe/stone.json").exists());
        assert_eq!(
            fs::read(out.join("outside/data/example/recipe/stone.json")).unwrap(),
            old_recipe
        );

        let records = [Record {
            key: "example".into(),
            class: "content".into(),
            tier: "data".into(),
            jar: Some(jar.clone()),
            ..Default::default()
        }];
        // Even a green harness leaves it partial: it checks blocks and items only.
        let verdict = out.join("harness/result.json");
        fs::create_dir_all(verdict.parent().unwrap()).unwrap();
        fs::write(
            &verdict,
            br#"{"checks":{"blocks":{"passed":1,"failed":0}}}"#,
        )
        .unwrap();
        let rows = report::build(&records, &work);
        let row = &rows[0];
        assert_eq!(row.status, Status::Partial);
        assert!(row.old_layout);
        assert!(row.reason.contains("1.20 or older"), "{}", row.reason);
        assert!(!row.reason.contains("  "), "{}", row.reason);
        assert!(
            row.reason
                .contains("(1 recipe result names `item`, moved to outside/; NBT"),
            "{}",
            row.reason
        );
        let s = report::summary(&rows);
        assert_eq!((s.needing, s.carried, s.partial, s.later), (1, 1, 1, 0));

        // The recipe count is left out when no result names `item`, and plural past one.
        let report_file = out.join("carry-report.json");
        let carried_report: Value =
            serde_json::from_slice(&fs::read(&report_file).unwrap()).unwrap();
        for (n, says) in [(0, "(NBT in loot"), (2, "(2 recipe results name `item`")] {
            let mut c = carried_report.clone();
            c["recipes_old_result"] = json!(n);
            fs::write(&report_file, serde_json::to_vec(&c).unwrap()).unwrap();
            let reason = &report::build(&records, &work)[0].reason;
            assert!(reason.contains(says), "{reason}");
        }

        // An older build's report of the same jar carried nothing: not one Port can carry.
        fs::write(
            out.join("carry-report.json"),
            br#"{"old_layout":true,"copied":0}"#,
        )
        .unwrap();
        let rows = report::build(&records, &work);
        assert_eq!(rows[0].status, Status::NotYet);
        assert!(rows[0].plain.contains("1.20 or older"), "{}", rows[0].plain);
        let s = report::summary(&rows);
        assert_eq!((s.carried, s.ready, s.later), (0, 0, 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A 1.21 jar's stale plural folder is not moved over its singular one.
    #[test]
    fn a_1_21_jar_keeps_its_stale_plural_folder_where_it_is() {
        let dir = temp_dir("new");
        let jar = dir.join("new.jar");
        let (stale, current) = (br#"{"values":["a:b"]}"#, br#"{"values":["a:c"]}"#);
        write_jar(
            &jar,
            &[
                ("data/example/tags/items/gems.json", stale),
                ("data/example/tags/item/gems.json", current),
                ("data/example/tags/item/ores.json", current),
            ],
        );
        let out = dir.join("out");
        let report = carry_alone(&jar, &out).unwrap();
        assert!(!report.old_layout);
        assert_eq!(report.folders_renamed, 0);
        let tag = |folder: &str| {
            fs::read(out.join(format!("carry/data/example/tags/{folder}/gems.json"))).unwrap()
        };
        assert_eq!(tag("item"), current);
        assert_eq!(tag("items"), stale);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// YUNG's pools carry comments, which Minecraft's lenient reader skips;
    /// the carry holds them as plain JSON. A comment marker inside a string
    /// stays, and text that is not JSON without its comments is refused.
    #[test]
    fn reads_json_with_comments_as_minecraft_does() {
        let name = "data/m/worldgen/template_pool/bridge.json";
        let mut bytes = br#"{
  // Pillar w/ chance of unlit beacon
  "elements": [ /* one */ {"weight": 20, "location": "m:a//b#c"} ], # done
  "fallback": "minecraft:empty"
}"#
        .to_vec();
        assert_eq!(unreadable(name, &mut bytes), None);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v,
            json!({"elements": [{"weight": 20, "location": "m:a//b#c"}],
                "fallback": "minecraft:empty"})
        );
        let mut plain = br#"{"a": "b\"//"}"#.to_vec();
        assert_eq!(unreadable(name, &mut plain), None);
        assert_eq!(plain, br#"{"a": "b\"//"}"#.to_vec());
        let mut broken = b"{\"a\": 1} trailing".to_vec();
        assert!(
            unreadable(name, &mut broken)
                .unwrap()
                .starts_with("does not parse")
        );
    }

    #[test]
    fn variant_models_are_the_ones_a_base_model_reaches() {
        let overrides = |edges: &[(&str, &str)]| {
            let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (from, to) in edges {
                map.entry((*from).into()).or_default().insert((*to).into());
            }
            map
        };
        let names = |set: BTreeSet<String>| set.into_iter().collect::<Vec<_>>();
        assert_eq!(
            names(variant_models(&overrides(&[
                ("gem", "glow"),
                ("glow", "bright")
            ]))),
            ["bright", "glow"]
        );
        assert!(variant_models(&overrides(&[("a", "b"), ("b", "a")])).is_empty());
        assert!(variant_models(&BTreeMap::new()).is_empty());
    }

    #[test]
    fn templates_from_blockstate_properties() {
        let door =
            json!({"variants": {"facing=east,half=lower,hinge=left,open=false,powered=false": {}}});
        assert_eq!(
            template("gem_door", &properties(&door)),
            Some("minecraft:oak_door")
        );
        // Models that ignore `powered`: still a door.
        let door = json!({"variants": {"facing=east,half=lower,hinge=left,open=false": {}}});
        assert_eq!(
            template("gem_door", &properties(&door)),
            Some("minecraft:oak_door")
        );
        let trapdoor = json!({"variants": {"facing=east,half=top,open=false": {}}});
        assert_eq!(
            template("gem_trapdoor", &properties(&trapdoor)),
            Some("minecraft:oak_trapdoor")
        );
        let sides = json!({"multipart": [{"when": {"north": "true"}}, {"when": {"east": "true"}},
            {"when": {"south": "true"}}, {"when": {"west": "true"}}]});
        assert_eq!(
            template("gem_pane", &properties(&sides)),
            Some("minecraft:glass_pane")
        );
        assert_eq!(
            template("gem_fence", &properties(&sides)),
            Some("minecraft:oak_fence")
        );
        let fence = json!({"multipart": [{"apply": {}}, {"when": {"north": "true"}, "apply": {}},
            {"when": {"east": "true"}}, {"when": {"south": "true"}}, {"when": {"west": "true"}},
            {"when": {"OR": [{"waterlogged": "true"}]}}]});
        assert_eq!(
            template("gem_fence", &properties(&fence)),
            Some("minecraft:oak_fence")
        );
        assert_eq!(
            template("gem_block", &properties(&json!({"variants": {"": {}}}))),
            Some("minecraft:stone")
        );
        // Walls and vines have the same sides and up; their values tell them apart.
        let wall = json!({"multipart": [{"when": {"up": "true"}},
            {"when": {"north": "low"}}, {"when": {"east": "tall"}},
            {"when": {"south": "low"}}, {"when": {"west": "low"}}]});
        assert_eq!(
            block_template("gem_wall", &wall),
            Some("minecraft:cobblestone_wall")
        );
        let vine = json!({"multipart": [{"when": {"up": "true"}},
            {"when": {"up": "false", "north": "false", "east": "false", "south": "false",
                "west": "false"}}, {"when": {"north": "true"}}]});
        assert_eq!(block_template("gem_vine", &vine), Some("minecraft:vine"));
        let odd = json!({"variants": {"charge=1,mode=fast": {}}});
        assert_eq!(template("gem_core", &properties(&odd)), None);
    }

    /// A small NeoForge jar carried over is a content mod Sunrise loads.
    #[test]
    fn carried_jar_is_a_content_mod() {
        let dir = std::env::temp_dir().join(format!("sunrise-port-pack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("gem-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        let files: &[(&str, &str)] = &[
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"gem\"\nversion = \"1.0\"\ndisplayName = \"Gem\"\n",
            ),
            ("com/example/gem/Gem.class", "not real bytecode"),
            (
                "assets/gem/blockstates/gem_block.json",
                r#"{"variants": {"": {"model": "gem:block/gem_block"}}}"#,
            ),
            (
                "assets/gem/blockstates/gem_door.json",
                r#"{"variants": {"facing=east,half=lower,hinge=left,open=false,powered=false": {"model": "gem:block/gem_door"}}}"#,
            ),
            (
                "assets/gem/blockstates/gem_core.json",
                r#"{"variants": {"charge=1": {"model": "gem:block/gem_core"}}}"#,
            ),
            (
                "assets/gem/models/item/gem.json",
                r#"{"parent": "minecraft:item/generated", "textures": {"layer0": "gem:item/gem"},
                    "overrides": [{"predicate": {"minecraft:trim_type": 0.1}, "model": "gem:item/gem_glowing"}]}"#,
            ),
            // A look the gem's model switches to, not an item of its own.
            (
                "assets/gem/models/item/gem_glowing.json",
                r#"{"parent": "gem:item/gem"}"#,
            ),
            (
                "assets/gem/models/item/gem_block.json",
                r#"{"parent": "gem:block/gem_block"}"#,
            ),
            ("assets/gem/textures/item/gem.png", "png"),
            ("assets/gem/lang/en_us.json", r#"{"item.gem.gem": "Gem"}"#),
            (
                "data/gem/recipe/gem_block.json",
                r####"{"type": "minecraft:crafting_shaped", "pattern": ["###", "###", "###"],
                    "key": {"#": {"item": "gem:gem"}}, "result": {"id": "gem:gem_block", "count": 1}}"####,
            ),
            (
                "data/gem/recipe/infuse.json",
                r#"{"type": "gem:infuse", "ingredient": {"item": "gem:gem"}}"#,
            ),
            (
                "data/gem/loot_table/blocks/gem_block.json",
                r#"{"type": "minecraft:block", "pools": []}"#,
            ),
            (
                "data/minecraft/tags/block/mineable/pickaxe.json",
                r#"{"values": ["gem:gem_block"]}"#,
            ),
            ("data/c/tags/item/gems.json", r#"{"values": ["gem:gem"]}"#),
            (
                "data/gem/lithostitched/worldgen_modifier/houses.json",
                r#"{"type": "lithostitched:add_template_pool_elements",
                    "template_pools": "minecraft:village/plains/houses",
                    "elements": [{"weight": 2, "element": {"element_type": "minecraft:single_pool_element",
                    "location": "gem:hut", "projection": "rigid",
                    "processors": {"processors": [{"processor_type": "lithostitched:block_swap"}]}}}]}"#,
            ),
            (
                "data/minecraft/tags/worldgen/biome/has_structure/village_plains.json",
                r#"{"replace": true, "values": []}"#,
            ),
            // What the game would refuse: vanilla skips these files alone.
            ("assets/gem/lang/ry_UA.json", r#"{"item.gem.gem": "Gem"}"#),
            ("data/gem/tags/item/empty.json", ""),
            (
                "assets/gem/lang/de_de.json",
                "\u{feff}{\"item.gem.gem\": \"Juwel\"}",
            ),
        ];
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let info = crate::jar::read(&jar).unwrap();
        assert_eq!(
            (info.mod_id.as_str(), info.license.as_str()),
            ("gem", "MIT")
        );
        assert_eq!(info.census.classes, 1);
        let out = dir.join("work/mods/gem");
        let report = carry(
            &jar,
            &info,
            &out,
            None,
            &|_| true,
            &Pack {
                loaded: &|_| true,
                minecraft: "",
                mods: &|_| false,
            },
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(report.copied, 15);
        let unreadable: Vec<&str> = report.unreadable.keys().map(String::as_str).collect();
        assert_eq!(
            unreadable,
            [
                "assets/gem/lang/ry_UA.json",
                "data/gem/tags/item/empty.json"
            ]
        );
        assert_eq!(report.outside.len(), 3);
        // A vanilla tag that replaces is kept as it is: the game honours it.
        let replacing: Value = serde_json::from_slice(
            &fs::read(out.join(
                "carry/data/minecraft/tags/worldgen/biome/has_structure/village_plains.json",
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(replacing, json!({"replace": true, "values": []}));
        assert!(!out.join("carry/data/gem/tags/item/empty.json").exists());
        // A byte-order mark is dropped, the file kept.
        assert_eq!(
            fs::read(out.join("carry/assets/gem/lang/de_de.json")).unwrap()[0],
            b'{'
        );
        assert_eq!((report.recipes_upgraded, report.recipes_old_result), (1, 0));
        assert_eq!(report.recipes_custom, ["data/gem/recipe/infuse.json"]);
        assert!(out.join("outside/data/gem/recipe/infuse.json").exists());
        assert!(!out.join("carry/data/gem/recipe/infuse.json").exists());
        assert_eq!(report.item_definitions_added, 2);
        assert_eq!(report.blocks["gem_door"], "minecraft:oak_door");
        assert_eq!(report.blocks["gem_block"], "minecraft:stone");
        assert_eq!(
            report.blocks_unknown.keys().collect::<Vec<_>>(),
            ["gem_core"]
        );
        assert_eq!(report.items, 1);
        let carried = out.join("carry");
        assert!(!carried.join("com").exists());
        let recipe: Value = serde_json::from_slice(
            &fs::read(carried.join("data/gem/recipe/gem_block.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(recipe["key"]["#"], "gem:gem");
        // A lithostitched pool addition, as a file the game merges, upgraded
        // as the mod's own pools are.
        let added: Value = serde_json::from_slice(
            &fs::read(carried.join("data/gem/worldgen/template_pool/sunrise_added/houses.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            added["sunrise:add_to"],
            json!(["minecraft:village/plains/houses"])
        );
        assert_eq!(
            added["elements"][0]["element"]["processors"],
            json!({"processors": []})
        );
        assert_eq!(
            report.worldgen_types.added_to["minecraft:village/plains/houses"],
            1
        );

        // Sunrise's own reader accepts it: blocks and items declared, files fenced.
        let package = sunrise_mod_package::Package::read(&carried).unwrap();
        let content = sunrise_mod_package::Content::read(&carried, &package.manifest).unwrap();
        let blocks: Vec<&str> = content.blocks.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(blocks, ["gem:gem_block", "gem:gem_door"]);
        assert_eq!(content.items.len(), 1);
        assert_eq!(content.items[0].id, "gem:gem");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Without the oracle every item is a stick: the ones the vanilla armour tags name (directly
    /// or through the mod's own tag) are worn in their slot, one to a stack.
    #[test]
    fn armour_the_vanilla_armour_tags_name_is_worn_in_its_slot() {
        let dir = temp_dir("armor");
        let jar = dir.join("armor.jar");
        let model: &[u8] = br#"{"parent": "minecraft:item/generated"}"#;
        write_jar(
            &jar,
            &[
                ("assets/example/models/item/hat.json", model),
                ("assets/example/models/item/robe.json", model),
                ("assets/example/models/item/gem.json", model),
                (
                    "data/minecraft/tags/item/head_armor.json",
                    br#"{"values": ["example:hat"]}"#,
                ),
                (
                    "data/minecraft/tags/item/chest_armor.json",
                    br##"{"values": ["#example:armors/chest"]}"##,
                ),
                (
                    "data/example/tags/item/armors/chest.json",
                    br#"{"values": [{"id": "example:robe", "required": false}]}"#,
                ),
            ],
        );
        let out = dir.join("work/mods/example");
        carry_alone(&jar, &out).unwrap();
        let decl = |m: &str| -> Value {
            let f = out.join(format!("carry/data/example/sunrise/item/{m}.json"));
            serde_json::from_slice(&fs::read(f).unwrap()).unwrap()
        };
        let worn = |slot: &str| {
            json!({"template": "minecraft:stick", "max_stack_size": 1,
                "components": {"minecraft:equippable": {"slot": slot}}})
        };
        let (hat, robe, gem) = (decl("hat"), decl("robe"), decl("gem"));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(hat, worn("head"));
        assert_eq!(robe, worn("chest"));
        assert_eq!(gem, json!({"template": "minecraft:stick"}));
    }

    /// A mod shipping its files under other names than its id: the
    /// namespaces its own files name are its, compat files for other mods
    /// and a pack mod's namespace stay outside.
    #[test]
    fn claims_the_namespaces_its_files_name() {
        let dir = std::env::temp_dir().join(format!("sunrise-port-pack-ns-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("towers-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        let files: &[(&str, &str)] = &[
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"towers\"\nversion = \"1.0\"\n",
            ),
            // Its tag addition names its structure; the structure names its pool.
            (
                "data/minecraft/tags/worldgen/structure/village.json",
                r#"{"values": ["towers_wg:tower"]}"#,
            ),
            (
                "data/towers_wg/worldgen/structure/tower.json",
                r#"{"type": "minecraft:jigsaw", "start_pool": "kaisyn:tower/start"}"#,
            ),
            ("data/kaisyn/structure/tower.nbt", "nbt"),
            (
                "data/towers_wg/tags/worldgen/biome/has_tower.json",
                r#"{"replace": true, "values": ["minecraft:plains"]}"#,
            ),
            (
                "assets/kaisyn/blockstates/brick.json",
                r#"{"variants": {}}"#,
            ),
            // Compat for a mod outside the pack, named by nothing of its own.
            ("data/wares/loot_table/crate.json", r#"{"pools": []}"#),
            // Tags for a mod outside the pack, named by its own model: no claim.
            (
                "data/create/tags/block/brittle.json",
                r#"{"values": ["kaisyn:brick"]}"#,
            ),
            (
                "assets/kaisyn/models/block/brick.json",
                r#"{"parent": "create:block/casing"}"#,
            ),
            // A pack mod's config naming the mod's sets, and a loader's file.
            (
                "data/cristel/config/towers.json",
                r#"{"sets": ["towers_wg:towns"]}"#,
            ),
            (
                "data/neoforge/loot_modifiers/global.json",
                r#"{"entries": ["towers_wg:x"]}"#,
            ),
        ];
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let out = dir.join("work/mods/towers");
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|m| m == "cristel",
        };
        let report = carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        assert_eq!(report.namespaces, ["kaisyn", "towers_wg"]);
        assert_eq!(report.worldgen, 2);
        assert_eq!(
            report.outside,
            [
                "data/wares/loot_table/crate.json",
                "data/create/tags/block/brittle.json",
                "data/cristel/config/towers.json",
                "data/neoforge/loot_modifiers/global.json",
            ]
        );
        // No block is declared from another namespace's blockstate.
        assert!(report.blocks.is_empty());
        let carried = out.join("carry");
        let package = sunrise_mod_package::Package::read(&carried).unwrap();
        assert_eq!(package.manifest.namespaces, ["kaisyn", "towers_wg"]);
        let content = sunrise_mod_package::Content::read(&carried, &package.manifest).unwrap();
        assert!(
            content
                .files
                .contains(&"data/kaisyn/structure/tower.nbt".to_owned())
        );
        assert!(content.blocks.is_empty());
        // Its own tag that replaces is the same tag added to.
        let tag: Value = serde_json::from_slice(
            &fs::read(carried.join("data/towers_wg/tags/worldgen/biome/has_tower.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(tag, json!({"values": ["minecraft:plains"]}));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Overrides make looks of the mod's own models only, and never of an item it registers.
    #[test]
    fn override_targets_lose_their_definition_only_when_they_are_looks() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-port-pack-looks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("gem-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        for (name, text) in [
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"gem\"\nversion = \"1.0\"\n",
            ),
            (
                "assets/gem/models/item/gem.json",
                r#"{"overrides": [{"model": "gem:item/look"}, {"model": "gem:item/shard"},
                    {"model": "minecraft:item/vanilla_named"}, {"model": "item/unqualified"},
                    {"model": "other:item/foreign"}]}"#,
            ),
            ("assets/gem/models/item/look.json", "{}"),
            ("assets/gem/models/item/shard.json", "{}"),
            ("assets/gem/models/item/vanilla_named.json", "{}"),
            ("assets/gem/models/item/unqualified.json", "{}"),
            ("assets/gem/models/item/foreign.json", "{}"),
            (
                "assets/gem/models/item/left.json",
                r#"{"overrides": [{"model": "gem:item/right"}]}"#,
            ),
            (
                "assets/gem/models/item/right.json",
                r#"{"overrides": [{"model": "gem:item/left"}]}"#,
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|_| false,
        };
        let facts: Facts = serde_json::from_value(json!({"blocks": {}, "items": {
            "gem:shard": {"class": "net.minecraft.world.item.Item", "max_stack_size": 64, "rarity": "common"}}}))
        .unwrap();
        let defined = |out: &Path, m: &str| {
            out.join(format!("carry/assets/gem/items/{m}.json"))
                .exists()
        };
        let out = dir.join("with-facts");
        carry(
            &jar,
            &info,
            &out,
            Some(&facts),
            &|_| true,
            &pack,
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(!defined(&out, "look"));
        for m in [
            "gem",
            "shard",
            "vanilla_named",
            "unqualified",
            "foreign",
            "left",
            "right",
        ] {
            assert!(defined(&out, m), "{m}");
        }
        let out = dir.join("no-facts");
        carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        assert!(!defined(&out, "look"));
        assert!(!defined(&out, "shard"));
        assert!(defined(&out, "left") && defined(&out, "right"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The oracle's recipes that passed `neoforge:conditions` are upgraded like any vanilla recipe;
    /// recipes absent from the oracle stay outside.
    #[test]
    fn conditional_recipes_are_the_ones_neoforge_loaded() {
        let dir = std::env::temp_dir().join(format!(
            "sunrise-port-pack-conditions-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("gem-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        let recipe = |flag: &str| {
            json!({"type": "minecraft:stonecutting", "ingredient": {"item": "minecraft:stone"},
                "result": {"id": "minecraft:stone_slab", "count": 2},
                "neoforge:conditions": [{"type": "gem:flag", "flag": flag}]})
            .to_string()
        };
        let other_mod =
            json!({"type": "minecraft:stonecutting", "ingredient": {"item": "minecraft:stone"},
            "result": {"id": "minecraft:stone_slab", "count": 2},
            "neoforge:conditions": [{"type": "neoforge:mod_loaded", "modid": "absent"}]})
            .to_string();
        for (name, text) in [
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"gem\"\nversion = \"1.0\"\n".to_owned(),
            ),
            ("data/gem/recipe/on.json", recipe("on")),
            ("data/gem/recipe/off.json", recipe("off")),
            ("data/gem/recipe/other.json", other_mod),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let pack = Pack {
            loaded: &|m| m == "gem",
            minecraft: "",
            mods: &|_| false,
        };
        let facts: Facts = serde_json::from_value(json!({"blocks": {}, "items": {},
            "recipes": {"gem:on": {"type": "minecraft:stonecutting"}}}))
        .unwrap();
        let out = dir.join("with-facts");
        let report = carry(
            &jar,
            &info,
            &out,
            Some(&facts),
            &|_| true,
            &pack,
            &BTreeMap::new(),
        )
        .unwrap();
        let on: Value =
            serde_json::from_slice(&fs::read(out.join("carry/data/gem/recipe/on.json")).unwrap())
                .unwrap();
        assert_eq!(on["ingredient"], json!("minecraft:stone"));
        assert!(on.get("neoforge:conditions").is_none());
        assert_eq!(
            report.recipes_off,
            ["data/gem/recipe/off.json", "data/gem/recipe/other.json"]
        );
        assert!(!out.join("carry/data/gem/recipe/off.json").exists());
        // Without the oracle: NeoForge's own conditions are read, a mod's own can't be.
        let out = dir.join("no-facts");
        let report = carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        assert_eq!(
            report.recipes_off,
            [
                "data/gem/recipe/on.json",
                "data/gem/recipe/off.json",
                "data/gem/recipe/other.json"
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Seeds place a block of another name (`BlockItem.getBlock`): the item is carried binding that block,
    /// and an item whose block is left out stays out.
    #[test]
    fn items_place_their_block_of_another_name() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-port-pack-seeds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("gem-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        zip.start_file(
            "META-INF/neoforge.mods.toml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"license = \"MIT\"\n[[mods]]\nmodId = \"gem\"\nversion = \"1.0\"\n")
            .unwrap();
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let block = |class: &str, item: &str| {
            json!({"class": [class, "net.minecraft.world.level.block.Block"], "properties": {}, "default": "",
                "item": item, "explosion_resistance": 3.0, "friction": 0.6, "speed_factor": 1.0,
                "jump_factor": 1.0, "states": {"": {"hardness": 2.0, "emission": 0, "requires_tool": false,
                    "map_color_id": 13, "sound": {"break": "wood"}, "outline": [[0, 0, 0, 1, 1, 1]],
                    "collision": [[0, 0, 0, 1, 1, 1]]}}})
        };
        let seeds = |b: &str| {
            json!({"class": "net.minecraft.world.item.ItemNameBlockItem", "max_stack_size": 64,
                "rarity": "common", "block": b})
        };
        let facts: Facts = serde_json::from_value(json!({
            "blocks": {
                "minecraft:oak_planks": block("net.minecraft.world.level.block.Block", "minecraft:oak_planks"),
                "gem:cabbages": block("gem.Cabbages", "gem:cabbage_seeds"),
            },
            "items": {"gem:cabbage_seeds": seeds("gem:cabbages"), "gem:lost_seeds": seeds("gem:lost")}
        }))
        .unwrap();
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|_| false,
        };
        let out = dir.join("out");
        let report = carry(
            &jar,
            &info,
            &out,
            Some(&facts),
            &|_| true,
            &pack,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            report.items_unknown.keys().collect::<Vec<_>>(),
            ["lost_seeds"]
        );
        let carried = out.join("carry");
        let package = sunrise_mod_package::Package::read(&carried).unwrap();
        let content = sunrise_mod_package::Content::read(&carried, &package.manifest).unwrap();
        let item = content
            .items
            .iter()
            .find(|i| i.id == "gem:cabbage_seeds")
            .unwrap();
        assert_eq!(item.block.as_deref(), Some("gem:cabbages"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A jar entry whose name escapes through a Windows separator writes
    /// nothing: not into `carry`, not into `outside`, nowhere.
    #[test]
    fn entry_names_cannot_escape_the_output() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-port-pack-esc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("evil-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        for (name, text) in [
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"evil\"\nversion = \"1.0\"\n",
            ),
            ("data/evil/recipe/..\\..\\..\\evil.json", "{}"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let out = dir.join("work/mods/evil");
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|_| false,
        };
        let report = carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        assert_eq!(report.copied, 0);
        assert!(report.outside.is_empty());
        assert!(!dir.join("evil.json").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A 1.21.1 model drawing vanilla's chain is carried with 26.3's
    /// `iron_chain` model and texture; other ids that start alike stay.
    #[test]
    fn carried_models_name_the_renamed_chain() {
        let dir =
            std::env::temp_dir().join(format!("sunrise-port-pack-chain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("pulley-1.0.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        for (name, text) in [
            (
                "META-INF/neoforge.mods.toml",
                "license = \"MIT\"\n[[mods]]\nmodId = \"pulley\"\nversion = \"1.0\"\n",
            ),
            (
                "assets/pulley/models/block/pulley.json",
                r#"{"parent": "block/chain", "textures": {"0": "minecraft:block/chain",
                    "1": "item/chain", "2": "pulley:block/chain",
                    "3": "minecraft:block/chain_command_block_back"}}"#,
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let info = crate::jar::read(&jar).unwrap();
        let out = dir.join("work/mods/pulley");
        let pack = Pack {
            loaded: &|_| true,
            minecraft: "",
            mods: &|_| false,
        };
        carry(&jar, &info, &out, None, &|_| true, &pack, &BTreeMap::new()).unwrap();
        let model: Value = serde_json::from_slice(
            &fs::read(out.join("carry/assets/pulley/models/block/pulley.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            model,
            json!({"parent": "minecraft:block/iron_chain", "textures": {
                "0": "minecraft:block/iron_chain", "1": "minecraft:item/iron_chain",
                "2": "pulley:block/chain", "3": "minecraft:block/chain_command_block_back"}})
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
