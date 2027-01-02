//! Portable item-stack view, NBT-to-JSON component conversion, server item models, and item registry IDs.
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, OnceLock},
};
use sunrise_assets::item_model::{
    ComponentNbtLookup, ComponentSelectCodec, DecodedComponent, ItemModels, SelectCaseDecodeError,
    StackView,
};
use sunrise_core::nbt::Tag;
use sunrise_world::component_value::{self, Value as ComponentValue};

struct WorldComponentSelectCodec {
    builtin: Option<Arc<sunrise_protocol::registry::Builtin>>,
}

impl WorldComponentSelectCodec {
    fn match_value(
        current: &ComponentValue,
        cases: &mut dyn Iterator<Item = (usize, &DecodedComponent)>,
    ) -> Option<usize> {
        for (index, key) in cases {
            if key
                .0
                .downcast_ref::<ComponentValue>()
                .is_some_and(|expected| expected == current)
            {
                return Some(index);
            }
        }
        None
    }

    fn with_registries<R>(
        &self,
        f: impl FnOnce(component_value::source::TypedDataRegistries<'_>) -> R,
    ) -> R {
        let entity_ids = self
            .builtin
            .as_ref()
            .and_then(|b| b.get("minecraft:entity_type"));
        let block_entity_ids = self
            .builtin
            .as_ref()
            .and_then(|b| b.get("minecraft:block_entity_type"));
        let registered_block_entities = sunrise_game_data::block_entity_types::current();
        let has_entity = |id: &str| entity_ids.is_some_and(|ids| ids.id(id).is_some());
        let has_block_entity = |id: &str| {
            registered_block_entities.is_some_and(|types| types.registered(id).is_some())
                || block_entity_ids.is_some_and(|ids| ids.id(id).is_some())
        };
        let registries = component_value::source::TypedDataRegistries {
            has_entity_type: entity_ids.is_some().then_some(&has_entity as &_),
            has_block_entity_type: (registered_block_entities.is_some()
                || block_entity_ids.is_some())
            .then_some(&has_block_entity as &_),
        };
        f(registries)
    }
}

impl ComponentSelectCodec for WorldComponentSelectCodec {
    fn is_persistent(&self, component: &str) -> bool {
        component_value::is_persistent(component)
    }

    fn decode_json(
        &self,
        component: &str,
        value: &Value,
    ) -> Result<DecodedComponent, SelectCaseDecodeError> {
        self.with_registries(|registries| {
            component_value::json::decode_component_json_with_registries(
                component,
                value,
                &|_| false,
                registries,
            )
        })
        .map(|decoded| DecodedComponent(Arc::new(decoded)))
        .map_err(SelectCaseDecodeError::Mismatch)
    }

    fn eq(&self, a: &DecodedComponent, b: &DecodedComponent) -> bool {
        a.0.downcast_ref::<ComponentValue>()
            .zip(b.0.downcast_ref::<ComponentValue>())
            .is_some_and(|(a, b)| a == b)
    }

    fn select_nbt(
        &self,
        component: &str,
        tag: &Tag,
        cases: &mut dyn Iterator<Item = (usize, &DecodedComponent)>,
    ) -> Option<usize> {
        let current = self
            .with_registries(|registries| {
                component_value::source::from_component_tag_with_registries(
                    component,
                    tag,
                    &|_| false,
                    registries,
                )
            })
            .ok()?;
        Self::match_value(&current, cases)
    }

