//! Converts an original `[[jar]]`'s `assets/` and `data/` from the Minecraft version it was made for to
//! 26.3, file by file, so the game loads them as it loads its own.
//!
//! One module per source version holds what changed in it (`v1_21_2` for 1.21.2's recipes); [`carry_jar`]
//! applies the modules above the jar's version, oldest first. [`ensure_carried`] keeps the result in a
//! folder beside the jar, rebuilt when [`CARRY_VERSION`] changes.
mod conditions;
mod modded;
mod snbt;
pub mod v1_19;
pub mod v1_19_3;
pub mod v1_19_4;
pub mod v1_20;
pub mod v1_20_2;
pub mod v1_20_3;
pub mod v1_20_5;
pub mod v1_21;
pub mod v1_21_11;
pub mod v1_21_2;
pub mod v1_21_4;
pub mod v1_21_5;
pub mod v1_21_9;
pub mod v26_3;
mod version;
mod worldgen;

pub use version::Version;

use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Bumped with every change to what [`carry_jar`] writes, so cached folders are built again.
pub const CARRY_VERSION: u32 = 9;

/// The Minecraft version the game is: a jar made for it or later is loaded as it is.
pub const CURRENT: Version = Version::new(26, 3, 0);

/// The file in a carried folder that names the [`CARRY_VERSION`] it was built with.
const STAMP: &str = "carry-version";

/// Most bytes of one file and of one jar, as the port-pack's reads of a jar cap them.
const MAX_FILE: u64 = 64 << 20;
const MAX_TOTAL: u64 = 1 << 30;

type Archive = zip::ZipArchive<fs::File>;

#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// The version the jar was made for, as text; empty when it says none.
    pub source: String,
    /// Files written as they were in the jar.
    pub copied: usize,
    /// Files written changed.
    pub converted: usize,
    /// Data files moved from a folder 1.21 renamed ([`v1_21::renamed_in_1_21`]).
    pub folders_renamed: usize,
    /// `items/` definitions written for item models ([`v1_21_4::item_definition`]).
    pub item_definitions: usize,
    /// Model overrides turned into definition nodes.
    pub overrides_translated: usize,
    /// Files the game would refuse or has no use for, kept out, with why.
    pub left_out: BTreeMap<String, String>,
    /// Parts of files not converted, with why (a model override of a mod's own predicate).
    pub partial: BTreeMap<String, Vec<String>>,
}

/// The file in a carried folder that holds [`Report::warnings`], one per line.
pub const WARNINGS: &str = "warnings.txt";

impl Report {
    /// One line of counts for the load log.
    pub fn summary(&self) -> String {
        format!(
            "converted from {}: {} files copied, {} converted, {} left out, {} with parts not converted, {} item definitions",
            if self.source.is_empty() {
                "no version"
            } else {
                &self.source
            },
            self.copied,
            self.converted,
            self.left_out.len(),
            self.partial.len(),
            self.item_definitions
        )
    }

    /// One line per left-out file and unconverted part, for the load log.
    pub fn warnings(&self) -> Vec<String> {
        let files = self
            .left_out
            .iter()
            .map(|(f, why)| format!("{f}: left out: {why}"));
        let parts = self
            .partial
            .iter()
            .flat_map(|(f, list)| list.iter().map(move |why| format!("{f}: {why}")));
        files.chain(parts).collect()
    }
}

fn open(jar: &Path) -> Result<Archive, String> {
    let file = fs::File::open(jar).map_err(|e| format!("{}: {e}", jar.display()))?;
    // shortcut: no central directory bounds (port-pack's zip_intake has them); the jar is a store file named by its hash.
    zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", jar.display()))
}

