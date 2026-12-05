//! Oracle: vanilla's own data of an older version, carried, equals 26.3's file of the same name where the
//! carry converts it: the item stacks, item predicates and loot functions of 1.20.5's components and
//! 1.21's enchantments, and advancement triggers' predicates ([`fragments`]) are compared, as JSON values, to 26.3's. The rest of a file is not:
//! vanilla's data generator writes other things differently in every version. A file whose fragments differ
//! because vanilla changed its content is listed in `vanilla-known-diff.txt` with the reason.
use super::*;
use serde_json::json;
use std::io::{Cursor, Write};

const KNOWN: &str = include_str!("../tests-data/vanilla-known-diff.txt");
/// The data folders the oracle covers, as 1.20 names them and as 1.21 and later do.
const FOLDERS: [(&str, &str); 3] = [
    ("recipes", "recipe"),
    ("loot_tables", "loot_table"),
    ("advancements", "advancement"),
];

type Inner = zip::ZipArchive<Cursor<Vec<u8>>>;

/// The real server jar inside a bundler jar.
fn inner(outer: &Path, version: &str) -> Inner {
    let mut zip = zip::ZipArchive::new(fs::File::open(outer).unwrap()).unwrap();
    let mut bytes = Vec::new();
    zip.by_name(&format!("META-INF/versions/{version}/server-{version}.jar"))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    zip::ZipArchive::new(Cursor::new(bytes)).unwrap()
}

/// `data/minecraft/<folder>/**.json` of a server jar, by name, folders as `folders` names them.
fn files(zip: &mut Inner, folders: &[&str]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for i in 0..zip.len() {
        let mut e = zip.by_index(i).unwrap();
        let name = e.name().unwrap().into_owned();
        let ours = name.strip_prefix("data/minecraft/").is_some_and(|r| {
            name.ends_with(".json") && folders.iter().any(|f| r.starts_with(&format!("{f}/")))
        });
        if ours {
            let mut b = Vec::new();
            e.read_to_end(&mut b).unwrap();
            out.insert(name, b);
        }
    }
    out
}

fn dir_files(dir: &Path, base: &Path, out: &mut BTreeMap<String, Value>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            dir_files(&p, base, out);
        } else if p.extension().is_some_and(|x| x == "json") {
            let name = p
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(
                name,
                serde_json::from_slice(&fs::read(&p).unwrap()).unwrap(),
            );
        }
    }
}

const FUNCTIONS: [&str; 22] = [
    "block_state_property",
    "match_block",
    "alternative",
    "any_of",
    "reference",
    "value_check",
    "int_value_check",
    "random_chance_with_looting",
    "random_chance_with_enchanted_bonus",
    "looting_enchant",
    "enchanted_count_increase",
    "table_bonus",
    "set_nbt",
    "set_custom_data",
    "copy_nbt",
    "copy_custom_data",
    "enchant_randomly",
    "enchant_with_levels",
    "set_enchantments",
    "set_potion",
    "set_lore",
    "set_name",
];

/// The condition fields of an advancement trigger the carry converts: its loot predicates, damage and
/// location predicates, and the recipe it names.
const TRIGGER_FIELDS: [&str; 20] = [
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
    "victims",
    "damage",
    "killing_blow",
    "start_position",
    "recipe",
    "recipes",
    "recipe_id",
    "fired_from_weapon",
];

fn name_of(v: &Value, key: &str) -> Option<String> {
    let s = v.get(key)?.as_str()?;
    Some(s.strip_prefix("minecraft:").unwrap_or(s).to_owned())
}

