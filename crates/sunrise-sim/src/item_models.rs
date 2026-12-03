//! Portable item-stack view, NBT-to-JSON component conversion, server item models, and item registry IDs.
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};
use sunrise_assets::item_model::{ItemModels, StackView};
use sunrise_core::nbt::Tag;

/// An NBT value as the JSON its component codec reads.
pub fn tag_json(tag: &Tag) -> Value {
    sunrise_game_data::component_codec::raw_tag_json(tag)
}
/// The resolver's view of a client stack: its item, count and component patch.
pub fn stack_view(stack: &crate::items::ItemStack) -> StackView {
    let mut view = StackView::new(&stack.item, stack.count as i32);
    view.bundle_selected = stack.data().map_or(-1, |d| d.bundle_selected.0);
    if let Some(Tag::Compound(c)) = crate::item_data::components_tag(stack.damage, stack.data()) {
        for (k, v) in &c {
            let key = k.to_string_lossy();
            match key.strip_prefix('!') {
                Some(removed) => view.patch.insert(removed.to_owned(), None),
                None => {
                    let value = sunrise_game_data::component_codec::nbt_component_to_json(&key, v);
                    view.patch.insert(key, Some(value))
                }
            };
        }
    }
    view
}

/// Server-only portable `Arc<ItemModels>`: prototypes from `ItemData` with empty client definitions.
pub fn load_for_server(
    item_data: &sunrise_world::item_defaults::ItemData,
) -> std::io::Result<Arc<ItemModels>> {
    let prototypes = Arc::clone(item_data.prototypes()?);
    Ok(Arc::new(ItemModels {
        definitions: BTreeMap::new(),
        prototypes,
    }))
}

/// Load `minecraft:item` registry ids from prepared `registries.json` (`Item.getId`).
pub fn load_item_ids(prepared: &Path) -> HashMap<String, i32> {
    sunrise_protocol::registry::Builtin::find(prepared)
        .and_then(|p| sunrise_protocol::registry::Builtin::load(&p).ok())
        .and_then(|b| {
            let ids = b.get("minecraft:item")?;
            let mut out = HashMap::new();
            for i in 0.. {
                let Some(name) = ids.name(i) else { break };
                out.insert(name.to_owned(), i);
            }
            Some(out)
        })
        .unwrap_or_default()
}

