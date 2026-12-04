use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sunrise_glsl_front::env::{
    BufferPolicy, CompatMatrixMode, ComputeEnv, Environment, FragmentEnv, GeometryFoldConfig,
    ImagePolicy, ImplicitVertexInput, LooseUniformPackConfig, PrefixUniformField, SamplerPolicy,
    UniformPolicy, UniformRouteGroup, ValueTy, VertexEnv, VertexInputSpec,
};
use sunrise_glsl_front::pp::condition::{Conditionals, eval_condition};
use sunrise_glsl_front::pp::macros::Macros;
use sunrise_glsl_front::pp::{
    DialectPolicy, IncludeError, IncludeRequest, IncludeResolver, MacroDefine, ResolvedInclude,
};
use sunrise_glsl_front::stage::StageKind;
use sunrise_glsl_front::types::{ImageFormat, ScalarTy, VecSize};

// Exceeds every IRIS_VERSION threshold across the four packs (highest is 11103 in Complementary).
pub const RUNTIME_IRIS_VERSION: &str = "11107";

pub const MOD_PREFIXES: [&str; 3] = ["dh_", "clrwl_", "physics_ocean"];

const RENDER_STAGES: [&str; 24] = [
    "NONE",
    "SKY",
    "SUNSET",
    "CUSTOM_SKY",
    "SUN",
    "MOON",
    "STARS",
    "VOID",
    "TERRAIN_SOLID",
    "TERRAIN_CUTOUT_MIPPED",
    "TERRAIN_CUTOUT",
    "ENTITIES",
    "BLOCK_ENTITIES",
    "DESTROY",
    "OUTLINE",
    "DEBUG",
    "HAND_SOLID",
    "TERRAIN_TRANSLUCENT",
    "TRIPWIRE",
    "PARTICLES",
    "CLOUDS",
    "RAIN_SNOW",
    "WORLD_BORDER",
    "HAND_TRANSLUCENT",
];

const DH_BLOCK_MATERIALS: [&str; 16] = [
    "UNKNOWN",
    "LEAVES",
    "STONE",
    "WOOD",
    "METAL",
    "DIRT",
    "LAVA",
    "DEEPSLATE",
    "SNOW",
    "SAND",
    "TERRACOTTA",
    "NETHER_STONE",
    "WATER",
    "GRASS",
    "AIR",
    "ILLUMINATED",
];

const BIOME_CATEGORIES: [&str; 19] = [
    "NONE",
    "TAIGA",
    "EXTREME_HILLS",
    "JUNGLE",
    "MESA",
    "PLAINS",
    "SAVANNA",
    "ICY",
    "THE_END",
    "BEACH",
    "FOREST",
    "OCEAN",
    "DESERT",
    "RIVER",
    "SWAMP",
    "MUSHROOM",
    "NETHER",
    "MOUNTAIN",
    "UNDERGROUND",
];

