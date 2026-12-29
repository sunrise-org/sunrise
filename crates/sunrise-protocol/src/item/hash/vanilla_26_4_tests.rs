//! Stream bytes and hashes vanilla 26.4 printed for the components whose codec changed since
//! 26.3: SNBT through the codec, `STREAM_CODEC.encode`, then the codec over
//! `HashOps.CRC32C_INSTANCE` of the value decoded back from those bytes.
use super::Names;
use crate::{
    buf::Reader,
    item::{
        Component,
        persistent::{builtin_component_id, component_from_tag},
    },
};
use sunrise_core::{nbt::parse_snbt, vanilla_bytes::Writer};

/// The 26.4 registry ids the vectors use.
const IDS: [(&str, i32, &str); 16] = [
    ("minecraft:sound_event", 500, "minecraft:entity.generic.eat"),
    (
        "minecraft:sound_event",
        50,
        "minecraft:item.armor.equip_generic",
    ),
    (
        "minecraft:sound_event",
        51,
        "minecraft:item.armor.equip_gold",
    ),
    ("minecraft:sound_event", 999, "minecraft:item.shears.snip"),
    ("minecraft:mob_effect", 1, "minecraft:slowness"),
    ("minecraft:mob_effect", 0, "minecraft:speed"),
    ("minecraft:mob_effect", 18, "minecraft:poison"),
    ("minecraft:entity_type", 156, "minecraft:zombie"),
    ("minecraft:entity_type", 92, "minecraft:oak_boat"),
    ("minecraft:entity_type", 30, "minecraft:cow"),
    ("minecraft:data_component_type", 3, "minecraft:damage"),
    ("minecraft:data_component_type", 12, "minecraft:rarity"),
    ("minecraft:block_transformer", 2, "minecraft:honeycomb"),
    ("minecraft:dispense_behavior", 0, "minecraft:default"),
    ("minecraft:dispense_behavior", 1, "minecraft:equipment"),
    ("minecraft:sound_event", 700, "minecraft:entity.blaze.shoot"),
];
struct Registry;
impl Names for Registry {
    fn name(&self, registry: &str, id: i32) -> Option<String> {
        IDS.iter()
            .find(|(r, i, _)| *r == registry && *i == id)
            .map(|(_, _, name)| (*name).to_owned())
    }
}
fn registry_id(registry: &str, name: &str) -> Option<i32> {
    IDS.iter()
        .find(|(r, _, n)| *r == registry && *n == name)
        .map(|(_, id, _)| *id)
}

