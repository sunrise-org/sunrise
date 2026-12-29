//! The 26.4 registry kinds of block sounds and dispenser behaviors.
use super::{
    Decoder, Definition, HolderReference, decode_sound_event_holder, encoded, registry_file_path,
};
use serde_json::Value;
use sunrise_core::nbt::{Compound, Tag};

const SOUND_FIELDS: [&str; 5] = [
    "break_sound",
    "step_sound",
    "place_sound",
    "hit_sound",
    "fall_sound",
];

/// `BlockSoundSet.DIRECT_CODEC`: a level at its default and a sound it lacks are left out.
pub(super) fn decode_block_sound_set(
    decoder: &mut Decoder<'_>,
    _: &str,
    value: Value,
) -> Result<Definition, String> {
    let fields = value.as_object().ok_or("not a map")?;
    let present = |field: &str| fields.get(field).filter(|value| !value.is_null());
    let mut set = Compound::new();
    for (field, max) in [("volume", 10.0_f32), ("pitch", 2.0)] {
        let Some(level) = present(field) else {
            continue;
        };
        let level = level
            .as_f64()
            .map(|level| level as f32)
            .filter(|level| (1.0e-5..=max).contains(level))
            .ok_or_else(|| format!("{field}: a number in 1.0E-5..={max} is required"))?;
        if level != 1.0 {
            set.insert(field.into(), Tag::Float(level.to_bits()));
        }
    }
    for field in SOUND_FIELDS {
        if let Some(sound) = present(field) {
            set.insert(
                field.into(),
                decode_sound_event_holder(decoder, field, sound)?.1,
            );
        }
    }
    encoded(Tag::Compound(set))
}

/// `DispenseBehavior.LIST_CODEC`, with the sounds and block transformers it names bound.
pub(super) fn decode_dispense_behavior(
    decoder: &mut Decoder<'_>,
    id: &str,
    value: Value,
) -> Result<Definition, String> {
    let behaviors = sunrise_world::component_value::json::dispense_behaviors_from_json(&value)?;
    let sound_exists = decoder.sound_exists;
    let holders = &mut decoder.holder_references;
    sunrise_world::component_value::source::dispense_behavior_references(
        &behaviors,
        &mut |target_registry, name| {
            if target_registry == "minecraft:sound_event" {
                return sound_exists(name)
                    .then_some(())
                    .ok_or_else(|| format!("sound: unknown holder {name}"));
            }
            holders.push(HolderReference {
                referring_registry: "minecraft:dispense_behavior",
                referring_id: id.to_owned(),
                referring_file: registry_file_path("dispense_behavior", id),
                target_registry,
                target_id: name.to_owned(),
            });
            Ok(())
        },
    )?;
    encoded(behaviors.to_tag()?)
}

#[cfg(test)]
mod tests {
    use super::super::{PackOverlay, PackRegistryDefinitions};
    use serde_json::{Value, json};
    use sunrise_core::nbt::{Tag, parse_snbt};

    fn staged(files: &[(&str, Value)]) -> Result<PackRegistryDefinitions, String> {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("items.json"), b"{}").unwrap();
        let files: Vec<_> = files
            .iter()
            .map(|(key, value)| ((*key).to_owned(), vec![value.to_string().into_bytes()]))
            .collect();
        PackRegistryDefinitions::load(
            root.path(),
            &sunrise_world::item_defaults::read(root.path()).unwrap(),
            &PackOverlay::new(&files),
            &Default::default(),
            &Default::default(),
            |sound| sound.starts_with("minecraft:"),
        )
    }

    fn wire(files: &[(&str, Value)], registry: &str) -> Tag {
        let mut entries = Vec::new();
        staged(files)
            .unwrap()
            .append_encoded(registry, &mut entries);
        entries.remove(0).1
    }

    #[test]
    fn a_block_sound_set_is_sent_as_its_codec_writes_it() {
        let set = json!({"volume": 0.3, "pitch": 1.0, "break_sound": "block.anvil.break",
            "hit_sound": {"sound_id": "test:ping", "range": 4}});
        assert_eq!(
            wire(
                &[("block_sound_set/test:anvil", set)],
                "minecraft:block_sound_set"
            ),
            parse_snbt(
                r#"{volume:0.3f,break_sound:"minecraft:block.anvil.break",hit_sound:{sound_id:"test:ping",range:4.0f}}"#
            )
            .unwrap()
            .0
        );
        for refused in [
            json!([]),
            json!({"volume": 0}),
            json!({"pitch": 2.5}),
            json!({"step_sound": "test:unregistered"}),
        ] {
            assert!(
                staged(&[("block_sound_set/test:bad", refused.clone())]).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_dispense_behavior_is_a_list_whose_holders_are_bound() {
        let transformer = (
            "block_transformer/test:wax",
            json!([{"block_state_provider": {"id": "minecraft:dirt"}}]),
        );
        let list = json!([{"type": "transform_block", "transformer": "test:wax"},
            {"type": "drop_item"}]);
        assert_eq!(
            wire(
                &[
                    transformer,
                    ("dispense_behavior/test:wax", list.clone())
                ],
                "minecraft:dispense_behavior"
            ),
            parse_snbt(
                r#"[{type:"minecraft:transform_block",transformer:"test:wax"},{type:"minecraft:drop_item"}]"#
            )
            .unwrap()
            .0
        );
        let unbound = staged(&[("dispense_behavior/test:wax", list)])
            .err()
            .unwrap();
        assert!(
            unbound.contains("unknown block_transformer test:wax"),
            "{unbound}"
        );
        let shot = json!([{"type": "shoot_projectile", "offset": [0, 0, 0], "scale": 1,
            "uncertainty": 6, "power": 1,
            "sound": {"sound": "test:unregistered", "volume": 1, "pitch": 1}}]);
        for refused in [json!("minecraft:shears"), json!([{"type": "bogus"}]), shot] {
            assert!(
                staged(&[("dispense_behavior/test:bad", refused.clone())]).is_err(),
                "{refused}"
            );
        }
    }
}