/// A small text entry, `None` when it is missing, too big or not UTF-8.
fn read_text(zip: &mut Archive, name: &str) -> Option<String> {
    let mut entry = zip.by_name(name).ok()?;
    let mut text = String::new();
    entry
        .by_ref()
        .take(16 << 20)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The version `jar` was made for: its loader metadata, else its `pack.mcmeta`, else its folder names.
/// `None` when nothing says.
pub fn source_version(jar: &Path) -> Result<Option<Version>, String> {
    let mut zip = open(jar)?;
    let names = names(&zip);
    Ok(version::detect(&mut zip, &names))
}

/// Whether the game must load `jar` converted: it was made for a version before [`CURRENT`].
pub fn needs_conversion(jar: &Path) -> Result<bool, String> {
    Ok(source_version(jar)?.is_some_and(|v| v < CURRENT))
}

fn names(zip: &Archive) -> Vec<String> {
    zip.file_names()
        .filter_map(|n| n.ok().map(|n| n.into_owned()))
        .collect()
}

/// `..` or an empty part escapes on every platform; `\` or `:` (a drive or a separator) escapes on Windows.
fn safe(name: &str) -> bool {
    !(name.split('/').any(|p| p == ".." || p.is_empty()) || name.contains(['\\', ':']))
}

fn pretty(v: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(v).expect("a parsed value serializes")
}

/// One file of `from`'s jar as 26.3 reads it: its bytes (`None` when unchanged), or why it stays out.
/// What it leaves unconverted is added to `notes`.
fn convert(
    from: Version,
    name: &str,
    bytes: &[u8],
    loaded: &dyn Fn(&str) -> bool,
    notes: &mut Vec<String>,
) -> Result<Option<Vec<u8>>, String> {
    if !name.ends_with(".json") {
        return Ok(None);
    }
    // Java's lenient reader takes `//` and `/* */` comments; serde_json does not.
    let (mut v, stripped) = match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => (v, false),
        Err(_) => match serde_json::from_slice::<Value>(&strip_comments(bytes)) {
            Ok(v) => (v, true),
            Err(_) => return Ok(None),
        },
    };
    let before = v.clone();
    let (root, rest) = name.split_once('/').unwrap_or_default();
    let rest = rest.split_once('/').map_or("", |(_, r)| r);
    if root == "data" {
        if conditions::present(&v) && !conditions::settle(&mut v, loaded) {
            return Err("its loader conditions fail or are not known".into());
        }
        if from < v1_21::VERSION {
            v1_21::convention_tags(&mut v, notes);
        }
        if worldgen::is_file(name) {
            worldgen::convert(from, name, &mut v, notes)?;
        }
        if from < v1_20_3::VERSION {
            v1_20_3::renamed_ids(&mut v);
        }
        if rest.starts_with("recipe/") {
            recipe(from, &mut v)?;
        }
        let advancement = rest.starts_with("advancement/");
        let loot = rest.starts_with("loot_table/");
        let modifier = rest.starts_with("item_modifier/");
        let predicate = rest.starts_with("predicate/");
        if from < v1_19_4::VERSION && (advancement || loot || predicate) {
            if advancement {
                v1_19_4::upgrade_advancement(&mut v);
            }
            v1_19_4::upgrade(&mut v);
        }
        if advancement && from < v1_20_2::VERSION {
            v1_20_2::upgrade_advancement(&mut v);
        }
        if from < v1_20_5::VERSION {
            if advancement {
                v1_20_5::upgrade_advancement(&mut v);
            } else if loot || modifier || predicate {
                v1_20_5::upgrade_loot(&mut v);
            }
        }
        if from < v1_21::VERSION {
            if loot || modifier {
                v1_21::upgrade_loot(&mut v);
            }
            if advancement || loot || modifier || predicate {
                v1_21::locations(&mut v);
            }
        }
        if advancement && from < v1_21_2::VERSION {
            v1_21_2::upgrade_advancement(&mut v);
        }
        if from < v1_21_5::VERSION {
            if advancement {
                v1_21_5::upgrade_advancement(&mut v);
            } else if loot {
                v1_21_5::upgrade_loot(&mut v);
            } else if modifier {
                v1_21_5::upgrade_item_modifier(&mut v);
            } else if predicate {
                v1_21_5::upgrade_predicate(&mut v);
            }
            if advancement || loot || modifier || predicate {
                v1_21_5::potion_predicates(&mut v);
            }
        }
        if from < v1_21_9::VERSION {
            v1_21_9::renamed_ids(&mut v);
        }
        if loot {
            modded::loot_table(&mut v, notes);
        } else if modifier {
            modded::item_modifier(&mut v, notes)?;
        } else if predicate {
            modded::predicate(&v)?;
        }
    } else if from < CURRENT && rest.starts_with("font/") {
        let dropped = v1_20::font(&mut v);
        if dropped > 0 {
            notes.push(format!(
                "{dropped} legacy_unicode font provider(s) dropped: 26.3 has no such provider"
            ));
        }
    } else if from < v1_21_9::VERSION
        && (rest.starts_with("models/") || rest.starts_with("blockstates/"))
    {
        v1_21_9::renamed_assets(&mut v);
    }
    Ok((stripped || v != before).then(|| pretty(&v)))
}