    fn select_json(
        &self,
        component: &str,
        value: &Value,
        cases: &mut dyn Iterator<Item = (usize, &DecodedComponent)>,
    ) -> Option<usize> {
        let current = self
            .with_registries(|registries| {
                component_value::json::decode_component_json_with_registries(
                    component,
                    value,
                    &|_| false,
                    registries,
                )
            })
            .ok()?;
        Self::match_value(&current, cases)
    }
}

/// Shared typed component decoder for client `minecraft:select` (`minecraft:component`) items.
pub fn component_select_codec() -> Arc<dyn ComponentSelectCodec> {
    static CODEC: OnceLock<Arc<dyn ComponentSelectCodec>> = OnceLock::new();
    Arc::clone(CODEC.get_or_init(|| component_select_codec_with_builtin(None)))
}

/// Typed component decoder validating `entity_data` and `block_entity_data` against loaded registries.
pub fn component_select_codec_with_builtin(
    builtin: Option<Arc<sunrise_protocol::registry::Builtin>>,
) -> Arc<dyn ComponentSelectCodec> {
    Arc::new(WorldComponentSelectCodec { builtin })
}

/// Borrow or convert one stack component patch entry without projecting the whole stack view.
pub fn stack_component_nbt<'a>(
    stack: &'a crate::items::ItemStack,
    id: &str,
) -> ComponentNbtLookup<'a> {
    match crate::item_data::stack_component_tag(stack, id) {
        None => ComponentNbtLookup::Absent,
        Some(None) => ComponentNbtLookup::Removed,
        Some(Some(tag)) => ComponentNbtLookup::Present(tag),
    }
}