/// Component, SNBT source, stream bytes in hex, hash.
const VECTORS: [(&str, &str, &str, i32); 26] = [
    ("minecraft:tooltip_display", r#"{}"#, "010000", -982207288),
    (
        "minecraft:tooltip_display",
        r#"{split_lines:0b}"#,
        "000000",
        198929634,
    ),
    (
        "minecraft:tooltip_display",
        r#"{split_lines:1b,hide_tooltip:1b}"#,
        "010100",
        14016722,
    ),
    (
        "minecraft:tooltip_display",
        r#"{split_lines:0b,hide_tooltip:1b,hidden_components:["minecraft:damage","minecraft:rarity"]}"#,
        "000102030c",
        -566290845,
    ),
    (
        "minecraft:consumable",
        r#"{}"#,
        "3fcccccd01000100",
        -982207288,
    ),
    (
        "minecraft:consumable",
        r#"{sound:"minecraft:entity.generic.eat"}"#,
        "3fcccccd0101f5030100",
        -1537764575,
    ),
    (
        "minecraft:consumable",
        r#"{sound:{sound_id:"minecraft:bar"}}"#,
        "3fcccccd0101000d6d696e6563726166743a626172000100",
        1520278491,
    ),
    (
        "minecraft:consumable",
        r#"{sound:{sound_id:"minecraft:bar",range:4.0f}}"#,
        "3fcccccd0101000d6d696e6563726166743a62617201408000000100",
        2096886459,
    ),
    (
        "minecraft:consumable",
        r#"{consume_seconds:3.0f,animation:"drink",sound:"minecraft:entity.generic.eat",has_consume_particles:0b,on_consume_effects:[{type:"apply_effects",effects:[{id:"slowness",duration:100,show_icon:1b,show_particles:0b}],probability:0.5f},{type:"remove_effects",effects:["speed","poison"]},{type:"clear_all_effects"},{type:"teleport_randomly",diameter:16.0f,directional_particles:0b},{type:"play_sound",sound:{sound_id:"foo",range:4.0f}}]}"#,
        "404000000201f50300050001010064000001003f000000010300120203418000000004000d6d696e6563726166743a666f6f0140800000",
        2023775569,
    ),
    (
        "minecraft:equippable",
        r#"{slot:"head"}"#,
        "0400000000010101000000",
        497790992,
    ),
    (
        "minecraft:equippable",
        r#"{slot:"head",equip_sound:"minecraft:item.armor.equip_generic"}"#,
        "040133000000010101000000",
        960045507,
    ),
    (
        "minecraft:equippable",
        r#"{slot:"head",shearing_sound:"minecraft:item.shears.snip"}"#,
        "0400000000010101000001e807",
        -863842995,
    ),
    (
        "minecraft:equippable",
        r#"{slot:"chest",equip_sound:"minecraft:item.armor.equip_generic",shearing_sound:"minecraft:item.shears.snip"}"#,
        "030133000000010101000001e807",
        -1807622946,
    ),
    (
        "minecraft:equippable",
        r#"{slot:"head",equip_sound:"minecraft:item.armor.equip_gold",asset_id:"minecraft:gold",camera_overlay:"minecraft:misc/pumpkinblur",allowed_entities:"minecraft:zombie",dispensable:0b,swappable:1b,damage_on_hurt:0b,equip_on_interact:1b,can_be_sheared:1b,shearing_sound:"minecraft:item.shears.snip"}"#,
        "040134010e6d696e6563726166743a676f6c64011a6d696e6563726166743a6d6973632f70756d706b696e626c757201029c01000100010101e807",
        1830972841,
    ),
    (
        "minecraft:dispense_behavior",
        r#""minecraft:default""#,
        "0800116d696e6563726166743a64656661756c74",
        -1414794277,
    ),
    (
        "minecraft:dispense_behavior",
        r#""equipment""#,
        "0800136d696e6563726166743a65717569706d656e74",
        -1045311476,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[]"#,
        "090000000000",
        -1978007022,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"drop_item"}]"#,
        "090a000000010800047479706500136d696e6563726166743a64726f705f6974656d00",
        -1379446366,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"minecraft:transform_block",transformer:"honeycomb",junk:1b},{type:"minecraft:drop_item"}]"#,
        "090a0000000208000b7472616e73666f726d657200136d696e6563726166743a686f6e6579636f6d620800047479706500196d696e6563726166743a7472616e73666f726d5f626c6f636b000800047479706500136d696e6563726166743a64726f705f6974656d00",
        -63328212,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"minecraft:shoot_projectile",offset:[0,0.1d,0],scale:0.7f,uncertainty:6,power:1.1f}]"#,
        "090a000000010900066f6666736574060000000300000000000000003fb999999999999a00000000000000000600057363616c653fe6666660000000050005706f7765723f8ccccd05000b756e6365727461696e747940c0000008000474797065001a6d696e6563726166743a73686f6f745f70726f6a656374696c6500",
        1232427751,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"minecraft:shoot_projectile",offset:[0.0d,0.0d,0.0d],scale:1.0d,uncertainty:6.6666665f,power:1.0f,sound:{sound:"minecraft:entity.blaze.shoot",volume:{type:"constant",value:2.0f},pitch:{type:"trapezoid",min:0.8f,max:1.2f,plateau:0.0f}}}]"#,
        "090a000000010900066f666673657406000000030000000000000000000000000000000000000000000000000a0005736f756e64050006766f6c756d6540000000080005736f756e64001c6d696e6563726166743a656e746974792e626c617a652e73686f6f740a000570697463680500036d696e3f4ccccd0500036d61783f99999a050007706c6174656175000000000800047479706500136d696e6563726166743a74726170657a6f696400000600057363616c653ff0000000000000050005706f7765723f80000005000b756e6365727461696e747940d5555508000474797065001a6d696e6563726166743a73686f6f745f70726f6a656374696c6500",
        1738515372,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"minecraft:shoot_projectile",offset:[0.0d,0.0d,0.0d],scale:1.0d,uncertainty:0.0f,power:128.0f,sound:{sound:{sound_id:"a:b",range:3.0f},volume:{type:"uniform",min_inclusive:0.5f,max_exclusive:1.0f},pitch:{type:"clamped_normal",mean:1.0f,deviation:0.5f,min:0.0f,max:2.0f}}}]"#,
        "090a000000010900066f666673657406000000030000000000000000000000000000000000000000000000000a0005736f756e640a0006766f6c756d6505000d6d696e5f696e636c75736976653f00000005000d6d61785f6578636c75736976653f8000000800047479706500116d696e6563726166743a756e69666f726d000a0005736f756e64080008736f756e645f69640003613a6205000572616e676540400000000a000570697463680500036d696e000000000500036d6178400000000500046d65616e3f800000050009646576696174696f6e3f0000000800047479706500186d696e6563726166743a636c616d7065645f6e6f726d616c00000600057363616c653ff0000000000000050005706f7765724300000005000b756e6365727461696e74790000000008000474797065001a6d696e6563726166743a73686f6f745f70726f6a656374696c6500",
        -1069003834,
    ),
    (
        "minecraft:dispense_behavior",
        r#"[{type:"minecraft:shoot_projectile",offset:[0,0,0],scale:1.0d,uncertainty:1.0f,power:1.0f,sound:{sound:"minecraft:entity.blaze.shoot",volume:-3,pitch:1.0f}}]"#,
        "090a000000010900066f666673657406000000030000000000000000000000000000000000000000000000000a0005736f756e64050006766f6c756d65c0400000080005736f756e64001c6d696e6563726166743a656e746974792e626c617a652e73686f6f7405000570697463683f800000000600057363616c653ff0000000000000050005706f7765723f80000005000b756e6365727461696e74793f80000008000474797065001a6d696e6563726166743a73686f6f745f70726f6a656374696c6500",
        -193233315,
    ),
    (
        "minecraft:entity_data",
        r#"{id:"minecraft:oak_boat"}"#,
        "5c0a00",
        1797508294,
    ),
    (
        "minecraft:entity_data",
        r#"{id:"cow",NoAI:1b}"#,
        "1e0a0100044e6f41490100",
        2129544795,
    ),
    (
        "minecraft:block_transformer",
        r#""minecraft:honeycomb""#,
        "02",
        -1928219051,
    ),
];