/// `bytes` without its `//` and `/* */` comments outside strings.
fn strip_comments(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            out.push(c);
            if c == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i]);
            } else if c == b'"' {
                in_string = false;
            }
        } else if c == b'"' {
            in_string = true;
            out.push(c);
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            out.push(b' ');
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Replaces each `minecraft:model` leaf of definition `v` that names a key of `nodes` with that node.
fn swap_models(v: &mut Value, nodes: &BTreeMap<String, Value>) -> bool {
    if v["type"] == "minecraft:model"
        && let Some(node) = v["model"].as_str().and_then(|m| nodes.get(m))
    {
        *v = node.clone();
        return true;
    }
    match v {
        Value::Object(o) => o.values_mut().fold(false, |a, x| swap_models(x, nodes) | a),
        Value::Array(l) => l.iter_mut().fold(false, |a, x| swap_models(x, nodes) | a),
        _ => false,
    }
}

/// A recipe in 26.3's shape, or why it can't be: 26.3 fails its whole data load on one it can't decode.
fn recipe(from: Version, recipe: &mut Value) -> Result<(), String> {
    let kind = recipe["type"].as_str().unwrap_or("").to_owned();
    let kind = kind.as_str();
    if kind.is_empty() {
        return Err("it has no type".into());
    }
    if v1_20::legacy_smithing(kind) {
        return Err("a smithing recipe with no template has no 26.3 form".into());
    }
    if !v1_21_2::minecraft_type(kind) {
        return Err(format!(
            "recipe type {kind:?} is not a minecraft serializer"
        ));
    }
    if from < v1_20_5::VERSION {
        v1_20_5::upgrade_recipe(recipe);
    } else if v1_20_5::result_before_1_20_5(recipe) {
        return Err("its result names `item`, as before 1.20.5".into());
    }
    // The game looks serializers up by their full id.
    if !kind.contains(':') {
        recipe["type"] = Value::from(format!("minecraft:{kind}"));
    }
    if from < v1_21_2::VERSION && !v1_21_2::upgrade_recipe(recipe) {
        return Err("an ingredient has no 26.3 form".into());
    }
    if from < v1_21_5::VERSION && !v1_21_5::smithing_trim_pattern(recipe) {
        return Err("its template names no trim pattern".into());
    }
    Ok(())
}

/// Carries `jar` over into `out`: every file of `assets/` and `data/`, converted for 26.3 from the version
/// the jar was made for, with `loaded` telling which mods are loaded for load conditions. Files the game
/// would refuse stay out and are listed in the report. A jar that says no version, or one of 26.3, is
/// copied as it is.
pub fn carry_jar(jar: &Path, out: &Path, loaded: &dyn Fn(&str) -> bool) -> Result<Report, String> {
    let mut zip = open(jar)?;
    let names = names(&zip);
    let detected = version::detect(&mut zip, &names);
    let from = detected.unwrap_or(CURRENT);
    let mut report = Report {
        source: detected.map(|v| v.to_string()).unwrap_or_default(),
        ..Report::default()
    };
    // A 1.20 jar's data goes under 1.21's folder names, unless the jar also holds it under the new one.
    let present: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut left = MAX_TOTAL;
    let mut wg = BTreeMap::new();
    let mut textures = BTreeSet::new();
    // The `separate_transforms` item models, by id, as definition nodes, and the definitions written.
    let mut separate: BTreeMap<String, Value> = BTreeMap::new();
    let mut definitions: Vec<String> = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let original = entry.name().map_err(|e| e.to_string())?.into_owned();
        if entry.is_dir() || !(original.starts_with("assets/") || original.starts_with("data/")) {
            continue;
        }
        let renamed = v1_21::renamed_in_1_21(&original)
            .filter(|new| from < v1_21::VERSION && !present.contains(new.as_str()));
        let name = renamed.clone().unwrap_or(original);
        // A 1.20 jar's Forge and Fabric convention tag files are the `c:` ones of 1.21.
        let name = (from < v1_21::VERSION)
            .then_some(&name)
            .and_then(|n| v1_21::convention_path(n))
            .unwrap_or(name);
        // A pre-1.19.3 jar's structure features and their tags go under the folder that renamed them.
        let name = (from < v1_19_3::VERSION)
            .then(|| v1_19_3::renamed(&name))
            .flatten()
            .filter(|n| !present.contains(n.as_str()))
            .unwrap_or(name);
        if !safe(&name) {
            report.left_out.insert(name, "its path is not safe".into());
            continue;
        }
        let limit = MAX_FILE.min(left);
        if entry.size() > limit {
            return Err(format!(
                "{name}: an entry unpacks to more than {limit} bytes: refused"
            ));
        }
        let mut bytes = Vec::new();
        entry
            .by_ref()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("{name}: {e}"))?;
        left = left.saturating_sub(bytes.len() as u64);
        if bytes.len() as u64 > limit {
            return Err(format!(
                "{name}: an entry unpacks to more than {limit} bytes: refused"
            ));
        }
        report.folders_renamed += usize::from(renamed.is_some());
        if from < v1_19_3::VERSION
            && name.ends_with(".json")
            && name.contains("/models/")
            && let Ok(model) = serde_json::from_slice::<Value>(&bytes)
        {
            v1_19_3::model_textures(&model, &mut textures);
        }
        let mut extra = Vec::new();
        let mut separate_model = false;
        if from < v1_21_4::VERSION
            && let Some((ns, item)) = item_model(&name)
            && let Ok(model) = serde_json::from_slice::<Value>(&strip_comments(&bytes))
            && v1_21_4::is_separate_transforms(&model)
        {
            // 26.3 has no such loader: the definition chooses the model by display context instead, and the
            // model file itself is not carried.
            let id = format!("{ns}:item/{item}");
            let (node, models) = v1_21_4::separate_transforms(&id, &model);
            for (suffix, child) in models {
                write_file(
                    &out.join(format!("assets/{ns}/models/item/{item}{suffix}.json")),
                    &pretty(&child),
                )?;
            }
            separate.insert(id, node);
            separate_model = true;
            report.converted += 1;
        }
        if from < v1_21_4::VERSION
            && let Some((ns, item)) = item_model(&name)
        {
            let def = format!("assets/{ns}/items/{item}.json");
            if !present.contains(def.as_str())
                && (ns != "minecraft" || has_overrides(&bytes))
                && let Ok(model) = serde_json::from_slice::<Value>(&strip_comments(&bytes))
            {
                let d = v1_21_4::item_definition(&format!("{ns}:item/{item}"), &model);
                report.item_definitions += 1;
                report.overrides_translated += d.translated;
                if !d.left_out.is_empty() {
                    report.partial.insert(name.clone(), d.left_out);
                }
                extra.push((def, pretty(&d.json)));
            }
        }
        let mut notes = Vec::new();
        match convert(from, &name, &bytes, loaded, &mut notes) {
            Err(why) => {
                report.left_out.insert(name, why);
                continue;
            }
            Ok(Some(new)) => {
                bytes = new;
                report.converted += 1;
            }
            Ok(None) => report.copied += 1,
        }
        if !notes.is_empty() {
            report
                .partial
                .entry(name.clone())
                .or_default()
                .extend(notes);
        }
        if from < CURRENT && worldgen::is_file(&name) {
            wg.insert(name, bytes);
            continue;
        }
        if !separate_model {
            write_file(&out.join(&name), &bytes)?;
        }
        for (name, bytes) in extra {
            write(&out.join(&name), &bytes)?;
            definitions.push(name);
        }
    }
    if !separate.is_empty() {
        for name in &definitions {
            let path = out.join(name);
            let mut def: Value =
                serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                    .map_err(|e| format!("{name}: {e}"))?;
            if swap_models(&mut def, &separate) {
                write(&path, &pretty(&def))?;
            }
        }
    }
    if from < v1_19_3::VERSION
        && let Some(atlas) = v1_19_3::blocks_atlas(&textures, &present)
    {
        let name = "assets/minecraft/atlases/blocks.json";
        // The jar's own list, if it has one, comes first.
        let own = fs::read(out.join(name))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let mut atlas = atlas;
        if let Some(Value::Array(old)) = own.as_ref().and_then(|o| o.get("sources")) {
            let new = atlas["sources"].as_array().cloned().unwrap_or_default();
            atlas["sources"] = Value::Array(old.iter().chain(&new).cloned().collect());
        }
        write(&out.join(name), &pretty(&atlas))?;
        report.converted += 1;
    }
    if !wg.is_empty() {
        for (name, bytes) in worldgen::finish(&wg, &mut report) {
            write_file(&out.join(name), &bytes)?;
        }
    }
    if !report.left_out.is_empty() {
        let gone = left_out_ids(&report.left_out);
        let mut tags = Vec::new();
        tag_files(&out.join("data"), &mut tags);
        for path in tags {
            let Ok(rel) = path.strip_prefix(out) else {
                continue;
            };
            let name = rel.to_string_lossy().replace('\\', "/");
            if let Some(removed) = drop_entries(&path, &name, &gone)? {
                report.partial.entry(name).or_default().extend(removed);
            }
        }
    }
    Ok(report)
}

