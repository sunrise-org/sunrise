//! Minecraft 1.19.3: configured structure features became `worldgen/structure`, each type with its
//! own flat fields, its generation `step` and its `terrain_adaptation`; biomes lost their `category`;
//! textures no longer all went into the block atlas.
use crate::Version;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 19, 3);

/// The 1.19.3 name of a file in a folder 1.19.3 renamed: `worldgen/configured_structure_feature/`
/// and its tags became `worldgen/structure/`.
pub fn renamed(name: &str) -> Option<String> {
    let (ns, rest) = name.strip_prefix("data/")?.split_once('/')?;
    for (before, after) in [
        (
            "worldgen/configured_structure_feature/",
            "worldgen/structure/",
        ),
        (
            "tags/worldgen/configured_structure_feature/",
            "tags/worldgen/structure/",
        ),
    ] {
        if let Some(file) = rest.strip_prefix(before) {
            return Some(format!("data/{ns}/{after}{file}"));
        }
    }
    None
}

/// One structure feature type of 1.18.2 and 1.19.0 to 1.19.2: its 1.19.3 type, step and the terrain
/// adaptation of its pieces. The step and adaptation are what the types did in code, which 1.19.3
/// spelled out in the data (the steps are read from 1.18.2's registrations; vanilla's 1.19.3 data
/// agrees, bar the stronghold's, which it moved to `surface_structures`).
struct Kind {
    old: &'static str,
    new: &'static str,
    step: &'static str,
    /// What `adapt_noise: true` meant for this type's pieces.
    adapted: &'static str,
}

const KINDS: [Kind; 18] = [
    Kind {
        old: "pillager_outpost",
        new: "jigsaw",
        step: "surface_structures",
        adapted: "beard_thin",
    },
    Kind {
        old: "village",
        new: "jigsaw",
        step: "surface_structures",
        adapted: "beard_thin",
    },
    Kind {
        old: "bastion_remnant",
        new: "jigsaw",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "mineshaft",
        new: "mineshaft",
        step: "underground_structures",
        adapted: "none",
    },
    Kind {
        old: "mansion",
        new: "woodland_mansion",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "jungle_pyramid",
        new: "jungle_temple",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "desert_pyramid",
        new: "desert_pyramid",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "igloo",
        new: "igloo",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "ruined_portal",
        new: "ruined_portal",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "shipwreck",
        new: "shipwreck",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "swamp_hut",
        new: "swamp_hut",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "stronghold",
        new: "stronghold",
        step: "strongholds",
        adapted: "bury",
    },
    Kind {
        old: "monument",
        new: "ocean_monument",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "ocean_ruin",
        new: "ocean_ruin",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "fortress",
        new: "fortress",
        step: "underground_decoration",
        adapted: "none",
    },
    Kind {
        old: "endcity",
        new: "end_city",
        step: "surface_structures",
        adapted: "none",
    },
    Kind {
        old: "buried_treasure",
        new: "buried_treasure",
        step: "underground_structures",
        adapted: "none",
    },
    Kind {
        old: "nether_fossil",
        new: "nether_fossil",
        step: "underground_decoration",
        adapted: "beard_thin",
    },
];

/// The `setups` of a 1.18.2 `ruined_portal`'s `portal_type`, as 1.19.3's data lists them.
const PORTAL_SETUPS: [(&str, &str); 7] = [
    (
        "standard",
        r#"[{"placement":"underground","air_pocket_probability":1.0,"mossiness":0.2,"overgrown":false,"vines":false,"can_be_cold":true,"replace_with_blackstone":false,"weight":0.5},{"placement":"on_land_surface","air_pocket_probability":0.5,"mossiness":0.2,"overgrown":false,"vines":false,"can_be_cold":true,"replace_with_blackstone":false,"weight":0.5}]"#,
    ),
    (
        "desert",
        r#"[{"placement":"partly_buried","air_pocket_probability":0.0,"mossiness":0.0,"overgrown":false,"vines":false,"can_be_cold":false,"replace_with_blackstone":false,"weight":1.0}]"#,
    ),
    (
        "jungle",
        r#"[{"placement":"on_land_surface","air_pocket_probability":0.5,"mossiness":0.8,"overgrown":true,"vines":true,"can_be_cold":false,"replace_with_blackstone":false,"weight":1.0}]"#,
    ),
    (
        "mountain",
        r#"[{"placement":"in_mountain","air_pocket_probability":1.0,"mossiness":0.2,"overgrown":false,"vines":false,"can_be_cold":true,"replace_with_blackstone":false,"weight":0.5},{"placement":"on_land_surface","air_pocket_probability":0.5,"mossiness":0.2,"overgrown":false,"vines":false,"can_be_cold":true,"replace_with_blackstone":false,"weight":0.5}]"#,
    ),
    (
        "nether",
        r#"[{"placement":"in_nether","air_pocket_probability":0.5,"mossiness":0.0,"overgrown":false,"vines":false,"can_be_cold":false,"replace_with_blackstone":true,"weight":1.0}]"#,
    ),
    (
        "ocean",
        r#"[{"placement":"on_ocean_floor","air_pocket_probability":0.0,"mossiness":0.8,"overgrown":false,"vines":false,"can_be_cold":true,"replace_with_blackstone":false,"weight":1.0}]"#,
    ),
    (
        "swamp",
        r#"[{"placement":"on_ocean_floor","air_pocket_probability":0.0,"mossiness":0.5,"overgrown":false,"vines":true,"can_be_cold":false,"replace_with_blackstone":false,"weight":1.0}]"#,
    ),
];