/// What the carry converts, found where vanilla puts it: recipe results, advancement icons, trigger
/// items, `match_tool` predicates, equipment slots, and the loot functions of [`FUNCTIONS`].
fn fragments(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| fragments(x, out)),
        Value::Object(o) => {
            let function = name_of(v, "function").or_else(|| name_of(v, "type"));
            if function.is_some_and(|f| FUNCTIONS.contains(&f.as_str())) {
                out.push(canon(v, false));
            }
            if name_of(v, "condition")
                .or_else(|| name_of(v, "type"))
                .as_deref()
                == Some("match_tool")
                && let Some(p) = o.get("predicate")
            {
                out.push(canon(p, false));
            }
            if let (Some(trigger), Some(Value::Object(c))) = (o.get("trigger"), o.get("conditions"))
            {
                let picked: serde_json::Map<String, Value> = c
                    .iter()
                    .filter(|(k, _)| TRIGGER_FIELDS.contains(&k.as_str()))
                    .map(|(k, x)| (k.clone(), x.clone()))
                    .collect();
                if !picked.is_empty() {
                    out.push(canon(
                        &json!({"trigger": trigger, "conditions": picked}),
                        false,
                    ));
                }
            }
            for (k, x) in o {
                match (k.as_str(), x) {
                    ("result" | "icon", _) => out.push(canon(x, true)),
                    ("item" | "rod" | "equipment" | "minecraft:equipment", Value::Object(_)) => {
                        out.push(canon(x, false))
                    }
                    ("items", Value::Array(l)) if l.iter().all(Value::is_object) => {
                        out.push(canon(x, false))
                    }
                    _ => {}
                }
                fragments(x, out);
            }
        }
        _ => {}
    }
}

/// `v` with what 26.3's codecs read alike written one way: numbers by value, an item stack's bare id
/// (`stack`) as `{"id"}` and its `count` of 1 as none, a one-element `items`/`options` list as its
/// element (the registry-list codec reads either), `set_enchantments`' `add: false` as none (its default).
fn canon(v: &Value, stack: bool) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => json!(f as i64),
            _ => v.clone(),
        },
        Value::String(s) if stack => json!({ "id": s }),
        Value::Array(a) => Value::Array(a.iter().map(|x| canon(x, false)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, x)| !(stack && *k == "count" && canon(x, false) == json!(1)))
                .filter(|(k, x)| !(*k == "add" && **x == json!(false)))
                .map(|(k, x)| {
                    let x = canon(x, false);
                    match (k.as_str(), x) {
                        (
                            "items" | "options" | "blocks" | "biomes" | "structures",
                            Value::Array(l),
                        ) if l.len() == 1 => (k.clone(), l.into_iter().next().unwrap()),
                        (_, x) => (k.clone(), x),
                    }
                })
                .collect(),
        ),
        _ => v.clone(),
    }
}

fn fragments_of(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    fragments(v, &mut out);
    out
}

/// The oracle's counts for one version.
#[derive(Default)]
struct Counts {
    equal: usize,
    known: usize,
    no_fragments: usize,
    failing: Vec<String>,
}