/// The tag folder (`worldgen/biome`, `recipe`) and id (`ns:path`, `#ns:path` for a tag) of each left-out
/// data file.
fn left_out_ids(left_out: &BTreeMap<String, String>) -> BTreeSet<(String, String)> {
    left_out
        .keys()
        .filter_map(|name| {
            let (ns, rest) = name
                .strip_prefix("data/")?
                .strip_suffix(".json")?
                .split_once('/')?;
            let (hash, rest) = rest.strip_prefix("tags/").map_or(("", rest), |r| ("#", r));
            let kind = if rest.starts_with("worldgen/") { 2 } else { 1 };
            let mut parts = rest.splitn(kind + 1, '/');
            let folder: Vec<&str> = parts.by_ref().take(kind).collect();
            Some((folder.join("/"), format!("{hash}{ns}:{}", parts.next()?)))
        })
        .collect()
}

/// Every `data/<ns>/tags/**.json` under `dir`.
fn tag_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            tag_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "json")
            && path.to_string_lossy().replace('\\', "/").contains("/tags/")
        {
            found.push(path);
        }
    }
}

/// Removes from the tag file at `path` (`name` in the carried folder) its required entries that name a
/// left-out file: 26.3 drops a whole tag that has a required entry it cannot find. `false` for `required`
/// keeps an entry. The removals, or `None` when none.
fn drop_entries(
    path: &Path,
    name: &str,
    gone: &BTreeSet<(String, String)>,
) -> Result<Option<Vec<String>>, String> {
    let Some((_, rest)) = name.split_once("/tags/") else {
        return Ok(None);
    };
    let kind = if rest.starts_with("worldgen/") { 2 } else { 1 };
    let folder = rest
        .splitn(kind + 1, '/')
        .take(kind)
        .collect::<Vec<_>>()
        .join("/");
    let Ok(mut v) = serde_json::from_slice::<Value>(&fs::read(path).map_err(|e| e.to_string())?)
    else {
        return Ok(None);
    };
    let Some(values) = v.get_mut("values").and_then(Value::as_array_mut) else {
        return Ok(None);
    };
    let mut removed = Vec::new();
    values.retain(|e| {
        let (id, required) = match e {
            Value::String(s) => (s.as_str(), true),
            o => (
                o["id"].as_str().unwrap_or_default(),
                o["required"].as_bool().unwrap_or(true),
            ),
        };
        let id = match id.strip_prefix('#') {
            Some(t) if !t.contains(':') => format!("#minecraft:{t}"),
            None if !id.contains(':') => format!("minecraft:{id}"),
            _ => id.to_owned(),
        };
        let hit = required && gone.contains(&(folder.clone(), id.clone()));
        if hit {
            removed.push(format!("entry {id} dropped: its file is left out"));
        }
        !hit
    });
    if removed.is_empty() {
        return Ok(None);
    }
    write(path, &pretty(&v))?;
    Ok(Some(removed))
}