/// `Item.getId`, unavailable when the registry report or item is missing.
pub fn item_registry_id(item_ids: &HashMap<String, i32>, item: &str) -> Option<u32> {
    item_ids
        .get(item)
        .copied()
        .and_then(|id| id.try_into().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_assets::item_model::{ClientItem, Context, DisplayContext, FoilType, LayerContent};

    #[test]
    fn custom_model_flags_select_their_model_after_stack_nbt_decoding() {
        let mut actual = Vec::new();
        for flags in [
            Tag::List(vec![Tag::Byte(1), Tag::Byte(0)]),
            Tag::ByteArray(vec![1, 0]),
        ] {
            let mut stack = crate::items::ItemStack::new("minecraft:diamond", 1);
            let component = Tag::compound([
                ("flags", flags),
                ("floats", Tag::List(vec![Tag::Float(1.25f32.to_bits())])),
                ("colors", Tag::List(vec![Tag::Int(0x12_34_56)])),
                ("strings", Tag::List(vec![Tag::String("keep".into())])),
            ]);
            (stack.damage, stack.extra) = crate::item_data::decode_components(Some(
                &Tag::compound([("minecraft:custom_model_data", component)]),
            ));
            let view = stack_view(&stack);
            for index in 0..3 {
                let mut models = ItemModels::default();
                Arc::make_mut(&mut models.prototypes).insert(
                    "minecraft:diamond".into(),
                    BTreeMap::from([(
                        "minecraft:item_model".into(),
                        serde_json::json!("minecraft:diamond"),
                    )]),
                );
                models.definitions.insert("minecraft:diamond".into(), ClientItem::decode(&serde_json::json!({
                    "model": {"type": "minecraft:condition", "property": "minecraft:custom_model_data", "index": index,
                        "on_true": {"type": "minecraft:model", "model": "sunrise:item/yes"},
                        "on_false": {"type": "minecraft:model", "model": "sunrise:item/no"}}
                })).unwrap());
                let resolved = models.resolve(
                    &view,
                    &Context {
                        display: DisplayContext::Gui,
                        owner: None,
                        level: None,
                        seed: 0,
                    },
                    &sunrise_assets::item_model::NoEnv,
                );
                assert_eq!(resolved.layers.len(), 1);
                actual.push(
                    resolved.layers[0].content
                        == LayerContent::Model {
                            model: "sunrise:item/yes".into(),
                        },
                );
            }
            // Non-boolean fields must retain their codec's numeric/string values.
            let component = view.patch["minecraft:custom_model_data"].as_ref().unwrap();
            assert_eq!(component["floats"], serde_json::json!([1.25]));
            assert_eq!(component["colors"], serde_json::json!([0x12_34_56]));
            assert_eq!(component["strings"], serde_json::json!(["keep"]));
        }
        assert_eq!(actual, [true, false, false, true, false, false]);
    }
    #[test]
    fn nbt_components_read_as_json() {
        let tag = Tag::compound([
            ("a", Tag::Int(3)),
            ("b", Tag::List(vec![Tag::String("x".into())])),
            ("c", Tag::Float(1.5f32.to_bits())),
            ("d", Tag::Byte(1)),
        ]);
        assert_eq!(
            tag_json(&tag),
            serde_json::json!({"a": 3, "b": ["x"], "c": 1.5, "d": 1})
        );
    }
    #[test]
    fn stack_glint_override_reaches_the_resolved_item_layers() {
        use sunrise_assets::item_model::NoEnv;
        let mut models = ItemModels::default();
        models.definitions.insert(
            "sunrise:fixture".into(),
            ClientItem::from_json(
                r#"{"model":{"type":"minecraft:model","model":"sunrise:item/fixture"}}"#,
            )
            .unwrap(),
        );
        for default in [false, true] {
            Arc::make_mut(&mut models.prototypes).insert(
                "minecraft:diamond".into(),
                BTreeMap::from([
                    (
                        "minecraft:item_model".into(),
                        serde_json::json!("sunrise:fixture"),
                    ),
                    (
                        "minecraft:enchantment_glint_override".into(),
                        Value::Bool(default),
                    ),
                ]),
            );
            for (tag, flag) in [
                (Tag::Byte(1), true),
                (Tag::Byte(0), false),
                (Tag::Byte(-1), true),
                (Tag::Short(256), true),
                (Tag::Int(1), true),
                (Tag::Long(1 << 40), true),
                (Tag::Float(0.5_f32.to_bits()), true),
                (Tag::Float((-0.0_f32).to_bits()), false),
                (Tag::Double(0.5_f64.to_bits()), true),
                (Tag::Double((-0.0_f64).to_bits()), false),
                (Tag::Float(f32::NAN.to_bits()), true),
                (Tag::Double(f64::INFINITY.to_bits()), true),
            ] {
                let mut stack = crate::items::ItemStack::new("minecraft:diamond", 1);
                (stack.damage, stack.extra) = crate::item_data::decode_components(Some(
                    &Tag::compound([("minecraft:enchantment_glint_override", tag)]),
                ));
                assert_eq!(stack.has_foil(Some(default)), flag);
                let view = stack_view(&stack);
                assert_eq!(
                    view.patch["minecraft:enchantment_glint_override"],
                    Some(Value::Bool(flag))
                );
                let resolved = models.resolve(
                    &view,
                    &Context {
                        display: DisplayContext::Gui,
                        owner: None,
                        level: None,
                        seed: 0,
                    },
                    &NoEnv,
                );
                assert_eq!(resolved.layers.len(), 1);
                assert_eq!(
                    resolved.layers[0].foil,
                    if flag {
                        FoilType::Standard
                    } else {
                        FoilType::None
                    }
                );
            }
        }
    }

    #[test]
    fn custom_name_and_written_book_nbt_match_component_select_models() {
        let bread_def = ClientItem::decode(&serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:custom_name",
                "cases": [{
                    "when": {
                        "text": "",
                        "extra": [{
                            "text": "Styled Item",
                            "strikethrough": false,
                            "obfuscated": false,
                            "bold": false,
                            "italic": true,
                            "underlined": false,
                            "color": "gold"
                        }]
                    },
                    "model": {"type": "minecraft:model", "model": "example:item/styled"}
                }],
                "fallback": {"type": "minecraft:model", "model": "minecraft:item/bread"}
            }
        }))
        .unwrap();
        let book_def = ClientItem::decode(&serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:written_book_content",
                "cases": [{
                    "when": {
                        "generation": 1,
                        "pages": [{"raw": "Page 1\nLine 2"}],
                        "resolved": true,
                        "title": {"raw": "Ledger"},
                        "author": "Alice"
                    },
                    "model": {"type": "minecraft:model", "model": "example:item/ledger"}
                }],
                "fallback": {"type": "minecraft:model", "model": "minecraft:item/written_book"}
            }
        }))
        .unwrap();
        let egg_def = ClientItem::decode(&serde_json::json!({
            "model": {
                "type": "select",
                "property": "component",
                "component": "entity_data",
                "cases": [{
                    "when": {"id": "frog", "variant": "cold"},
                    "model": {"type": "minecraft:model", "model": "example:item/cold_variant"}
                }],
                "fallback": {"type": "minecraft:model", "model": "minecraft:item/frog_spawn_egg"}
            }
        }))
        .unwrap();

        let mut models = ItemModels::default();
        models
            .definitions
            .insert("minecraft:bread".into(), bread_def);
        models
            .definitions
            .insert("minecraft:written_book".into(), book_def);
        models
            .definitions
            .insert("minecraft:frog_spawn_egg".into(), egg_def);
        for id in [
            "minecraft:bread",
            "minecraft:written_book",
            "minecraft:frog_spawn_egg",
        ] {
            Arc::make_mut(&mut models.prototypes).insert(
                id.into(),
                BTreeMap::from([("minecraft:item_model".into(), Value::String(id.into()))]),
            );
        }
        let ctx = Context {
            display: DisplayContext::Gui,
            owner: None,
            level: None,
            seed: 0,
        };
        let resolve = |stack: &crate::items::ItemStack| {
            let resolved =
                models.resolve(&stack_view(stack), &ctx, &sunrise_assets::item_model::NoEnv);
            let LayerContent::Model { model } = &resolved.layers[0].content else {
                panic!("expected model");
            };
            model.clone()
        };

        let (name_nbt, _) = sunrise_core::nbt::parse_snbt(
            r#"{text:"",extra:[{text:"Styled Item",strikethrough:0b,obfuscated:0b,bold:0b,italic:1b,underlined:0b,color:"gold"}]}"#,
        )
        .unwrap();
        let mut bread = crate::items::ItemStack::new("minecraft:bread", 1);
        (bread.damage, bread.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([(
                "minecraft:custom_name",
                name_nbt,
            )])));
        assert_eq!(resolve(&bread), "example:item/styled");

        let book_nbt = Tag::compound([
            ("title", Tag::String("Ledger".into())),
            ("author", Tag::String("Alice".into())),
            ("generation", Tag::Int(1)),
            (
                "pages",
                Tag::List(vec![Tag::String("Page 1\nLine 2".into())]),
            ),
            ("resolved", Tag::Byte(1)),
        ]);
        let mut book = crate::items::ItemStack::new("minecraft:written_book", 1);
        (book.damage, book.extra) = crate::item_data::decode_components(Some(&Tag::compound([(
            "minecraft:written_book_content",
            book_nbt,
        )])));
        assert_eq!(resolve(&book), "example:item/ledger");

        let egg_nbt = Tag::compound([
            ("id", Tag::String("minecraft:frog".into())),
            ("variant", Tag::String("cold".into())),
        ]);
        let mut egg = crate::items::ItemStack::new("minecraft:frog_spawn_egg", 1);
        (egg.damage, egg.extra) = crate::item_data::decode_components(Some(&Tag::compound([(
            "minecraft:entity_data",
            egg_nbt,
        )])));
        assert_eq!(resolve(&egg), "example:item/cold_variant");
    }
}