/// A configured structure feature in 1.19.3's `worldgen/structure` form: its `config` fields beside
/// `type` (the type under its 1.19.3 name), `step` and `terrain_adaptation` written out, the
/// fields the structure types moved into their code or into the structure set dropped. `notes`
/// gets what is lost; the error says why the file has no 1.19.3 form.
pub fn structure(v: &mut Value, notes: &mut Vec<String>) -> Result<(), String> {
    let Some(o) = v.as_object_mut() else {
        return Ok(());
    };
    if o.contains_key("step") {
        return Ok(());
    }
    let old = o["type"]
        .as_str()
        .map(|t| t.strip_prefix("minecraft:").unwrap_or(t).to_owned())
        .ok_or("it has no type")?;
    let kind = KINDS
        .iter()
        .find(|k| k.old == old)
        .ok_or_else(|| format!("structure type {old:?} has no 1.19.3 form"))?;
    let mut config = match o.remove("config") {
        Some(Value::Object(c)) => c,
        _ => Map::new(),
    };
    let adapt = o.remove("adapt_noise").and_then(|a| a.as_bool());
    let mut flat = Map::new();
    match old.as_str() {
        "village" | "pillager_outpost" | "bastion_remnant" => {
            let bastion = old == "bastion_remnant";
            flat.insert(
                "start_pool".into(),
                config.remove("start_pool").ok_or("it has no start_pool")?,
            );
            flat.insert(
                "size".into(),
                config.remove("size").ok_or("it has no size")?,
            );
            flat.insert(
                "start_height".into(),
                json!({"absolute": if bastion { 33 } else { 0 }}),
            );
            if !bastion {
                flat.insert(
                    "project_start_to_heightmap".into(),
                    json!("WORLD_SURFACE_WG"),
                );
            }
            flat.insert("max_distance_from_center".into(), json!(80));
            flat.insert("use_expansion_hack".into(), json!(!bastion));
        }
        "mineshaft" | "buried_treasure" => {
            if let Some(p) = config.remove("probability") {
                notes.push(format!(
                    "its probability {p} is the structure set's `frequency` in 1.19.3: not carried"
                ));
            }
            if let Some(t) = config.remove("type") {
                flat.insert("mineshaft_type".into(), t);
            }
        }
        "ruined_portal" => {
            let kind = config.remove("portal_type");
            let kind = kind.as_ref().and_then(Value::as_str).unwrap_or("");
            let (_, setups) = PORTAL_SETUPS
                .iter()
                .find(|(k, _)| *k == kind)
                .ok_or_else(|| format!("ruined portal type {kind:?} has no setups"))?;
            flat.insert(
                "setups".into(),
                serde_json::from_str(setups).expect("a table"),
            );
        }
        "shipwreck" => {
            flat.extend(
                config
                    .remove("is_beached")
                    .map(|b| ("is_beached".to_owned(), b)),
            );
        }
        "ocean_ruin" => {
            for k in ["biome_temp", "large_probability", "cluster_probability"] {
                flat.extend(config.remove(k).map(|x| (k.to_owned(), x)));
            }
        }
        "nether_fossil" => {
            flat.extend(config.remove("height").map(|h| ("height".to_owned(), h)));
        }
        _ => {}
    }
    if !config.is_empty() {
        let left: BTreeSet<&str> = config.keys().map(String::as_str).collect();
        notes.push(format!(
            "config fields {left:?} have no 1.19.3 field: not carried"
        ));
    }
    o.extend(flat);
    o.insert("type".into(), json!(format!("minecraft:{}", kind.new)));
    o.insert("step".into(), json!(kind.step));
    let adaptation = if adapt == Some(true) {
        kind.adapted
    } else {
        "none"
    };
    if adaptation != "none" {
        o.insert("terrain_adaptation".into(), json!(adaptation));
    }
    Ok(())
}

