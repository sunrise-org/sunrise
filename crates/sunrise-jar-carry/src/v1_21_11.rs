//! Minecraft 1.21.11: a dimension type's looks and rules moved into environment attributes, its
//! clock into timelines, its `effects` id into those attributes and a skybox.
use crate::Version;
use serde_json::{Map, Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 21, 11);

/// What each of the three `effects` ids stood for, as vanilla's own dimension types of 26.3 write it:
/// the attributes, then the fields beside them (`skybox`, `cardinal_light`, `default_clock`, `timelines`)
/// and the `fixed_time` the effects went with, if any.
const EFFECTS: [(&str, &str, &str, Option<i64>); 3] = [
    (
        "overworld",
        r##"{"minecraft:audio/ambient_sounds":{"mood":{"block_search_extent":8,"offset":2.0,"sound":"minecraft:ambient.cave","tick_delay":6000}},"minecraft:audio/background_music":{"creative":{"max_delay":24000,"min_delay":12000,"sound":"minecraft:music.creative"},"default":{"max_delay":24000,"min_delay":12000,"sound":"minecraft:music.game"}},"minecraft:visual/ambient_light_color":"#0a0a0a","minecraft:visual/cloud_color":"#ccffffff","minecraft:visual/cloud_height":192.33,"minecraft:visual/fog_color":"#c0d8ff","minecraft:visual/sky_color":"#78a7ff"}"##,
        r##"{"default_clock":"minecraft:overworld","timelines":"#minecraft:in_overworld"}"##,
        None,
    ),
    (
        "the_nether",
        r##"{"minecraft:gameplay/sky_light_level":4.0,"minecraft:gameplay/snow_golem_melts":true,"minecraft:visual/ambient_light_color":"#302821","minecraft:visual/default_dripstone_particle":{"type":"minecraft:dripping_dripstone_lava"},"minecraft:visual/fog_end_distance":96.0,"minecraft:visual/fog_start_distance":10.0,"minecraft:visual/sky_light_color":"#7a7aff","minecraft:visual/sky_light_factor":0.0}"##,
        r##"{"skybox":"none","cardinal_light":"nether","timelines":"#minecraft:in_nether"}"##,
        Some(18000),
    ),
    (
        "the_end",
        r##"{"minecraft:audio/ambient_sounds":{"mood":{"block_search_extent":8,"offset":2.0,"sound":"minecraft:ambient.cave","tick_delay":6000}},"minecraft:audio/background_music":{"default":{"max_delay":24000,"min_delay":6000,"replace_current_music":true,"sound":"minecraft:music.end"}},"minecraft:visual/ambient_light_color":"#3f473f","minecraft:visual/fog_color":"#181318","minecraft:visual/sky_color":"#000000","minecraft:visual/sky_light_color":"#ac60cd","minecraft:visual/sky_light_factor":0.0}"##,
        r##"{"skybox":"end","default_clock":"minecraft:the_end","timelines":"#minecraft:in_end"}"##,
        Some(6000),
    ),
];

fn flag(o: &mut Map<String, Value>, key: &str, default: bool) -> bool {
    o.remove(key).and_then(|b| b.as_bool()).unwrap_or(default)
}