const DIMENSION_FOLDERS: [&str; 4] = ["", "world0", "world-1", "world1"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessConfig {
    Bare,
    Runtime,
    Profiles,
}

impl HarnessConfig {
    pub fn from_env() -> Self {
        match std::env::var("SUNRISE_REAL_PACKS_CONFIG")
            .unwrap_or_else(|_| "bare".to_owned())
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "bare" => Self::Bare,
            "runtime" => Self::Runtime,
            "profiles" => Self::Profiles,
            other => panic!(
                "unknown SUNRISE_REAL_PACKS_CONFIG `{other}` (use `bare`, `runtime`, or `profiles`)"
            ),
        }
    }

    pub fn is_runtime_like(self) -> bool {
        matches!(self, Self::Runtime | Self::Profiles)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bare => "bare",
            Self::Runtime => "runtime",
            Self::Profiles => "profiles",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProgramFilter {
    pack_sub: String,
    prog_sub: Option<String>,
}

impl ProgramFilter {
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("SUNRISE_REAL_PACKS_ONLY").ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(match trimmed.split_once('/') {
            Some((pack, prog)) => Self {
                pack_sub: pack.to_ascii_lowercase(),
                prog_sub: Some(prog.to_ascii_lowercase()),
            },
            None => Self {
                pack_sub: trimmed.to_ascii_lowercase(),
                prog_sub: None,
            },
        })
    }

    pub fn filter_pack(&self, pack: &mut DiscoveredPack) -> bool {
        let pack_lower = pack.name.to_ascii_lowercase();
        match &self.prog_sub {
            Some(prog_sub) => {
                if !self.pack_sub.is_empty() && !pack_lower.contains(&self.pack_sub) {
                    return false;
                }
                if !prog_sub.is_empty() {
                    pack.programs
                        .retain(|p| p.name.to_ascii_lowercase().contains(prog_sub));
                }
                !pack.programs.is_empty()
            }
            None => {
                if pack_lower.contains(&self.pack_sub) {
                    return true;
                }
                pack.programs
                    .retain(|p| p.name.to_ascii_lowercase().contains(&self.pack_sub));
                !pack.programs.is_empty()
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct StageFile {
    pub stage: StageKind,
    pub rel_path: String,
    pub dir: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct ProgramEntry {
    pub name: String,
    pub stem: String,
    pub stages: Vec<StageFile>,
}

impl ProgramEntry {
    pub fn has_tessellation(&self) -> bool {
        self.stages
            .iter()
            .any(|s| matches!(s.stage, StageKind::TessControl | StageKind::TessEvaluation))
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPack {
    pub name: String,
    pub report_stem: String,
    pub profile_note: Option<String>,
    pub shaders_root: PathBuf,
    pub programs: Vec<ProgramEntry>,
    pub image_formats: BTreeMap<String, ImageFormat>,
    pub runtime_feature_flags: Vec<String>,
    pub disabled_programs: BTreeSet<String>,
    pub option_overrides: BTreeMap<String, String>,
    pub option_value_count: usize,
    pub option_switch_count: usize,
}

impl DiscoveredPack {
    pub fn is_program_disabled(&self, prog: &ProgramEntry) -> bool {
        if self.disabled_programs.contains(&prog.name)
            || self.disabled_programs.contains(&prog.stem)
        {
            return true;
        }
        // Match compute shaders whose base pass is disabled (e.g. world0/deferred1.csh or prepare4_a).
        if let Some(base) = prog.name.strip_suffix(".csh")
            && self.disabled_programs.contains(base)
        {
            return true;
        }
        if let Some(base) = strip_compute_suffix(&prog.name)
            && self.disabled_programs.contains(base)
        {
            return true;
        }
        if let Some(base) = strip_compute_suffix(&prog.stem)
            && self.disabled_programs.contains(base)
        {
            return true;
        }
        false
    }
}

fn strip_compute_suffix(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let len = bytes.len();
    if len >= 3 && bytes[len - 2] == b'_' && bytes[len - 1].is_ascii_lowercase() {
        Some(&name[..len - 2])
    } else {
        None
    }
}

pub fn mod_prefix_for_stem(stem: &str) -> Option<&'static str> {
    MOD_PREFIXES
        .iter()
        .copied()
        .find(|prefix| stem.starts_with(prefix))
}

struct ProfileSpec {
    suffix: &'static str,
    profile_name: &'static str,
    extra: &'static [(&'static str, &'static str)],
    description: &'static str,
}

fn non_default_profiles_for(pack_name: &str) -> Vec<ProfileSpec> {
    let lower = pack_name.to_ascii_lowercase();
    if lower.starts_with("bsl") {
        vec![ProfileSpec {
            suffix: "ULTRA_MCBL",
            profile_name: "ULTRA",
            extra: &[("MULTICOLORED_BLOCKLIGHT", "true")],
            description: "profile.ULTRA + MULTICOLORED_BLOCKLIGHT=true",
        }]
    } else if lower.starts_with("complementary") {
        vec![ProfileSpec {
            suffix: "COMPLEMENTARY",
            profile_name: "COMPLEMENTARY",
            extra: &[],
            description: "profile.COMPLEMENTARY (COLORED_LIGHTING=512, WORLD_SPACE_REFLECTIONS=1)",
        }]
    } else if lower.starts_with("rethinking") {
        vec![ProfileSpec {
            suffix: "ULTRA_MB",
            profile_name: "ULTRA",
            extra: &[("MOTION_BLURRING", "true")],
            description: "profile.ULTRA (VX_VOL_SIZE=2, GI_STRENGTH=1, PER_PIXEL_LIGHT, VOXEL_RT_REFLECTIONS) + MOTION_BLURRING=true",
        }]
    } else if lower.starts_with("shrimple") {
        vec![
            ProfileSpec {
                suffix: "LIGHTS",
                profile_name: "LIGHTS",
                extra: &[],
                description: "profile.LIGHTS (LIGHTING_MODE=2 floodfill, LPV_SIZE=2)",
            },
            ProfileSpec {
                suffix: "RTX",
                profile_name: "RTX",
                extra: &[],
                description: "profile.RTX (LIGHTING_MODE=3 ray-traced, LPV_SIZE=2)",
            },
        ]
    } else {
        Vec::new()
    }
}

pub fn discover_packs(root: &Path, config: HarnessConfig) -> Vec<DiscoveredPack> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", root.display()))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join("shaders").is_dir())
        .collect();
    dirs.sort();

    let mut out = Vec::new();
    for dir in dirs {
        let base_name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_owned();
        if config == HarnessConfig::Profiles {
            let specs = non_default_profiles_for(&base_name);
            let props_text = read_text_lossy(&dir.join("shaders").join("shaders.properties"));
            let raw_profiles = parse_raw_profiles(&props_text);
            for spec in specs {
                let mut overrides = resolve_profile(&raw_profiles, spec.profile_name, 0);
                for &(k, v) in spec.extra {
                    overrides.insert(k.to_owned(), v.to_owned());
                }
                let display = format!("{base_name} [{}]", spec.suffix);
                let stem = format!("{base_name}__{}", spec.suffix);
                out.push(load_pack(
                    &dir,
                    config,
                    display,
                    stem,
                    Some(spec.description.to_owned()),
                    overrides,
                ));
            }
        } else {
            out.push(load_pack(
                &dir,
                config,
                base_name.clone(),
                base_name,
                None,
                BTreeMap::new(),
            ));
        }
    }
    out
}

fn parse_raw_profiles(props_text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw in props_text.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("profile.") else {
            continue;
        };
        let Some((name, val)) = rest.split_once('=') else {
            continue;
        };
        map.insert(name.trim().to_owned(), val.trim().to_owned());
    }
    map
}

fn resolve_profile(
    profiles: &BTreeMap<String, String>,
    name: &str,
    depth: usize,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if depth >= 8 {
        return out;
    }
    let Some(body) = profiles.get(name) else {
        return out;
    };
    for tok in body.split_whitespace() {
        if let Some(parent) = tok.strip_prefix("profile.") {
            out.extend(resolve_profile(profiles, parent, depth + 1));
        } else if let Some(off) = tok.strip_prefix('!') {
            if !off.starts_with("program.") {
                out.insert(off.to_owned(), "false".to_owned());
            }
        } else if let Some((k, v)) = tok.split_once('=').or_else(|| tok.split_once(':')) {
            out.insert(k.to_owned(), v.to_owned());
        } else {
            out.insert(tok.to_owned(), "true".to_owned());
        }
    }
    out
}

fn load_pack(
    pack_dir: &Path,
    config: HarnessConfig,
    name: String,
    report_stem: String,
    profile_note: Option<String>,
    option_overrides: BTreeMap<String, String>,
) -> DiscoveredPack {
    let shaders_root = pack_dir.join("shaders");
    let programs = discover_programs(&shaders_root, &option_overrides);
    let (mut option_switches, mut option_values) = scan_pack_options(&shaders_root);
    for (k, v) in &option_overrides {
        match v.as_str() {
            "true" => {
                option_switches.insert(k.clone());
            }
            "false" => {
                option_switches.remove(k);
            }
            _ => {
                option_values.insert(k.clone(), v.clone());
            }
        }
    }
    let parsed_props =
        parse_shaders_properties(&shaders_root, config, &option_switches, &option_values);

    DiscoveredPack {
        name,
        report_stem,
        profile_note,
        shaders_root,
        programs,
        image_formats: parsed_props.image_formats,
        runtime_feature_flags: parsed_props.feature_flags,
        disabled_programs: parsed_props.disabled_programs,
        option_overrides,
        option_value_count: option_values.len(),
        option_switch_count: option_switches.len(),
    }
}

struct ParsedProperties {
    image_formats: BTreeMap<String, ImageFormat>,
    feature_flags: Vec<String>,
    disabled_programs: BTreeSet<String>,
}

fn parse_shaders_properties(
    shaders_root: &Path,
    config: HarnessConfig,
    option_switches: &BTreeSet<String>,
    option_values: &BTreeMap<String, String>,
) -> ParsedProperties {
    let mut image_formats = BTreeMap::new();
    for i in 0..16 {
        image_formats.insert(format!("colorimg{i}"), ImageFormat::Rgba16f);
    }
    for i in 0..8 {
        image_formats.insert(format!("shadowcolorimg{i}"), ImageFormat::Rgba16f);
    }
    let mut feature_flags = BTreeSet::new();
    let mut program_enables: BTreeMap<String, String> = BTreeMap::new();

    let props_path = shaders_root.join("shaders.properties");
    if !props_path.is_file() {
        return ParsedProperties {
            image_formats,
            feature_flags: Vec::new(),
            disabled_programs: BTreeSet::new(),
        };
    }
    let text = read_text_lossy(&props_path);

    let mut macros = Macros::default();
    for def in base_defines(config) {
        macros.define(def.name, def.value);
    }
    for name in option_switches {
        macros.define(name.clone(), "");
    }
    for (name, val) in option_values {
        macros.define(name.clone(), val.clone());
    }

    let mut conds = Conditionals::default();
    let mut lines = text.lines();
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        let active = conds.active();

        if let Some(after_hash) = line.strip_prefix('#') {
            if let Some((word, rest)) = split_prop_directive(after_hash) {
                apply_prop_directive(word, rest, &mut conds, &mut macros);
            }
            continue;
        }
        if !active || line.is_empty() {
            continue;
        }

        let mut logical = line.to_owned();
        while ends_with_continuation(&logical) {
            logical.pop();
            let Some(next_raw) = lines.next() else {
                break;
            };
            let next = next_raw.trim();
            if let Some(after_hash) = next.strip_prefix('#') {
                if let Some((word, rest)) = split_prop_directive(after_hash) {
                    apply_prop_directive(word, rest, &mut conds, &mut macros);
                }
                break;
            }
            logical.push_str(next);
        }

        let Some((raw_key, raw_val)) = logical.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key.is_empty() {
            continue;
        }

        if let Some(img_name) = key.strip_prefix("image.") {
            let tokens: Vec<&str> = val.split_whitespace().collect();
            if let Some(internal) = tokens.get(2)
                && let Some(fmt) = ImageFormat::parse(&internal.to_ascii_lowercase())
            {
                image_formats.insert(img_name.trim().to_owned(), fmt);
            }
        } else if key == "iris.features.required" || key == "iris.features.optional" {
            for flag in val.split_whitespace() {
                let upper = flag.to_ascii_uppercase();
                // Tessellation stays disabled in the runtime configuration.
                if upper.contains("TESSEL") {
                    continue;
                }
                let macro_name = format!("IRIS_FEATURE_{upper}");
                if config.is_runtime_like() {
                    macros.define(macro_name.clone(), "");
                }
                feature_flags.insert(macro_name);
            }
        } else if let Some(rest) = key.strip_prefix("program.")
            && let Some(prog_name) = rest.strip_suffix(".enabled")
        {
            program_enables.insert(prog_name.trim().to_owned(), val.to_owned());
        }
    }

    // Also collect image formats from inactive branches so optional image declarations still resolve.
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("image.")
            && let Some((name, val)) = rest.split_once('=')
        {
            let tokens: Vec<&str> = val.split_whitespace().collect();
            if let Some(internal) = tokens.get(2)
                && let Some(fmt) = ImageFormat::parse(&internal.to_ascii_lowercase())
            {
                image_formats.entry(name.trim().to_owned()).or_insert(fmt);
            }
        }
    }

    // Build boolean-friendly macro table for `program.<name>.enabled = <expr>` evaluation.
    let mut enable_macros = Macros::default();
    enable_macros.define("true", "1");
    enable_macros.define("false", "0");
    for name in macros.names() {
        let val = macros.get(name).unwrap_or("");
        if val.is_empty() {
            enable_macros.define(name.to_owned(), "1");
        } else {
            enable_macros.define(name.to_owned(), val.to_owned());
        }
    }

    let mut disabled_programs = BTreeSet::new();
    for (prog, expr) in program_enables {
        let enabled = eval_program_enabled(&expr, &enable_macros);
        if !enabled {
            disabled_programs.insert(prog);
        }
    }

    ParsedProperties {
        image_formats,
        feature_flags: feature_flags.into_iter().collect(),
        disabled_programs,
    }
}

fn eval_program_enabled(expr: &str, macros: &Macros) -> bool {
    let trimmed = expr.trim();
    if trimmed.eq_ignore_ascii_case("false") || trimmed == "0" {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("true") || trimmed == "1" {
        return true;
    }
    eval_condition(trimmed, macros).is_ok_and(|v| v != 0)
}

fn split_prop_directive(after_hash: &str) -> Option<(&str, &str)> {
    let s = after_hash.trim_start();
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    let word = &s[..end];
    if matches!(
        word,
        "if" | "ifdef" | "ifndef" | "elif" | "else" | "endif" | "define" | "undef"
    ) {
        Some((word, s[end..].trim()))
    } else {
        None
    }
}

fn apply_prop_directive(word: &str, rest: &str, conds: &mut Conditionals, macros: &mut Macros) {
    let res = conds.apply_with(word, |kind| match kind {
        "ifdef" => Ok(rest
            .split_whitespace()
            .next()
            .is_some_and(|n| macros.is_defined(n))),
        "ifndef" => Ok(rest
            .split_whitespace()
            .next()
            .is_none_or(|n| !macros.is_defined(n))),
        _ => Ok(eval_condition(rest, macros).unwrap_or(0) != 0),
    });
    if matches!(res, Ok(false)) && conds.active() {
        match word {
            "define" => {
                let _ = macros.define_line(rest);
            }
            "undef" => {
                if let Some(name) = rest.split_whitespace().next() {
                    macros.undef(name);
                }
            }
            _ => {}
        }
    }
}

fn ends_with_continuation(line: &str) -> bool {
    line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

fn discover_programs(
    shaders_root: &Path,
    option_overrides: &BTreeMap<String, String>,
) -> Vec<ProgramEntry> {
    let mut programs = Vec::new();

    for dim in DIMENSION_FOLDERS {
        let folder = if dim.is_empty() {
            shaders_root.to_path_buf()
        } else {
            shaders_root.join(dim)
        };
        if !folder.is_dir() {
            continue;
        }

        let mut graphics_by_stem: BTreeMap<String, Vec<StageFile>> = BTreeMap::new();
        let mut compute_by_stem: BTreeMap<String, StageFile> = BTreeMap::new();

        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .collect();
        paths.sort();

        for path in paths {
            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(stage) = stage_from_ext(ext) else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let rel_path = if dim.is_empty() {
                file_name.to_owned()
            } else {
                format!("{dim}/{file_name}")
            };
            let raw_source = read_text_lossy(&path);
            let source = apply_option_overrides(&raw_source, option_overrides);
            let sf = StageFile {
                stage,
                rel_path,
                dir: dim.to_owned(),
                source,
            };
            if stage == StageKind::Compute {
                compute_by_stem.insert(stem.to_owned(), sf);
            } else {
                graphics_by_stem
                    .entry(stem.to_owned())
                    .or_default()
                    .push(sf);
            }
        }

        let all_stems: BTreeSet<String> = graphics_by_stem
            .keys()
            .chain(compute_by_stem.keys())
            .cloned()
            .collect();

        for stem in all_stems {
            let has_graphics = graphics_by_stem.contains_key(&stem);
            if let Some(mut stages) = graphics_by_stem.remove(&stem) {
                stages.sort_by_key(|s| stage_sort_key(s.stage));
                let prog_name = if dim.is_empty() {
                    stem.clone()
                } else {
                    format!("{dim}/{stem}")
                };
                programs.push(ProgramEntry {
                    name: prog_name,
                    stem: stem.clone(),
                    stages,
                });
            }
            // Compute stages run in separate pipelines even when sharing a stem (e.g. deferred1.csh).
            if let Some(cs) = compute_by_stem.remove(&stem) {
                let prog_name = if dim.is_empty() {
                    if has_graphics {
                        format!("{stem}.csh")
                    } else {
                        stem.clone()
                    }
                } else if has_graphics {
                    format!("{dim}/{stem}.csh")
                } else {
                    format!("{dim}/{stem}")
                };
                programs.push(ProgramEntry {
                    name: prog_name,
                    stem: stem.clone(),
                    stages: vec![cs],
                });
            }
        }
    }

    programs
}

struct OptDecl<'a> {
    name: &'a str,
    value: Option<(&'a str, usize)>,
    commented: bool,
    has_values: bool,
}

fn parse_opt_decl(line: &str) -> Option<OptDecl<'_>> {
    let body = line.trim_start();
    let (commented, code) = match body.strip_prefix("//") {
        Some(rest) => (true, rest.trim_start()),
        None => (false, body),
    };
    let offset = |part: &str| part.as_ptr() as usize - line.as_ptr() as usize;
    if let Some(rest) = code.strip_prefix('#') {
        let rest = rest.trim_start().strip_prefix("define")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let (code, comment) = rest.split_once("//").unwrap_or((rest, ""));
        let mut words = code.split_whitespace();
        let name = words.next()?;
        let value = words.next();
        if words.next().is_some() {
            return None;
        }
        let has_values = comment.contains('[') && comment.contains(']');
        return Some(OptDecl {
            name,
            value: value.map(|v| (v, offset(v))),
            commented,
            has_values,
        });
    }
    if commented {
        return None;
    }
    let rest = code.strip_prefix("const")?;
    let (decl, comment) = rest.split_once("//").unwrap_or((rest, ""));
    let (left, right) = decl.split_once('=')?;
    let mut words = left.split_whitespace();
    let (Some(ty), Some(name), None) = (words.next(), words.next(), words.next()) else {
        return None;
    };
    let value = right.trim().strip_suffix(';')?.trim_end();
    if value.is_empty() || value.contains(char::is_whitespace) {
        return None;
    }
    let is_bool = ty == "bool" && matches!(value, "true" | "false");
    let has_values = is_bool || (comment.contains('[') && comment.contains(']'));
    Some(OptDecl {
        name,
        value: Some((value, offset(value))),
        commented: false,
        has_values,
    })
}

pub fn apply_option_overrides(text: &str, overrides: &BTreeMap<String, String>) -> String {
    apply_option_overrides_bounded(text, overrides, usize::MAX).expect("option output fits usize")
}

fn apply_option_overrides_bounded(
    text: &str,
    overrides: &BTreeMap<String, String>,
    limit: usize,
) -> Result<String, IncludeError> {
    if text.len() > limit {
        return Err(IncludeError::SourceTooLarge {
            bytes: text.len(),
            limit,
        });
    }
    if overrides.is_empty() {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        let end = &line[content.len()..];
        let replaced = parse_opt_decl(content).and_then(|d| {
            let want = overrides.get(d.name)?;
            match (d.value, d.has_values) {
                (None, _) => {
                    let on = want == "true";
                    if on != d.commented {
                        return None;
                    }
                    let body = content.trim_start();
                    let indent = &content[..content.len() - body.len()];
                    Some(if on {
                        [indent, "", body.trim_start_matches('/').trim_start()]
                    } else {
                        [indent, "//", body]
                    })
                }
                (Some((value, at)), true) if !d.commented => {
                    Some([&content[..at], want.as_str(), &content[at + value.len()..]])
                }
                (Some(_), _) => None,
            }
        });
        let parts = replaced.unwrap_or([content, "", ""]);
        let bytes = parts
            .iter()
            .fold(out.len().saturating_add(end.len()), |n, part| {
                n.saturating_add(part.len())
            });
        if bytes > limit {
            return Err(IncludeError::SourceTooLarge { bytes, limit });
        }
        for part in parts {
            out.push_str(part);
        }
        out.push_str(end);
    }
    Ok(out)
}

fn stage_from_ext(ext: &str) -> Option<StageKind> {
    match ext {
        "vsh" => Some(StageKind::Vertex),
        "fsh" => Some(StageKind::Fragment),
        "gsh" => Some(StageKind::Geometry),
        "csh" => Some(StageKind::Compute),
        "tcs" => Some(StageKind::TessControl),
        "tes" => Some(StageKind::TessEvaluation),
        _ => None,
    }
}

fn stage_sort_key(stage: StageKind) -> u8 {
    match stage {
        StageKind::Vertex => 0,
        StageKind::TessControl => 1,
        StageKind::TessEvaluation => 2,
        StageKind::Geometry => 3,
        StageKind::Fragment => 4,
        StageKind::Compute => 5,
    }
}

pub fn read_text_lossy(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
        },
        Err(_) => String::new(),
    }
}

fn scan_pack_options(shaders_root: &Path) -> (BTreeSet<String>, BTreeMap<String, String>) {
    let mut on = BTreeSet::new();
    let mut off = BTreeSet::new();
    let mut tested = BTreeSet::new();
    let mut values = BTreeMap::new();

    let mut stack = vec![shaders_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(
                ext,
                "vsh" | "fsh" | "gsh" | "csh" | "tcs" | "tes" | "glsl" | "inc"
            ) {
                continue;
            }
            let text = read_text_lossy(&path);
            for line in text.lines() {
                let trimmed = line.trim();
                let (commented, rest) = match trimmed.strip_prefix("//") {
                    Some(r) => (true, r.trim_start()),
                    None => (false, trimmed),
                };
                let Some((directive, rest)) = rest
                    .strip_prefix('#')
                    .map(str::trim_start)
                    .and_then(|r| r.split_once(|c: char| c.is_whitespace()))
                else {
                    continue;
                };
                match directive {
                    "ifdef" | "ifndef" if !commented => {
                        if let Some(name) = rest.split_whitespace().next() {
                            tested.insert(name.to_owned());
                        }
                    }
                    "define" => {
                        let (code, comment) = rest.split_once("//").unwrap_or((rest, ""));
                        let mut words = code.split_whitespace();
                        let Some(name) = words.next() else { continue };
                        match (words.next(), words.next()) {
                            (None, None) => {
                                if commented {
                                    off.insert(name.to_owned());
                                } else {
                                    on.insert(name.to_owned());
                                }
                            }
                            (Some(val), None)
                                if !commented && comment.contains('[') && comment.contains(']') =>
                            {
                                values
                                    .entry(name.to_owned())
                                    .or_insert_with(|| val.to_owned());
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    on.retain(|name| tested.contains(name) && !off.contains(name));
    (on, values)
}

fn base_defines(config: HarnessConfig) -> Vec<MacroDefine> {
    let mut defs = Vec::new();
    defs.push(MacroDefine::value("MC_VERSION", "260300"));
    let os_macro = match std::env::consts::OS {
        "windows" => "MC_OS_WINDOWS",
        "macos" => "MC_OS_MAC",
        "linux" => "MC_OS_LINUX",
        _ => "MC_OS_OTHER",
    };
    defs.push(MacroDefine::flag(os_macro));
    defs.push(MacroDefine::value("MC_GL_VERSION", "330"));
    defs.push(MacroDefine::value("MC_GLSL_VERSION", "330"));
    defs.push(MacroDefine::flag("MC_GL_VENDOR_OTHER"));
    defs.push(MacroDefine::flag("MC_GL_RENDERER_OTHER"));
    defs.push(MacroDefine::value("MC_MIPMAP_LEVEL", "4"));
    defs.push(MacroDefine::value("MC_RENDER_QUALITY", "1.0"));
    defs.push(MacroDefine::value("MC_SHADOW_QUALITY", "1.0"));
    defs.push(MacroDefine::value("MC_HAND_DEPTH", "0.125"));
    defs.push(MacroDefine::value("MAX_COLOR_BUFFERS", "16"));
    defs.push(MacroDefine::flag("MC_NORMAL_MAP"));
    defs.push(MacroDefine::flag("MC_SPECULAR_MAP"));
    for (i, stage) in RENDER_STAGES.iter().enumerate() {
        defs.push(MacroDefine::value(
            format!("MC_RENDER_STAGE_{stage}"),
            i.to_string(),
        ));
    }
    for (i, mat) in DH_BLOCK_MATERIALS.iter().enumerate() {
        defs.push(MacroDefine::value(format!("DH_BLOCK_{mat}"), i.to_string()));
    }
    for (i, cat) in BIOME_CATEGORIES.iter().enumerate() {
        defs.push(MacroDefine::value(format!("CAT_{cat}"), i.to_string()));
    }
    for (i, ppt) in ["NONE", "RAIN", "SNOW"].iter().enumerate() {
        defs.push(MacroDefine::value(format!("PPT_{ppt}"), i.to_string()));
    }
    if config.is_runtime_like() {
        defs.push(MacroDefine::flag("IS_IRIS"));
        defs.push(MacroDefine::value("IRIS_VERSION", RUNTIME_IRIS_VERSION));
        defs.push(MacroDefine::flag("IRIS_HAS_TRANSLUCENCY_SORTING"));
        defs.push(MacroDefine::flag("IRIS_HAS_CONNECTED_TEXTURES"));
    }
    defs
}

pub fn stage_defines(config: HarnessConfig, feature_flags: &[String]) -> Vec<MacroDefine> {
    let mut defs = base_defines(config);
    if config.is_runtime_like() {
        for flag in feature_flags {
            defs.push(MacroDefine::flag(flag.clone()));
        }
    }
    defs
}

pub fn dialect_policy(config: HarnessConfig) -> DialectPolicy {
    DialectPolicy {
        lenient_conditionals: true,
        preserve_block_comments: true,
        force_compatibility_builtins: config.is_runtime_like(),
        ..DialectPolicy::default()
    }
}

pub fn build_program_env(
    stem: &str,
    is_compute: bool,
    config: HarnessConfig,
    feature_flags: &[String],
    image_formats: &BTreeMap<String, ImageFormat>,
) -> Environment {
    let compat_mode = if is_compute {
        CompatMatrixMode::None
    } else if stem == "shadow"
        || stem.starts_with("shadow_")
        || stem.starts_with("clrwl_shadow")
        || stem == "dh_shadow"
        || stem == "physics_ocean_shadow"
    {
        CompatMatrixMode::Shadow
    } else if stem.starts_with("gbuffers_")
        || stem.starts_with("clrwl_gbuffers")
        || stem.starts_with("dh_")
        || stem == "physics_ocean"
    {
        CompatMatrixMode::Gbuffers
    } else {
        CompatMatrixMode::FullscreenQuad
    };

    let mat4 = ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
    let required_fields = match compat_mode {
        CompatMatrixMode::Gbuffers => vec![
            ("gbufferModelView".to_owned(), mat4),
            ("gbufferProjection".to_owned(), mat4),
            ("gbufferModelViewInverse".to_owned(), mat4),
            ("gbufferProjectionInverse".to_owned(), mat4),
        ],
        CompatMatrixMode::Shadow => vec![
            ("shadowModelView".to_owned(), mat4),
            ("shadowProjection".to_owned(), mat4),
            ("shadowModelViewInverse".to_owned(), mat4),
            ("shadowProjectionInverse".to_owned(), mat4),
        ],
        CompatMatrixMode::FullscreenQuad | CompatMatrixMode::None => Vec::new(),
    };

    let mut vertex = VertexEnv {
        compat_matrices: compat_mode,
        ..VertexEnv::default()
    };
    if matches!(
        compat_mode,
        CompatMatrixMode::Gbuffers | CompatMatrixMode::Shadow
    ) {
        let vec4 = ValueTy::Vec(ScalarTy::F32, VecSize::Four);
        let vec3 = ValueTy::Vec(ScalarTy::F32, VecSize::Three);
        let vec2 = ValueTy::Vec(ScalarTy::F32, VecSize::Two);
        let ivec2 = ValueTy::Vec(ScalarTy::I32, VecSize::Two);
        vertex.inputs = vec![
            VertexInputSpec {
                name: "in_pos".to_owned(),
                location: 0,
                ty: vec4,
            },
            VertexInputSpec {
                name: "in_color".to_owned(),
                location: 1,
                ty: vec4,
            },
            VertexInputSpec {
                name: "in_uv0".to_owned(),
                location: 2,
                ty: vec4,
            },
            VertexInputSpec {
                name: "in_uv1".to_owned(),
                location: 3,
                ty: vec4,
            },
            VertexInputSpec {
                name: "in_uv2".to_owned(),
                location: 4,
                ty: vec4,
            },
            VertexInputSpec {
                name: "in_normal".to_owned(),
                location: 5,
                ty: vec3,
            },
            VertexInputSpec {
                name: "mc_Entity".to_owned(),
                location: 6,
                ty: vec4,
            },
            VertexInputSpec {
                name: "mc_midTexCoord".to_owned(),
                location: 7,
                ty: vec4,
            },
            VertexInputSpec {
                name: "at_tangent".to_owned(),
                location: 8,
                ty: vec4,
            },
            VertexInputSpec {
                name: "at_midBlock".to_owned(),
                location: 9,
                ty: vec4,
            },
        ];
        if compat_mode == CompatMatrixMode::Gbuffers {
            vertex.inputs.push(VertexInputSpec {
                name: "at_velocity".to_owned(),
                location: 10,
                ty: vec3,
            });
        }
        // Also map va* in attribute_values so stage_wrapper demotes them instead of stealing loc 0..1.
        vertex.attribute_values = vec![
            ("vaPosition".to_owned(), "in_pos.xyz".to_owned()),
            ("vaColor".to_owned(), "in_color".to_owned()),
            ("vaUV0".to_owned(), "in_uv0.xy".to_owned()),
            ("vaUV1".to_owned(), "ivec2(in_uv1.xy)".to_owned()),
            ("vaUV2".to_owned(), "ivec2(in_uv2.xy)".to_owned()),
            ("vaNormal".to_owned(), "in_normal".to_owned()),
        ];
        vertex.implicit_inputs = vec![
            ImplicitVertexInput {
                name: "gl_Vertex".to_owned(),
                ty: vec4,
                init_expr: "in_pos".to_owned(),
            },
            ImplicitVertexInput {
                name: "gl_Color".to_owned(),
                ty: vec4,
                init_expr: "in_color".to_owned(),
            },
            ImplicitVertexInput {
                name: "gl_MultiTexCoord0".to_owned(),
                ty: vec4,
                init_expr: "in_uv0".to_owned(),
            },
            ImplicitVertexInput {
                name: "gl_MultiTexCoord1".to_owned(),
                ty: vec4,
                init_expr: "in_uv1".to_owned(),
            },
            ImplicitVertexInput {
                name: "gl_MultiTexCoord2".to_owned(),
                ty: vec4,
                init_expr: "in_uv2".to_owned(),
            },
            ImplicitVertexInput {
                name: "gl_Normal".to_owned(),
                ty: vec3,
                init_expr: "in_normal".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaPosition".to_owned(),
                ty: vec3,
                init_expr: "in_pos.xyz".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaColor".to_owned(),
                ty: vec4,
                init_expr: "in_color".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaUV0".to_owned(),
                ty: vec2,
                init_expr: "in_uv0.xy".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaUV1".to_owned(),
                ty: ivec2,
                init_expr: "ivec2(in_uv1.xy)".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaUV2".to_owned(),
                ty: ivec2,
                init_expr: "ivec2(in_uv2.xy)".to_owned(),
            },
            ImplicitVertexInput {
                name: "vaNormal".to_owned(),
                ty: vec3,
                init_expr: "in_normal".to_owned(),
            },
        ];
        let has_fade = feature_flags
            .iter()
            .any(|f| f == "IRIS_FEATURE_FADE_VARIABLE");
        if config.is_runtime_like() && has_fade && compat_mode == CompatMatrixMode::Gbuffers {
            let f32_s = ValueTy::Scalar(ScalarTy::F32);
            vertex.inputs.push(VertexInputSpec {
                name: "in_chunk_fade".to_owned(),
                location: 11,
                ty: f32_s,
            });
            vertex
                .attribute_values
                .push(("mc_chunkFade".to_owned(), "in_chunk_fade".to_owned()));
            vertex.implicit_inputs.push(ImplicitVertexInput {
                name: "mc_chunkFade".to_owned(),
                ty: f32_s,
                init_expr: "in_chunk_fade".to_owned(),
            });
        }
    }

    let mat3 = ValueTy::Mat(ScalarTy::F32, VecSize::Three, VecSize::Three);
    let vec3_f = ValueTy::Vec(ScalarTy::F32, VecSize::Three);
    let vec4_f = ValueTy::Vec(ScalarTy::F32, VecSize::Four);
    let f32_s = ValueTy::Scalar(ScalarTy::F32);
    let i32_s = ValueTy::Scalar(ScalarTy::I32);
    let mut route_groups = vec![UniformRouteGroup {
        block_name: "CoreDrawUniforms".to_owned(),
        set: 3,
        binding: 0,
        members: vec![
            ("modelViewMatrix".to_owned(), mat4),
            ("modelViewMatrixInverse".to_owned(), mat4),
            ("projectionMatrix".to_owned(), mat4),
            ("projectionMatrixInverse".to_owned(), mat4),
            ("textureMatrix".to_owned(), mat4),
            ("normalMatrix".to_owned(), mat3),
            ("colorModulator".to_owned(), vec4_f),
            ("modelOffset".to_owned(), vec3_f),
            ("chunkOffset".to_owned(), vec3_f),
            ("alphaTestRef".to_owned(), f32_s),
        ],
        allow_undeclared: vec![
            "modelViewMatrix".to_owned(),
            "modelViewMatrixInverse".to_owned(),
            "projectionMatrix".to_owned(),
            "projectionMatrixInverse".to_owned(),
            "textureMatrix".to_owned(),
            "normalMatrix".to_owned(),
            "colorModulator".to_owned(),
            "modelOffset".to_owned(),
            "chunkOffset".to_owned(),
            "alphaTestRef".to_owned(),
        ],
    }];
    if config.is_runtime_like() {
        route_groups.push(UniformRouteGroup {
            block_name: "PerDrawUniforms".to_owned(),
            set: 3,
            binding: 1,
            members: vec![
                ("entityId".to_owned(), i32_s),
                ("blockEntityId".to_owned(), i32_s),
                ("currentRenderedItemId".to_owned(), i32_s),
                ("entityColor".to_owned(), vec4_f),
                ("renderStage".to_owned(), i32_s),
            ],
            allow_undeclared: vec![
                "entityId".to_owned(),
                "blockEntityId".to_owned(),
                "currentRenderedItemId".to_owned(),
                "entityColor".to_owned(),
                "renderStage".to_owned(),
            ],
        });
    }

    let prefix_fields = if config.is_runtime_like() {
        vec![
            PrefixUniformField {
                name: "hz_fog_color".to_owned(),
                ty: vec4_f,
            },
            PrefixUniformField {
                name: "hz_fog".to_owned(),
                ty: vec4_f,
            },
        ]
    } else {
        Vec::new()
    };

    Environment {
        dialect: dialect_policy(config),
        defines: stage_defines(config, feature_flags),
        uniforms: UniformPolicy {
            pack_loose_into: Some(LooseUniformPackConfig {
                block_name: "Globals".to_owned(),
                set: 0,
                binding: 0,
                prefix_fields,
                required_fields,
                bool_as_i32: true,
            }),
            route_groups,
            reject_unknown_blocks: false,
            dynamic_block_set: 3,
            dynamic_block_first_binding: 2,
            ..UniformPolicy::default()
        },
        samplers: SamplerPolicy {
            dynamic_set: 0,
            dynamic_first_binding: 1,
            reject_unknown_samplers: false,
            ..SamplerPolicy::default()
        },
        images: ImagePolicy {
            dynamic_after_samplers: true,
            dynamic_set: 0,
            default_formats: image_formats.clone(),
            reject_unknown_images: false,
            ..ImagePolicy::default()
        },
        buffers: BufferPolicy {
            remap_set: Some(2),
            unify_access_qualifiers: true,
            lower_buffer_bools: true,
            split_atomic_vectors: true,
            reject_unknown_buffers: false,
            ..BufferPolicy::default()
        },
        vertex,
        fragment: FragmentEnv {
            max_frag_data: 16,
            ..FragmentEnv::default()
        },
        geometry: Some(GeometryFoldConfig {
            source_instance_index: config.is_runtime_like().then_some(0),
            ..GeometryFoldConfig::default()
        }),
        compute: ComputeEnv {
            fold_oversized_workgroups: true,
            insert_atomic_barriers: true,
            snapshot_non_coherent_rw_images: true,
            work_groups_const: Some("workGroups".to_owned()),
            work_groups_render_const: Some("workGroupsRender".to_owned()),
        },
        ..Environment::default()
    }
}

pub struct PackIncludes {
    shaders_root: PathBuf,
    option_overrides: BTreeMap<String, String>,
}

impl PackIncludes {
    pub fn new(shaders_root: PathBuf, option_overrides: BTreeMap<String, String>) -> Self {
        Self {
            shaders_root,
            option_overrides,
        }
    }
}

impl IncludeResolver for PackIncludes {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        let (parent, path) = req
            .path
            .strip_prefix('/')
            .map_or((req.from_dir, req.path), |path| ("", path));
        let mut parts = Vec::new();
        for seg in parent.split(['/', '\\']).chain(path.split(['/', '\\'])) {
            match seg {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Ok(None);
                    }
                }
                other => parts.push(other),
            }
        }
        let Some((name, parents)) = parts.split_last() else {
            return Ok(None);
        };
        let dir_len =
            parents.iter().map(|part| part.len()).sum::<usize>() + parents.len().saturating_sub(1);
        let file_len = dir_len + usize::from(!parents.is_empty()) + name.len();
        req.check_metadata_size(file_len.saturating_add(dir_len))?;
        let file = parts.join("/");
        let full = self.shaders_root.join(&file);
        if !full.is_file() {
            return Ok(None);
        }
        let reader = fs::File::open(&full).map_err(include_io_error)?;
        let raw_source = read_include_source(reader, req)?;
        let source = if self.option_overrides.is_empty() {
            raw_source
        } else {
            apply_option_overrides_bounded(
                &raw_source,
                &self.option_overrides,
                req.remaining_source_bytes,
            )?
        };
        let dir = file[..dir_len].to_owned();
        Ok(Some(ResolvedInclude { file, dir, source }))
    }
}

fn include_io_error(error: io::Error) -> IncludeError {
    IncludeError::Io(error.to_string())
}

fn read_include_source(reader: impl Read, req: IncludeRequest<'_>) -> Result<String, IncludeError> {
    let mut bytes = Vec::new();
    reader
        .take(req.remaining_source_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(include_io_error)?;
    req.check_source_size(bytes.len())?;
    match String::from_utf8(bytes) {
        Ok(source) => Ok(source),
        Err(error) => {
            let bytes = error.as_bytes();
            let decoded_size = bytes.utf8_chunks().fold(0usize, |size, chunk| {
                size.saturating_add(chunk.valid().len()).saturating_add(
                    if chunk.invalid().is_empty() {
                        0
                    } else {
                        '�'.len_utf8()
                    },
                )
            });
            req.check_source_size(decoded_size)?;
            Ok(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

#[cfg(test)]
mod include_tests {
    use super::*;
    use std::io::Seek;
    use sunrise_glsl_front::pp::IncludeKind;

    fn request(path: &str, source: usize, metadata: usize) -> IncludeRequest<'_> {
        IncludeRequest {
            kind: IncludeKind::Quote,
            directive: "include",
            path,
            from_file: "main.fsh",
            from_dir: "",
            remaining_source_bytes: source,
            remaining_metadata_bytes: metadata,
        }
    }

    #[test]
    fn pack_include_reader_stops_one_byte_past_allowance() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "sunrise-pack-include-budget-{}.glsl",
            std::process::id()
        ));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.set_len(1024 * 1024).unwrap();
        drop(file);
        let name = path.file_name().unwrap().to_str().unwrap();
        let req = request(name, 16, name.len());
        let resolver = PackIncludes::new(dir, BTreeMap::new());
        let mut file = fs::File::open(&path).unwrap();
        let read = read_include_source(&mut file, req);
        let offset = file.stream_position().unwrap();
        let resolved = resolver.resolve(req);
        drop(file);
        fs::remove_file(path).unwrap();

        let expected = IncludeError::SourceTooLarge {
            bytes: 17,
            limit: 16,
        };
        assert_eq!(offset, 17);
        assert_eq!(read, Err(expected.clone()));
        assert_eq!(resolved, Err(expected));
    }

    #[test]
    fn pack_include_checks_decoded_source_and_normalized_metadata() {
        let req = request("x", 1, 1);
        assert_eq!(read_include_source(&b"x"[..], req), Ok("x".to_owned()));
        assert_eq!(
            read_include_source(&[0xff][..], req),
            Err(IncludeError::SourceTooLarge { bytes: 3, limit: 1 }),
        );

        let resolver = PackIncludes::new(PathBuf::new(), BTreeMap::new());
        assert_eq!(
            resolver.resolve(request("drop/../dir/x", 16, 7)),
            Err(IncludeError::MetadataTooLarge { bytes: 8, limit: 7 }),
        );
    }
}