/// A biome without its `category`, which 1.19.3 took out of the format.
pub fn biome(v: &mut Value) {
    if let Some(o) = v.as_object_mut() {
        o.remove("category");
    }
}

/// The `textures/` folders (first parts of a texture path) of vanilla that hold many files the block atlas
/// must not take whole.
const VANILLA_FOLDERS: [&str; 16] = [
    "block",
    "item",
    "entity",
    "gui",
    "environment",
    "font",
    "map",
    "misc",
    "mob_effect",
    "painting",
    "particle",
    "trims",
    "colormap",
    "effect",
    "models",
    "atlas",
];

/// The texture ids (`ns:path`) the textures of a model name, without the `#slot` references.
pub fn model_textures(model: &Value, out: &mut BTreeSet<String>) {
    let Some(textures) = model.get("textures").and_then(Value::as_object) else {
        return;
    };
    for t in textures.values() {
        match t {
            Value::String(t) if !t.starts_with('#') => {
                out.insert(t.clone());
            }
            Value::Object(o) => {
                if let Some(Value::String(t)) = o.get("sprite").or_else(|| o.get("texture"))
                    && !t.starts_with('#')
                {
                    out.insert(t.clone());
                }
            }
            _ => {}
        }
    }
}

/// Before 1.19.3 the block atlas took every texture a model named, wherever it lay under `textures/`;
/// 1.19.3 and later stitch what the atlas definition lists. The sources that give a jar's own textures
/// of `referenced` (`ns:path`) back their place: a `directory` for the folder of each that vanilla's
/// block atlas does not cover (`block/`, `item/`, `entity/conduit/`), or a `single` where the folder is
/// one of vanilla's own, whose other files would come along. `present` holds the jar's entries.
pub fn blocks_atlas(referenced: &BTreeSet<String>, present: &BTreeSet<&str>) -> Option<Value> {
    let mut dirs = BTreeSet::new();
    let mut singles = BTreeSet::new();
    for texture in referenced {
        let (ns, path) = texture.split_once(':').unwrap_or(("minecraft", texture));
        if ["block/", "item/", "entity/conduit/"]
            .iter()
            .any(|c| path.starts_with(c))
            || !present.contains(format!("assets/{ns}/textures/{path}.png").as_str())
        {
            continue;
        }
        match path.rsplit_once('/') {
            Some((dir, _)) if !VANILLA_FOLDERS.contains(&dir.split('/').next().unwrap_or("")) => {
                dirs.insert(dir.to_owned());
            }
            _ => {
                singles.insert(format!("{ns}:{path}"));
            }
        }
    }
    // A folder inside another source's folder is in it already.
    let all = dirs.clone();
    dirs.retain(|d| {
        !all.iter()
            .any(|o| o != d && d.starts_with(&format!("{o}/")))
    });
    let sources: Vec<Value> = dirs
        .iter()
        .map(|d| json!({"type": "minecraft:directory", "source": d, "prefix": format!("{d}/")}))
        .chain(
            singles
                .iter()
                .map(|r| json!({"type": "minecraft:single", "resource": r})),
        )
        .collect();
    (!sources.is_empty()).then(|| json!({"sources": sources}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(mut v: Value) -> (Value, Vec<String>) {
        let mut notes = Vec::new();
        structure(&mut v, &mut notes).unwrap();
        (v, notes)
    }

    #[test]
    fn configured_structure_features_move_to_structure() {
        assert_eq!(
            renamed("data/m/worldgen/configured_structure_feature/a/b.json").as_deref(),
            Some("data/m/worldgen/structure/a/b.json")
        );
        assert_eq!(
            renamed("data/minecraft/tags/worldgen/configured_structure_feature/village.json")
                .as_deref(),
            Some("data/minecraft/tags/worldgen/structure/village.json")
        );
        assert_eq!(renamed("data/m/worldgen/structure/a.json"), None);
    }

    #[test]
    fn a_village_becomes_a_jigsaw_with_the_villages_numbers() {
        let (v, notes) = up(json!({"type": "minecraft:village",
            "config": {"start_pool": "m:town", "size": 4}, "biomes": "#m:b", "adapt_noise": true,
            "spawn_overrides": {}}));
        assert_eq!(
            v,
            json!({"type": "minecraft:jigsaw", "start_pool": "m:town", "size": 4,
                "start_height": {"absolute": 0}, "project_start_to_heightmap": "WORLD_SURFACE_WG",
                "max_distance_from_center": 80, "use_expansion_hack": true, "biomes": "#m:b",
                "spawn_overrides": {}, "step": "surface_structures", "terrain_adaptation": "beard_thin"})
        );
        assert!(notes.is_empty());
        let (v, _) = up(
            json!({"type": "bastion_remnant", "config": {"start_pool": "m:p", "size": 6},
            "biomes": [], "adapt_noise": true}),
        );
        assert_eq!(v["start_height"], json!({"absolute": 33}));
        assert!(
            v.get("terrain_adaptation").is_none() && v.get("project_start_to_heightmap").is_none()
        );
    }

    #[test]
    fn a_type_takes_its_new_name_and_loses_what_moved_to_the_structure_set() {
        let (v, notes) = up(json!({"type": "minecraft:mineshaft",
            "config": {"probability": 0.004, "type": "mesa"}, "biomes": "#m:b"}));
        assert_eq!(
            v,
            json!({"type": "minecraft:mineshaft", "mineshaft_type": "mesa", "biomes": "#m:b",
                "step": "underground_structures"})
        );
        assert_eq!(notes.len(), 1);
        let (v, _) = up(json!({"type": "minecraft:endcity", "config": {}, "biomes": []}));
        assert_eq!(
            (v["type"].as_str(), v["step"].as_str()),
            (Some("minecraft:end_city"), Some("surface_structures"))
        );
        let (v, _) = up(
            json!({"type": "minecraft:stronghold", "config": {}, "biomes": [], "adapt_noise": true}),
        );
        assert_eq!(
            (v["step"].as_str(), v["terrain_adaptation"].as_str()),
            (Some("strongholds"), Some("bury"))
        );
        let (v, _) = up(
            json!({"type": "minecraft:ruined_portal", "config": {"portal_type": "desert"}, "biomes": []}),
        );
        assert_eq!(v["setups"][0]["placement"], "partly_buried");
        let mut other = json!({"type": "m:custom", "config": {}, "biomes": []});
        assert!(structure(&mut other, &mut Vec::new()).is_err());
    }

    #[test]
    fn a_1_19_3_structure_is_left_as_it_is() {
        let new = json!({"type": "minecraft:jigsaw", "step": "surface_structures", "biomes": []});
        assert_eq!(up(new.clone()).0, new);
    }
    #[test]
    fn the_block_atlas_gets_the_folders_models_name_that_vanilla_does_not_cover() {
        let mut models = BTreeSet::new();
        for m in [
            json!({"textures": {"all": "m:blocks/stone", "p": "m:block/ok", "x": "#all", "i": "m:items/a/b"}}),
            json!({"textures": {"layer0": "m:items/wand", "g": "m:gui/button", "none": "m:missing/x", "r": "m:root"}}),
        ] {
            model_textures(&m, &mut models);
        }
        let present: BTreeSet<&str> = [
            "assets/m/textures/blocks/stone.png",
            "assets/m/textures/block/ok.png",
            "assets/m/textures/items/a/b.png",
            "assets/m/textures/items/wand.png",
            "assets/m/textures/gui/button.png",
            "assets/m/textures/root.png",
        ]
        .into();
        assert_eq!(
            blocks_atlas(&models, &present),
            Some(json!({"sources": [
                {"type": "minecraft:directory", "source": "blocks", "prefix": "blocks/"},
                {"type": "minecraft:directory", "source": "items", "prefix": "items/"},
                {"type": "minecraft:single", "resource": "m:gui/button"},
                {"type": "minecraft:single", "resource": "m:root"}]}))
        );
        assert_eq!(blocks_atlas(&BTreeSet::new(), &present), None);
    }
}