/// A dimension type in 26.2's form (its bed rule says `explodes`, which the 26.3 stage renames), from the fields 1.21.1 and before wrote. `dragon_fight` says whether the
/// dimension is the End itself (the fight was the End level's, not its type's). The error says why
/// the type has no such form: an `effects` id of a mod's code, or a `fixed_time` that is not the one
/// the vanilla effects went with (26.3 sets the time by clocks and timelines).
pub fn dimension_type(v: &mut Value, dragon_fight: bool) -> Result<(), String> {
    let Some(o) = v.as_object_mut() else {
        return Ok(());
    };
    if o.contains_key("attributes") || !o.contains_key("effects") {
        return Ok(());
    }
    let effects = o.remove("effects");
    let effects = effects.as_ref().and_then(Value::as_str).unwrap_or("");
    let effects = effects.strip_prefix("minecraft:").unwrap_or(effects);
    let (_, attributes, top, fixed) = EFFECTS
        .iter()
        .find(|e| e.0 == effects)
        .ok_or_else(|| format!("effects {effects:?} is not vanilla's: 26.3 has no id for them"))?;
    let time = o.remove("fixed_time").and_then(|t| t.as_i64());
    if time != *fixed {
        return Err(format!(
            "fixed_time {time:?} is not the {effects} effects' {fixed:?}: 26.3 sets the time by timelines"
        ));
    }
    let mut attrs: Map<String, Value> = serde_json::from_str(attributes).expect("a table");
    let top: Map<String, Value> = serde_json::from_str(top).expect("a table");
    let bed_works = flag(o, "bed_works", true);
    let rule = if bed_works {
        let error = json!({"translate": "block.minecraft.bed.no_sleep"});
        attrs.insert(
            "minecraft:gameplay/bed_rule".into(),
            json!({"can_set_spawn": "always", "can_sleep": "when_dark", "error_message": error}),
        );
        json!({"can_set_spawn": "never", "can_sleep": "when_dark", "destroy_on_leave": true,
            "error_message": error})
    } else {
        attrs.insert(
            "minecraft:gameplay/bed_rule".into(),
            json!({"can_set_spawn": "never", "can_sleep": "never", "explodes": true}),
        );
        json!({"can_set_spawn": "never", "can_sleep": "never", "destroy_on_use": true})
    };
    attrs.insert("minecraft:gameplay/straw_bed_rule".into(), rule);
    let anchor = flag(o, "respawn_anchor_works", false);
    attrs.insert(
        "minecraft:gameplay/respawn_anchor_works".into(),
        json!(anchor),
    );
    if flag(o, "natural", true) {
        attrs.insert(
            "minecraft:gameplay/nether_portal_spawns_piglin".into(),
            json!(true),
        );
    }
    if !flag(o, "has_raids", true) {
        attrs.insert("minecraft:gameplay/can_start_raid".into(), json!(false));
    }
    if flag(o, "ultrawarm", false) {
        attrs.insert("minecraft:gameplay/fast_lava".into(), json!(true));
        attrs.insert("minecraft:gameplay/water_evaporates".into(), json!(true));
    }
    if flag(o, "piglin_safe", false) {
        attrs.insert("minecraft:gameplay/piglins_zombify".into(), json!(false));
    }
    o.insert("attributes".into(), Value::Object(attrs));
    o.extend(top);
    if fixed.is_some() {
        o.insert("has_fixed_time".into(), json!(true));
    }
    o.insert("has_ender_dragon_fight".into(), json!(dragon_fight));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nether_effects_bring_their_attributes_and_the_flags_theirs() {
        let mut v = json!({"effects": "minecraft:the_nether", "fixed_time": 18000, "ultrawarm": true,
            "piglin_safe": true, "natural": false, "bed_works": false, "has_raids": false,
            "respawn_anchor_works": true, "min_y": 0});
        dimension_type(&mut v, false).unwrap();
        let a = &v["attributes"];
        assert_eq!(a["minecraft:gameplay/fast_lava"], true);
        assert_eq!(a["minecraft:gameplay/piglins_zombify"], false);
        assert_eq!(a["minecraft:gameplay/can_start_raid"], false);
        assert_eq!(a["minecraft:gameplay/bed_rule"]["explodes"], true);
        assert!(
            a.get("minecraft:gameplay/nether_portal_spawns_piglin")
                .is_none()
        );
        assert_eq!(v["has_fixed_time"], true);
        assert_eq!(v["timelines"], "#minecraft:in_nether");
        assert!(v.get("natural").is_none() && v.get("effects").is_none());
        assert_eq!(v["min_y"], 0);
    }

    #[test]
    fn a_time_or_effects_of_no_vanilla_kind_has_no_form() {
        let mut v = json!({"effects": "minecraft:overworld", "fixed_time": 6000});
        assert!(dimension_type(&mut v, false).is_err());
        let mut v = json!({"effects": "m:mine"});
        assert!(dimension_type(&mut v, false).is_err());
        let mut v = json!({"effects": "minecraft:overworld", "natural": true, "bed_works": true});
        dimension_type(&mut v, false).unwrap();
        assert_eq!(v["default_clock"], "minecraft:overworld");
        assert_eq!(v["has_ender_dragon_fight"], false);
    }
}