/// `(namespace, item)` of `assets/<ns>/models/item/<item>.json`.
fn item_model(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("assets/")?;
    let (ns, rest) = rest.split_once('/')?;
    let item = rest.strip_prefix("models/item/")?.strip_suffix(".json")?;
    Some((ns, item))
}

fn has_overrides(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .is_ok_and(|m| m["overrides"].as_array().is_some_and(|o| !o.is_empty()))
}

/// A file of the carried folder; a tag file that two of the jar's files map to (`data/forge/tags/...` and
/// `data/c/tags/...`) holds the values of both.
fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let both = fs::read(path).ok().and_then(|old| {
        let (mut old, new): (Value, Value) = (
            serde_json::from_slice(&old).ok()?,
            serde_json::from_slice(bytes).ok()?,
        );
        let values = old.get_mut("values")?.as_array_mut()?;
        for v in new.get("values")?.as_array()? {
            if !values.contains(v) {
                values.push(v.clone());
            }
        }
        Some(pretty(&old))
    });
    write(path, both.as_deref().unwrap_or(bytes))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Makes `dest` hold `jar` carried, unless it already does: a folder is kept when its stamp names
/// [`CARRY_VERSION`] and every mod id `loaded` was asked about in the build, with the answer it got,
/// still gets that answer (load conditions are settled in the copy). Built in a folder beside it and
/// renamed into place, so a load never reads a half-built one. The report when it built, `None` when it
/// reused.
pub fn ensure_carried(
    jar: &Path,
    dest: &Path,
    loaded: &dyn Fn(&str) -> bool,
) -> Result<Option<Report>, String> {
    let current = |dir: &Path| {
        let stamp = fs::read_to_string(dir.join(STAMP)).unwrap_or_default();
        let mut lines = stamp.lines();
        lines.next() == Some(&CARRY_VERSION.to_string())
            && lines.all(|l| {
                l.split_once('=')
                    .is_some_and(|(id, answer)| answer == loaded(id).to_string())
            })
    };
    if current(dest) {
        return Ok(None);
    }
    let mut tmp: PathBuf = dest.to_path_buf();
    tmp.as_mut_os_string()
        .push(format!(".building-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let asked = std::cell::RefCell::new(BTreeMap::new());
    let report = carry_jar(jar, &tmp, &|id| {
        let answer = loaded(id);
        asked.borrow_mut().insert(id.to_owned(), answer);
        answer
    })?;
    let mut stamp = CARRY_VERSION.to_string();
    for (id, answer) in asked.into_inner() {
        stamp.push_str(&format!("\n{id}={answer}"));
    }
    let mut warnings = report.warnings().join("\n");
    warnings.push('\n');
    write(&tmp.join(WARNINGS), warnings.as_bytes())?;
    write(&tmp.join(STAMP), stamp.as_bytes())?;
    // A stale folder goes first; another load may have built it meanwhile, which is as good.
    let _ = fs::remove_dir_all(dest);
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_dir_all(&tmp);
        if !current(dest) {
            return Err(format!("{}: {e}", dest.display()));
        }
    }
    Ok(Some(report))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod oracle;