/// Runs `version`'s data through the carry and compares it to 26.3's.
fn run(version: &str, pack_format: u32, jars: &Path, current: &mut Inner) -> Counts {
    let old_names: Vec<&str> = FOLDERS.iter().map(|f| f.0).collect();
    let new_names: Vec<&str> = FOLDERS.iter().map(|f| f.1).collect();
    let mut old = inner(&jars.join(version).join("server.jar"), version);
    let old_files = files(
        &mut old,
        if pack_format < 45 {
            &old_names
        } else {
            &new_names
        },
    );
    let new_files = files(current, &new_names);
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("vanilla.jar");
    let mut w = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
    let opt = zip::write::SimpleFileOptions::default();
    w.start_file("pack.mcmeta", opt).unwrap();
    w.write_all(
        format!(r#"{{"pack":{{"pack_format":{pack_format},"description":""}}}}"#).as_bytes(),
    )
    .unwrap();
    for (n, b) in &old_files {
        w.start_file(n, opt).unwrap();
        w.write_all(b).unwrap();
    }
    w.finish().unwrap();
    let out = dir.path().join("out");
    let report = carry_jar(&jar, &out, &|_| false).unwrap();
    assert!(!report.source.is_empty(), "version not detected");
    let mut carried = BTreeMap::new();
    dir_files(&out, &out, &mut carried);
    if let Some(d) = std::env::var_os("SUNRISE_ORACLE_DUMP") {
        // For hand inspection: the carried files and 26.3's, side by side.
        let d = Path::new(&d).join(version);
        for (n, v) in &new_files {
            write(&d.join("26.3").join(n), v).unwrap();
        }
        for (n, v) in &carried {
            write(&d.join("carried").join(n), &pretty(v)).unwrap();
        }
    }
    let known: Vec<(&str, &str)> = KNOWN
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut p = l.splitn(3, ' ');
            (p.next()? == version).then_some(())?;
            Some((p.next()?, p.next()?))
        })
        .collect();
    let listed = |name: &str| {
        known.iter().position(|(p, _)| {
            p.strip_suffix('*')
                .map_or(*p == name, |pre| name.starts_with(pre))
        })
    };
    let mut counts = Counts::default();
    let mut used = BTreeSet::new();
    for name in old_files.keys() {
        let new_name = FOLDERS.iter().fold(name.clone(), |n, (o, s)| {
            n.replacen(&format!("minecraft/{o}/"), &format!("minecraft/{s}/"), 1)
        });
        let Some(theirs) = new_files
            .get(&new_name)
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        else {
            let row = listed(&new_name);
            used.extend(row);
            match row {
                Some(_) => counts.known += 1,
                None => counts
                    .failing
                    .push(format!("{new_name}: not in 26.3 and not listed")),
            }
            continue;
        };
        let Some(ours) = carried.get(&new_name) else {
            counts.failing.push(format!(
                "{new_name}: left out: {}",
                report.left_out.get(&new_name).map_or("?", String::as_str)
            ));
            continue;
        };
        let (a, b) = (fragments_of(ours), fragments_of(&theirs));
        if a.is_empty() && b.is_empty() {
            counts.no_fragments += 1;
            continue;
        }
        match (a == b, listed(&new_name)) {
            (true, None) => counts.equal += 1,
            (false, Some(row)) => {
                counts.known += 1;
                used.insert(row);
            }
            (true, Some(_)) => counts
                .failing
                .push(format!("{new_name}: listed as changed but equal")),
            (false, None) => {
                let at = a.iter().zip(&b).position(|(x, y)| x != y);
                let first = at.map_or(format!("{} vs {} fragments", a.len(), b.len()), |i| {
                    format!("ours {} theirs {}", a[i], b[i])
                });
                counts.failing.push(format!("{new_name}: {first}"));
            }
        }
    }
    for (i, (p, _)) in known.iter().enumerate() {
        if !used.contains(&i) {
            counts
                .failing
                .push(format!("known-diff row {p} matches no differing file"));
        }
    }
    counts
}

fn vanilla_jars() -> Option<PathBuf> {
    let dir = std::env::var_os("SUNRISE_VANILLA_JARS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/vanilla-jars"));
    dir.is_dir().then_some(dir)
}

fn jar_26_3() -> Option<PathBuf> {
    let p = std::env::var_os("SUNRISE_SERVER_JAR_26_3")
        .map(PathBuf::from)
        .or_else(|| {
            Some(
                PathBuf::from(std::env::var_os("HOME")?)
                    .join(".local/share/horizon-launcher/server-jars/26.3.jar"),
            )
        })?;
    p.is_file().then_some(p)
}

/// 1.20.1's and 1.21.1's recipes, loot tables and advancements, carried, against 26.3's.
#[test]
#[ignore = "needs vanilla server jars in .local/vanilla-jars (SUNRISE_VANILLA_JARS) and 26.3's (SUNRISE_SERVER_JAR_26_3)"]
fn vanilla_data_carries_to_26_3() {
    let (Some(jars), Some(current)) = (vanilla_jars(), jar_26_3()) else {
        eprintln!("skipped: vanilla jars not found");
        return;
    };
    let mut failed = Vec::new();
    for (version, pack) in [("1.20.1", 15), ("1.21.1", 48)] {
        if !jars.join(version).join("server.jar").is_file() {
            eprintln!("skipped {version}: no jar");
            continue;
        }
        let c = run(version, pack, &jars, &mut inner(&current, "26.3"));
        eprintln!(
            "{version}: equal {}, known diff {}, failing {}, no fragments {}",
            c.equal,
            c.known,
            c.failing.len(),
            c.no_fragments
        );
        failed.extend(c.failing.iter().map(|f| format!("{version} {f}")));
    }
    assert!(failed.is_empty(), "{}\n", failed.join("\n"));
}