#[test]
fn changed_components_encode_and_hash_as_vanilla_26_4_does() {
    for (name, snbt, hex, hash) in VECTORS {
        let kind = builtin_component_id(name).unwrap();
        let (tag, _) = parse_snbt(snbt).unwrap();
        let component = component_from_tag(kind, &tag, &registry_id)
            .unwrap_or_else(|error| panic!("{name} {snbt}: {error}"));
        let mut writer = Writer::new();
        component.write(kind, &mut writer);
        let bytes: String = writer.data.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(bytes, hex, "{name} {snbt}");
        let mut reader = Reader::new(&writer.data);
        let decoded = Component::read(kind, &mut reader).unwrap();
        assert_eq!(reader.remaining(), 0, "{name} {snbt}");
        assert_eq!(decoded, component, "{name} {snbt}");
        assert_eq!(decoded.hash(kind, &Registry), Some(hash), "{name} {snbt}");
    }
}

/// A name the peer cannot resolve would end its connection, so the component is refused instead.
#[test]
fn a_dispense_behavior_naming_an_unknown_entry_is_not_encoded() {
    let kind = builtin_component_id("minecraft:dispense_behavior").unwrap();
    let encode = |snbt: &str| component_from_tag(kind, &parse_snbt(snbt).unwrap().0, &registry_id);
    let shot = |sound: &str| {
        format!(
            r#"[{{type:"shoot_projectile",offset:[0,0,0],scale:1,uncertainty:1,power:1,sound:{{sound:{sound},volume:1,pitch:1}}}}]"#
        )
    };
    assert!(encode(&shot(r#"{sound_id:"test:missing"}"#)).is_ok());
    for (snbt, missing) in [
        (
            r#""test:missing""#.to_owned(),
            "minecraft:dispense_behavior entry test:missing",
        ),
        (
            r#"[{type:"transform_block",transformer:"test:missing"}]"#.to_owned(),
            "minecraft:block_transformer entry test:missing",
        ),
        (
            shot(r#""test:missing""#),
            "minecraft:sound_event entry test:missing",
        ),
    ] {
        let error = encode(&snbt).unwrap_err().to_string();
        assert!(error.contains(missing), "{snbt}: {error}");
    }
}
