//! `minecraft:dispense_behavior` (26.4): a registry reference or an inline behavior list.
use super::{
    Record, Result, Value, double, float, holder, ident, identifier, list, record, sound, string,
};
use sunrise_core::nbt::Tag;

/// Behavior types whose codec is `MapCodec.unit`: nothing but the `type`.
const UNIT_TYPES: [&str; 22] = [
    "brush_armadillo",
    "charge_respawn_anchor",
    "convert_to_mud",
    "drop_item",
    "empty_bucket",
    "equip",
    "equip_chest",
    "equip_sulfur_cube",
    "fill_bottle",
    "fill_bucket",
    "grow_plant",
    "ignite",
    "insert_into_container",
    "place_armor_stand",
    "place_boat",
    "place_minecart",
    "place_block",
    "shear",
    "spawn_golem_from_carved_pumpkin",
    "spawn_mob",
    "spawn_tnt",
    "spawn_wither_from_wither_skeleton_skull",
];

pub(super) fn decode(t: &Tag) -> Result<Value> {
    holder(t, behaviors)
}

pub(in crate::component_value) fn behaviors(t: &Tag) -> Result<Value> {
    list(t, behavior)
}

/// Visits the registry entries a decoded component names: a behavior, or its list's sounds and
/// block transformers.
pub fn references(
    value: &Value,
    visit: &mut dyn FnMut(&'static str, &str) -> Result<()>,
) -> Result<()> {
    let mut named = |registry, value: Option<&Value>| match value {
        Some(Value::String(name)) => {
            let name = String::from_utf16(name).map_err(|error| error.to_string())?;
            visit(registry, &name)
        }
        _ => Ok(()),
    };
    let Value::List(behaviors) = value else {
        return named("minecraft:dispense_behavior", Some(value));
    };
    for behavior in behaviors {
        named(
            "minecraft:block_transformer",
            field(behavior, "transformer"),
        )?;
        let sound = field(behavior, "sound").and_then(|sound| field(sound, "sound"));
        named("minecraft:sound_event", sound)?;
    }
    Ok(())
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    let Value::Map(entries) = value else {
        return None;
    };
    let name = Value::string(name);
    entries
        .iter()
        .rev()
        .find_map(|(key, value)| (*key == name).then_some(value))
}

fn dispatched(t: &Tag, fields: impl FnOnce(&str, &mut Record<'_>) -> Result<()>) -> Result<Value> {
    record(t, |r| {
        let kind = identifier(&string(t.get("type").ok_or("missing type")?)?)?;
        fields(&kind, r)?;
        // The dispatch codec appends the type after the element's own fields.
        r.fields.push((Value::string("type"), Value::string(&kind)));
        Ok(())
    })
}

fn behavior(t: &Tag) -> Result<Value> {
    dispatched(t, |kind, r| match kind.strip_prefix("minecraft:") {
        Some("shoot_projectile") => {
            r.required("offset", |v| {
                let offset = list(v, double)?;
                if !matches!(&offset, Value::List(axes) if axes.len() == 3) {
                    return Err("offset must have three coordinates".into());
                }
                Ok(offset)
            })?;
            r.required("scale", double)?;
            r.required("uncertainty", shot_float)?;
            r.required("power", shot_float)?;
            r.optional("sound", dispense_sound)
        }
        Some("transform_block") => r.required("transformer", ident),
        Some(name) if UNIT_TYPES.contains(&name) => Ok(()),
        _ => Err(format!("unknown dispense behavior type {kind}")),
    })
}

fn bits(t: &Tag) -> Result<f32> {
    let Value::Float(bits) = float(t)? else {
        unreachable!()
    };
    Ok(f32::from_bits(bits))
}

/// 0 to 128 inclusive in Java's total float order, which puts -0.0 below 0.0.
fn shot_float(t: &Tag) -> Result<Value> {
    let value = bits(t)?;
    if value.total_cmp(&0.0).is_lt() || value.total_cmp(&128.0).is_gt() {
        return Err("float outside 0..128".into());
    }
    Ok(Value::Float(value.to_bits()))
}

fn dispense_sound(t: &Tag) -> Result<Value> {
    record(t, |r| {
        r.required("sound", sound)?;
        r.required("volume", float_provider)?;
        r.required("pitch", float_provider)
    })
}

/// A constant provider always encodes as its bare float, with zero unsigned.
fn constant(t: &Tag) -> Result<Value> {
    let value = bits(t)?;
    let value = if value == 0.0 { 0.0 } else { value };
    Ok(Value::Float(value.to_bits()))
}

fn float_provider(t: &Tag) -> Result<Value> {
    if !matches!(t, Tag::Compound(_)) {
        return constant(t);
    }
    let field = |name: &str| bits(t.get(name).ok_or_else(|| format!("missing {name}"))?);
    let kind = identifier(&string(t.get("type").ok_or("missing type")?)?)?;
    let names: &[&str] = match kind.strip_prefix("minecraft:") {
        Some("constant") => return constant(t.get("value").ok_or("missing value")?),
        Some("uniform") => {
            if field("max_exclusive")? <= field("min_inclusive")? {
                return Err("uniform maximum must be larger than its minimum".into());
            }
            &["min_inclusive", "max_exclusive"]
        }
        Some("trapezoid") => {
            let (min, max) = (field("min")?, field("max")?);
            if max < min {
                return Err("trapezoid maximum must be larger than its minimum".into());
            }
            if field("plateau")? > max - min {
                return Err("trapezoid plateau exceeds its span".into());
            }
            &["min", "max", "plateau"]
        }
        Some("clamped_normal") => {
            if field("max")? < field("min")? {
                return Err("clamped normal maximum must be larger than its minimum".into());
            }
            &["mean", "deviation", "min", "max"]
        }
        _ => return Err(format!("unknown float provider type {kind}")),
    };
    dispatched(t, |_, r| {
        names.iter().try_for_each(|name| r.required(name, float))
    })
}

#[cfg(test)]
mod tests {
    use super::super::from_component_tag;
    use sunrise_core::nbt::parse_snbt;

    fn saved(snbt: &str) -> Result<sunrise_core::nbt::Tag, String> {
        let (tag, _) = parse_snbt(snbt).unwrap();
        from_component_tag("minecraft:dispense_behavior", &tag)?.to_tag()
    }

    /// Each pair is an input and what vanilla 26.4 encodes after decoding it.
    #[test]
    fn dispense_behaviors_normalize_as_their_codecs_do() {
        for (source, encoded) in [
            (r#""equipment""#, r#""minecraft:equipment""#),
            ("[]", "[]"),
            (
                r#"[{type:"transform_block",transformer:"honeycomb",junk:1b},{type:"drop_item"}]"#,
                r#"[{type:"minecraft:transform_block",transformer:"minecraft:honeycomb"},{type:"minecraft:drop_item"}]"#,
            ),
            (
                r#"[{type:"shoot_projectile",offset:[0,0,0],scale:1.0f,uncertainty:6,power:128,sound:{sound:{sound_id:"a:b",range:3},volume:{type:"constant",value:2},pitch:{type:"uniform",min_inclusive:0.5d,max_exclusive:1}}}]"#,
                r#"[{type:"minecraft:shoot_projectile",offset:[0.0d,0.0d,0.0d],scale:1.0d,uncertainty:6.0f,power:128.0f,sound:{sound:{sound_id:"a:b",range:3.0f},volume:2.0f,pitch:{type:"minecraft:uniform",min_inclusive:0.5f,max_exclusive:1.0f}}}]"#,
            ),
        ] {
            assert_eq!(saved(source).unwrap(), parse_snbt(encoded).unwrap().0);
        }
    }

    #[test]
    fn a_dispense_behavior_names_its_registry_entries() {
        let names = |snbt: &str| {
            let (tag, _) = parse_snbt(snbt).unwrap();
            let value = from_component_tag("minecraft:dispense_behavior", &tag).unwrap();
            let mut names = Vec::new();
            super::references(&value, &mut |registry, name| {
                names.push(format!("{registry} {name}"));
                Ok(())
            })
            .unwrap();
            names
        };
        assert_eq!(
            names(r#""shears""#),
            ["minecraft:dispense_behavior minecraft:shears"]
        );
        let shot = |sound: &str| {
            format!(
                r#"[{{type:"transform_block",transformer:"honeycomb"}},{{type:"shoot_projectile",offset:[0,0,0],scale:1,uncertainty:1,power:1,sound:{{sound:{sound},volume:1,pitch:1}}}}]"#
            )
        };
        assert_eq!(
            names(&shot(r#""a:b""#)),
            [
                "minecraft:block_transformer minecraft:honeycomb",
                "minecraft:sound_event a:b"
            ]
        );
        assert_eq!(
            names(&shot(r#"{sound_id:"a:b"}"#)),
            ["minecraft:block_transformer minecraft:honeycomb"]
        );
    }

    #[test]
    fn dispense_behaviors_refuse_what_their_codecs_refuse() {
        let shot = |rest: &str| {
            saved(&format!(
                r#"[{{type:"shoot_projectile",scale:1.0d,power:1.0f,{rest}}}]"#
            ))
        };
        assert!(shot("offset:[0,0,0],uncertainty:128.0f").is_ok());
        for rest in [
            "offset:[0,0,0],uncertainty:128.1f",
            "offset:[0,0],uncertainty:1.0f",
            "offset:[0,0,0]",
            r#"offset:[0,0,0],uncertainty:1.0f,sound:{sound:"a:b",pitch:1.0f}"#,
            r#"offset:[0,0,0],uncertainty:1.0f,sound:{sound:"a:b",pitch:1.0f,volume:{type:"uniform",min_inclusive:1.0f,max_exclusive:1.0f}}"#,
            r#"offset:[0,0,0],uncertainty:1.0f,sound:{sound:"a:b",pitch:1.0f,volume:{type:"trapezoid",min:0.0f,max:1.0f,plateau:1.5f}}"#,
        ] {
            assert!(shot(rest).is_err(), "{rest}");
        }
        for source in [r#"{type:"drop_item"}"#, r#"[{type:"bogus"}]"#, "[{}]", "1"] {
            assert!(saved(source).is_err(), "{source}");
        }
    }
}