/// An NBT value as the JSON its component codec reads.
pub fn tag_json(tag: &Tag) -> Value {
    match tag {
        Tag::End => Value::Null,
        Tag::Byte(v) => Value::from(*v),
        Tag::Short(v) => Value::from(*v),
        Tag::Int(v) => Value::from(*v),
        Tag::Long(v) => Value::from(*v),
        Tag::Float(bits) => serde_json::Number::from_f64(f64::from(f32::from_bits(*bits)))
            .map_or(Value::Null, Value::Number),
        Tag::Double(bits) => {
            serde_json::Number::from_f64(f64::from_bits(*bits)).map_or(Value::Null, Value::Number)
        }
        Tag::ByteArray(a) => Value::Array(a.iter().map(|b| Value::from(*b as i8)).collect()),
        Tag::String(s) => Value::String(s.to_string_lossy()),
        Tag::List(l) => Value::Array(l.iter().map(tag_json).collect()),
        Tag::Compound(c) => Value::Object(
            c.iter()
                .map(|(k, v)| (k.to_string_lossy(), tag_json(v)))
                .collect(),
        ),
        Tag::IntArray(a) => Value::Array(a.iter().map(|v| Value::from(*v)).collect()),
        Tag::LongArray(a) => Value::Array(a.iter().map(|v| Value::from(*v)).collect()),
    }
}
/// Custom model flags use Codec.BOOL even though NBT stores them as numbers.
/// Keep the other custom-model fields, and generic NBT JSON, numeric.
fn custom_model_data_json(tag: &Tag) -> Value {
    let mut value = tag_json(tag);
    let flags: Option<Vec<Value>> = match tag.get("flags") {
        Some(Tag::List(flags)) => flags
            .iter()
            .map(|flag| crate::item_data::component_bool(flag).map(Value::Bool))
            .collect(),
        Some(Tag::ByteArray(flags)) => flags
            .iter()
            .map(|flag| crate::item_data::component_bool(&Tag::Byte(*flag as i8)).map(Value::Bool))
            .collect(),
        Some(Tag::IntArray(flags)) => flags
            .iter()
            .map(|flag| crate::item_data::component_bool(&Tag::Int(*flag)).map(Value::Bool))
            .collect(),
        Some(Tag::LongArray(flags)) => flags
            .iter()
            .map(|flag| crate::item_data::component_bool(&Tag::Long(*flag)).map(Value::Bool))
            .collect(),
        _ => None,
    };
    if let (Some(flags), Some(object)) = (flags, value.as_object_mut()) {
        object.insert("flags".into(), Value::Array(flags));
    }
    value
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
                    // The component codec turns NBT numeric booleans into JSON booleans.
                    // Generic NBT conversion must keep unrelated bytes numeric.
                    let value = if key == "minecraft:enchantment_glint_override" {
                        crate::item_data::component_bool(v)
                            .map(Value::Bool)
                            .unwrap_or_else(|| tag_json(v))
                    } else if key == "minecraft:custom_model_data" {
                        custom_model_data_json(v)
                    } else {
                        tag_json(v)
                    };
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
    fn world_component_select_codec_matches_nbt_snbt_prototypes_and_rejects_invalid() {
        use sunrise_assets::item_model::{ItemEnv, ItemModelDecoders};
        use sunrise_core::nbt::Compound;

        struct StackEnv<'a>(&'a crate::items::ItemStack);
        impl ItemEnv for StackEnv<'_> {
            fn stack_component_nbt(
                &self,
                _stack: &StackView,
                component: &str,
            ) -> ComponentNbtLookup<'_> {
                stack_component_nbt(self.0, component)
            }
        }

        let codec = component_select_codec();
        let decoders = ItemModelDecoders {
            component_codec: Some(&codec),
            ..Default::default()
        };
        let resolve_case = |def: Value,
                            stack: &crate::items::ItemStack,
                            protos: &[(&str, &str, Value)]|
         -> String {
            let item = ClientItem::decode_with(&def, &decoders).unwrap();
            let mut models = ItemModels::default();
            models.definitions.insert("sunrise:test".into(), item);
            let proto_map = Arc::make_mut(&mut models.prototypes);
            for (item_id, comp, val) in protos {
                proto_map
                    .entry((*item_id).to_owned())
                    .or_default()
                    .insert((*comp).to_owned(), val.clone());
            }
            let view = stack_view(stack);
            let resolved = models.resolve(
                &view,
                &Context {
                    display: DisplayContext::Gui,
                    owner: None,
                    level: None,
                    seed: 0,
                },
                &StackEnv(stack),
            );
            match &resolved.layers[0].content {
                LayerContent::Model { model } => model.clone(),
                other => panic!("expected model layer, got {other:?}"),
            }
        };

        // Styled custom_name with list shorthand + NBT booleans matches named "gold", not "#ffaa00".
        let name_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:custom_name",
                "cases": [{
                    "when": [{
                        "text": "Styled Item",
                        "color": "gold",
                        "bold": true,
                        "italic": false
                    }],
                    "model": {"type": "minecraft:model", "model": "sunrise:item/hit"}
                }],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut bread_gold = crate::items::ItemStack::new("minecraft:bread", 1);
        let gold_tag = Tag::compound([
            ("text", Tag::String("Styled Item".into())),
            ("color", Tag::String("gold".into())),
            ("bold", Tag::Byte(1)),
            ("italic", Tag::Byte(0)),
        ]);
        (bread_gold.damage, bread_gold.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                ("minecraft:custom_name", gold_tag),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(name_def.clone(), &bread_gold, &[]),
            "sunrise:item/hit"
        );

        let mut bread_hex = crate::items::ItemStack::new("minecraft:bread", 1);
        let hex_tag = Tag::compound([
            ("text", Tag::String("Styled Item".into())),
            ("color", Tag::String("#ffaa00".into())),
            ("bold", Tag::Byte(1)),
            ("italic", Tag::Byte(0)),
        ]);
        (bread_hex.damage, bread_hex.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                ("minecraft:custom_name", hex_tag),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(resolve_case(name_def, &bread_hex, &[]), "sunrise:item/miss");

        // Written book resolved default + title/author/pages match, missing title refuses decode.
        let bad_book = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:written_book_content",
                "cases": [{"when": {"author": "A", "pages": []}, "model": {"type": "minecraft:empty"}}]
            }
        });
        assert!(ClientItem::decode_with(&bad_book, &decoders).is_err());

        let book_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:written_book_content",
                "cases": [{
                    "when": {"title": "Guide", "author": "Author", "pages": ["Page 1"]},
                    "model": {"type": "minecraft:model", "model": "sunrise:item/book_hit"}
                }],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut book = crate::items::ItemStack::new("minecraft:written_book", 1);
        let book_tag = Tag::compound([
            (
                "title",
                Tag::compound([("raw", Tag::String("Guide".into()))]),
            ),
            ("author", Tag::String("Author".into())),
            (
                "pages",
                Tag::List(vec![Tag::compound([("raw", Tag::String("Page 1".into()))])]),
            ),
            ("resolved", Tag::Byte(0)),
        ]);
        (book.damage, book.extra) = crate::item_data::decode_components(Some(&Tag::compound([
            ("minecraft:written_book_content", book_tag),
            ("minecraft:item_model", Tag::String("sunrise:test".into())),
        ])));
        assert_eq!(resolve_case(book_def, &book, &[]), "sunrise:item/book_hit");

        // Entity data accepts SNBT case and preserves NBT numeric tags (1b != 1).
        let entity_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:entity_data",
                "cases": [{
                    "when": "{id:\"frog\",Silent:1b}",
                    "model": {"type": "minecraft:model", "model": "sunrise:item/frog_hit"}
                }],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut frog_byte = crate::items::ItemStack::new("minecraft:frog_spawn_egg", 1);
        (frog_byte.damage, frog_byte.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:entity_data",
                    Tag::compound([
                        ("id", Tag::String("minecraft:frog".into())),
                        ("Silent", Tag::Byte(1)),
                    ]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(entity_def.clone(), &frog_byte, &[]),
            "sunrise:item/frog_hit"
        );

        let mut frog_int = crate::items::ItemStack::new("minecraft:frog_spawn_egg", 1);
        (frog_int.damage, frog_int.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:entity_data",
                    Tag::compound([
                        ("id", Tag::String("minecraft:frog".into())),
                        ("Silent", Tag::Int(1)),
                    ]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(entity_def, &frog_int, &[]),
            "sunrise:item/miss"
        );

        // Prototype jukebox_playable ("minecraft:13" == "13") matches and !removal misses.
        let disc_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:jukebox_playable",
                "cases": [{"when": "13", "model": {"type": "minecraft:model", "model": "sunrise:item/disc_hit"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut disc = crate::items::ItemStack::new("minecraft:music_disc_13", 1);
        (disc.damage, disc.extra) = crate::item_data::decode_components(Some(&Tag::compound([(
            "minecraft:item_model",
            Tag::String("sunrise:test".into()),
        )])));
        assert_eq!(
            resolve_case(
                disc_def.clone(),
                &disc,
                &[(
                    "minecraft:music_disc_13",
                    "minecraft:jukebox_playable",
                    serde_json::json!("minecraft:13")
                )],
            ),
            "sunrise:item/disc_hit"
        );
        (disc.damage, disc.extra) = crate::item_data::decode_components(Some(&Tag::compound([
            (
                "!minecraft:jukebox_playable",
                Tag::Compound(Compound::new()),
            ),
            ("minecraft:item_model", Tag::String("sunrise:test".into())),
        ])));
        assert_eq!(
            resolve_case(
                disc_def,
                &disc,
                &[(
                    "minecraft:music_disc_13",
                    "minecraft:jukebox_playable",
                    serde_json::json!("minecraft:13")
                )],
            ),
            "sunrise:item/miss"
        );

        // Two-line lore uses compactListCodec fallback onto the whole array, and tooltip_display compares sets.
        let lore_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:lore",
                "cases": [{"when": ["One", "Two"], "model": {"type": "minecraft:model", "model": "sunrise:item/lore_hit"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut stick = crate::items::ItemStack::new("minecraft:stick", 1);
        (stick.damage, stick.extra) = crate::item_data::decode_components(Some(&Tag::compound([
            (
                "minecraft:lore",
                Tag::List(vec![Tag::String("One".into()), Tag::String("Two".into())]),
            ),
            ("minecraft:item_model", Tag::String("sunrise:test".into())),
        ])));
        assert_eq!(resolve_case(lore_def, &stick, &[]), "sunrise:item/lore_hit");

        let tooltip_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:tooltip_display",
                "cases": [{"when": {"hidden_components": ["damage", "lore", "damage"]}, "model": {"type": "minecraft:model", "model": "sunrise:item/tip_hit"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        (stick.damage, stick.extra) = crate::item_data::decode_components(Some(&Tag::compound([
            (
                "minecraft:tooltip_display",
                Tag::compound([(
                    "hidden_components",
                    Tag::List(vec![
                        Tag::String("minecraft:lore".into()),
                        Tag::String("minecraft:damage".into()),
                    ]),
                )]),
            ),
            ("minecraft:item_model", Tag::String("sunrise:test".into())),
        ])));
        assert_eq!(
            resolve_case(tooltip_def, &stick, &[]),
            "sunrise:item/tip_hit"
        );

        // Custom model data matches RGB triple against packed int, and transient component refuses decode.
        let cmd_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:custom_model_data",
                "cases": [{"when": {"colors": [[1.0, 0.0, 0.0]]}, "model": {"type": "minecraft:model", "model": "sunrise:item/cmd_hit"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        (stick.damage, stick.extra) = crate::item_data::decode_components(Some(&Tag::compound([
            (
                "minecraft:custom_model_data",
                Tag::compound([("colors", Tag::List(vec![Tag::Int(0xFFFF_0000_u32 as i32)]))]),
            ),
            ("minecraft:item_model", Tag::String("sunrise:test".into())),
        ])));
        assert_eq!(resolve_case(cmd_def, &stick, &[]), "sunrise:item/cmd_hit");

        let transient_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:creative_slot_lock",
                "cases": [{"when": {}, "model": {"type": "minecraft:empty"}}]
            }
        });
        assert!(ClientItem::decode_with(&transient_def, &decoders).is_err());

        // Distinct text type discriminators remain unequal and do not collide as duplicates.
        let text_disc_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:custom_name",
                "cases": [
                    {"when": {"type": "text", "text": "A", "translate": "item.minecraft.stick"}, "model": {"type": "minecraft:model", "model": "sunrise:item/a"}},
                    {"when": {"type": "translatable", "text": "A", "translate": "item.minecraft.stick"}, "model": {"type": "minecraft:model", "model": "sunrise:item/b"}}
                ]
            }
        });
        assert!(ClientItem::decode_with(&text_disc_def, &decoders).is_ok());

        // Builtin registry validation rejects unregistered block entity ids like frog.
        let builtin = Arc::new(
            sunrise_protocol::registry::Builtin::parse(
                r#"{"minecraft:entity_type":{"entries":{"minecraft:frog":{"protocol_id":0}}},"minecraft:block_entity_type":{"entries":{"minecraft:chest":{"protocol_id":0}}}}"#,
            )
            .unwrap(),
        );
        let reg_codec = component_select_codec_with_builtin(Some(builtin));
        let reg_decoders = ItemModelDecoders {
            component_codec: Some(&reg_codec),
            ..Default::default()
        };
        let bad_block_entity = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:block_entity_data",
                "cases": [{"when": "{id:\"frog\"}", "model": {"type": "minecraft:empty"}}]
            }
        });
        assert!(ClientItem::decode_with(&bad_block_entity, &reg_decoders).is_err());
        let good_block_entity = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:block_entity_data",
                "cases": [{"when": "{id:\"chest\"}", "model": {"type": "minecraft:empty"}}]
            }
        });
        assert!(ClientItem::decode_with(&good_block_entity, &reg_decoders).is_ok());

        // Bucket entity data accepts SNBT strings and preserves byte vs int tags.
        let bucket_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:bucket_entity_data",
                "cases": [{"when": "{NoAI:1b}", "model": {"type": "minecraft:model", "model": "sunrise:item/bucket_hit"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut bucket_byte = crate::items::ItemStack::new("minecraft:cod_bucket", 1);
        (bucket_byte.damage, bucket_byte.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:bucket_entity_data",
                    Tag::compound([("NoAI", Tag::Byte(1))]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(bucket_def.clone(), &bucket_byte, &[]),
            "sunrise:item/bucket_hit"
        );
        let mut bucket_int = crate::items::ItemStack::new("minecraft:cod_bucket", 1);
        (bucket_int.damage, bucket_int.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:bucket_entity_data",
                    Tag::compound([("NoAI", Tag::Int(1))]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(bucket_def, &bucket_int, &[]),
            "sunrise:item/miss"
        );

        // Negative zero float sign stays distinct in custom_model_data.floats.
        let neg_zero_def = serde_json::json!({
            "model": {
                "type": "minecraft:select",
                "property": "minecraft:component",
                "component": "minecraft:custom_model_data",
                "cases": [{"when": {"floats": [-0.0]}, "model": {"type": "minecraft:model", "model": "sunrise:item/neg_zero"}}],
                "fallback": {"type": "minecraft:model", "model": "sunrise:item/miss"}
            }
        });
        let mut stick_neg = crate::items::ItemStack::new("minecraft:stick", 1);
        (stick_neg.damage, stick_neg.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:custom_model_data",
                    Tag::compound([("floats", Tag::List(vec![Tag::Float((-0.0_f32).to_bits())]))]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(neg_zero_def.clone(), &stick_neg, &[]),
            "sunrise:item/neg_zero"
        );
        let mut stick_pos = crate::items::ItemStack::new("minecraft:stick", 1);
        (stick_pos.damage, stick_pos.extra) =
            crate::item_data::decode_components(Some(&Tag::compound([
                (
                    "minecraft:custom_model_data",
                    Tag::compound([("floats", Tag::List(vec![Tag::Float(0.0_f32.to_bits())]))]),
                ),
                ("minecraft:item_model", Tag::String("sunrise:test".into())),
            ])));
        assert_eq!(
            resolve_case(neg_zero_def, &stick_pos, &[]),
            "sunrise:item/miss"
        );

        // Bundle selected item preserves raw NBT tags (1b hits, 1 misses).
        let bundle_def = ClientItem::decode_with(
            &serde_json::json!({"model": {"type": "minecraft:bundle/selected_item"}}),
            &decoders,
        )
        .unwrap();
        let inner_def = ClientItem::decode_with(
            &serde_json::json!({
                "model": {
                    "type": "minecraft:select",
                    "property": "minecraft:component",
                    "component": "minecraft:entity_data",
                    "cases": [{"when": "{id:\"frog\",Silent:1b}", "model": {"type": "minecraft:model", "model": "sunrise:item/bundle_hit"}}],
                    "fallback": {"type": "minecraft:model", "model": "sunrise:item/bundle_miss"}
                }
            }),
            &decoders,
        )
        .unwrap();
        let mut bundle_models = ItemModels::default();
        bundle_models
            .definitions
            .insert("sunrise:bundle".into(), bundle_def);
        bundle_models
            .definitions
            .insert("sunrise:inner".into(), inner_def);
        for silent in [Tag::Byte(1), Tag::Int(1)] {
            let mut bundle = crate::items::ItemStack::new("minecraft:bundle", 1);
            (bundle.damage, bundle.extra) =
                crate::item_data::decode_components(Some(&Tag::compound([
                    ("minecraft:item_model", Tag::String("sunrise:bundle".into())),
                    (
                        "minecraft:bundle_contents",
                        Tag::List(vec![Tag::compound([
                            ("id", Tag::String("minecraft:frog_spawn_egg".into())),
                            (
                                "components",
                                Tag::compound([
                                    ("minecraft:item_model", Tag::String("sunrise:inner".into())),
                                    (
                                        "minecraft:entity_data",
                                        Tag::compound([
                                            ("id", Tag::String("minecraft:frog".into())),
                                            ("Silent", silent.clone()),
                                        ]),
                                    ),
                                ]),
                            ),
                        ])]),
                    ),
                ])));
            let mut view = stack_view(&bundle);
            view.bundle_selected = 0;
            let resolved = bundle_models.resolve(
                &view,
                &Context {
                    display: DisplayContext::Gui,
                    owner: None,
                    level: None,
                    seed: 0,
                },
                &StackEnv(&bundle),
            );
            let expected = if matches!(silent, Tag::Byte(1)) {
                "sunrise:item/bundle_hit"
            } else {
                "sunrise:item/bundle_miss"
            };
            assert_eq!(
                resolved.layers[0].content,
                LayerContent::Model {
                    model: expected.into()
                }
            );
        }
    }
}
