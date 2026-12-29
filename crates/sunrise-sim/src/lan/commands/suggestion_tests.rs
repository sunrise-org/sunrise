use super::*;
use crate::command::{Dispatcher, Registries, network::from_packet};
use serde_json::json;
use std::collections::BTreeMap;
use sunrise_core::vanilla_bytes::Writer;
use sunrise_protocol::{
    buf::{Codec, Reader},
    packets::play::ARGUMENT_TYPES,
};

fn builtin() -> Builtin {
    let mut builtin = Builtin::default();
    builtin.registries.insert(
        "minecraft:command_argument_type".into(),
        sunrise_protocol::registry::Ids::from_names(
            ARGUMENT_TYPES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        ),
    );
    builtin
}

/// The packet as a client reads it.
fn received(tree: &CommandTree, dedicated: bool, builtin: &Builtin) -> Commands {
    let packet = tree.packet(4, dedicated, builtin);
    let mut w = Writer::new();
    Commands::write(&packet, &mut w);
    let mut r = Reader::new(&w.data);
    let decoded = Commands::read(&mut r).expect("the server's own tree decodes");
    assert_eq!(r.remaining(), 0);
    assert_eq!(decoded, packet);
    decoded
}

/// Every provider in the packet by the path of node names, redirects left alone.
fn packet_suggestions(packet: &Commands) -> BTreeMap<String, CustomSuggestion> {
    let mut found = BTreeMap::new();
    let mut open = vec![(packet.root as usize, String::new())];
    while let Some((index, path)) = open.pop() {
        for &child in &packet.nodes[index].children {
            let node = &packet.nodes[child as usize];
            let path = format!("{path} {}", node.name);
            if let Some(suggestion) = &node.suggestions {
                found.insert(path.clone(), suggestion.clone());
            }
            open.push((child as usize, path));
        }
    }
    found
}

/// Every `custom_suggestion` of the report by the same paths.
fn report_suggestions(root: &Value) -> BTreeMap<String, CustomSuggestion> {
    let mut found = BTreeMap::new();
    let mut open = vec![(root, String::new())];
    while let Some((node, path)) = open.pop() {
        for (name, child) in node["children"].as_object().into_iter().flatten() {
            let path = format!("{path} {name}");
            if let Some(suggestion) = child.get("custom_suggestion") {
                found.insert(
                    path.clone(),
                    CustomSuggestion::from_json(suggestion).unwrap(),
                );
            }
            open.push((child, path));
        }
    }
    found
}

fn tick_tree() -> CommandTree {
    let time = |values: Value| {
        json!({"type": "literal", "children": {"time": {
            "type": "argument", "argument": {"type": "minecraft:time", "min": 1},
            "custom_suggestion": {"type": "minecraft:literal", "values": values},
            "executable": true}}})
    };
    CommandTree {
        root: json!({"type": "root", "children": {
            "tick": {"type": "literal", "children": {
                "rate": {"type": "literal", "children": {"rate": {
                    "type": "argument",
                    "argument": {"type": "minecraft:float", "min": 1.0, "max": 10000.0},
                    "custom_suggestion": {"type": "minecraft:literal", "values": ["20"]},
                    "executable": true}}},
                "sprint": time(json!(["60s", "1d", "3d"])),
                "step": time(json!(["1t", "1s"]))}},
            "posteffect": {"type": "literal", "children": {"posteffect": {
                "type": "argument", "argument": {"type": "minecraft:resource_location"},
                "custom_suggestion": {"type": "minecraft:post_effects"}, "executable": true}}},
            "recipe": {"type": "literal", "children": {"recipe": {
                "type": "argument",
                "argument": {"type": "minecraft:resource", "registry": "minecraft:recipe"},
                "custom_suggestion": {"type": "minecraft:ask_server"}, "executable": true}}},
            "sound": {"type": "literal", "children": {"sound": {
                "type": "argument", "argument": {"type": "minecraft:resource_location"},
                "custom_suggestion": {"type": "minecraft:available_sounds"},
                "executable": true}}}
        }}),
    }
}

#[test]
fn a_client_completes_from_the_providers_the_server_names() {
    // No local tree to match: everything comes from the packet.
    let client = from_packet(
        &received(&tick_tree(), true, &builtin()),
        &Dispatcher::new(),
    );
    let registries = Registries {
        permission: 4,
        sounds: vec!["minecraft:ui.button.click".into()],
        post_effects: vec!["minecraft:creeper".into(), "minecraft:invert".into()],
        ..Registries::default()
    };
    let cases: [(&str, &[&str], bool); 8] = [
        ("tick rate ", &["20"], false),
        ("tick sprint ", &["1d", "3d", "60s"], false),
        ("tick sprint 6", &["60s"], false),
        ("tick step ", &["1s", "1t"], false),
        (
            "posteffect ",
            &["minecraft:creeper", "minecraft:invert"],
            false,
        ),
        ("posteffect inv", &["minecraft:invert"], false),
        ("sound button", &["minecraft:ui.button.click"], false),
        ("recipe ", &[], true),
    ];
    for (typed, expected, asks) in cases {
        let (_, list, ask) = client.client_suggestions_asking(
            &client.parse(typed, &registries),
            typed.len(),
            &registries,
        );
        let texts: Vec<_> = list.iter().map(|s| s.text.as_str()).collect();
        assert_eq!((texts.as_slice(), ask), (expected, asks), "{typed:?}");
    }
}

#[test]
fn time_bounds_reach_the_client() {
    let tree = |argument: Value| CommandTree {
        root: json!({"type": "root", "children": {"wait": {"type": "literal", "children": {
            "time": {"type": "argument", "argument": argument, "executable": true}}}}}),
    };
    let registries = Registries::default();
    let cases: [(Value, Vec<u8>, &[&str], &[&str]); 4] = [
        (
            json!({"type": "minecraft:time"}),
            vec![0],
            &["-2147483648", "2147483647"],
            &["-2147483649", "2147483648"],
        ),
        (
            json!({"type": "minecraft:time", "min": 1}),
            vec![1, 0, 0, 0, 1],
            &["1", "2147483647"],
            &["0", "-1"],
        ),
        (
            json!({"type": "minecraft:time", "max": 20}),
            vec![2, 0, 0, 0, 20],
            &["-5", "1s"],
            &["21", "1.05s"],
        ),
        (
            json!({"type": "minecraft:time", "min": 0, "max": 20}),
            vec![3, 0, 0, 0, 0, 0, 0, 0, 20],
            &["0", "20"],
            &["-1", "1d"],
        ),
    ];
    for (argument, bytes, accepted, refused) in cases {
        let packet = received(&tree(argument), true, &builtin());
        let time = packet.nodes.iter().find(|n| n.name == "time").unwrap();
        assert_eq!(time.parser.as_ref().unwrap().1.encode(), bytes);
        let client = from_packet(&packet, &Dispatcher::new());
        let runs = |time: &str| {
            client
                .parse(&format!("wait {time}"), &registries)
                .executable()
                .is_ok()
        };
        for time in accepted {
            assert!(runs(time), "{time} within {bytes:?}");
        }
        for time in refused {
            assert!(!runs(time), "{time} outside {bytes:?}");
        }
    }
}

#[test]
#[should_panic(expected = "command `tick rate rate`: invalid command suggestion")]
fn an_unknown_suggestion_type_in_the_report_is_an_error() {
    let mut tree = tick_tree();
    tree.root["children"]["tick"]["children"]["rate"]["children"]["rate"]["custom_suggestion"] =
        json!({"type": "minecraft:future"});
    tree.packet(4, true, &builtin());
}

#[test]
#[ignore = "daily"]
fn every_suggestion_of_vanillas_tree_reaches_the_wire() {
    let root = crate::prepared_test_root::prepared_root(&[&["commands.json", "registries.json"]]);
    let builtin = Builtin::load(&root.join("registries.json")).unwrap();
    let tree = CommandTree::load(&root).unwrap();

    let types = &builtin
        .get("minecraft:command_argument_type")
        .expect("the argument type registry")
        .names;
    assert!(types.iter().eq(ARGUMENT_TYPES.iter()));
    let contexts = builtin.get("minecraft:context_key_set").unwrap();
    let loot_table = ARGUMENT_TYPES
        .iter()
        .position(|&name| name == "minecraft:loot_table")
        .unwrap() as i32;
    for id in 0..=contexts.names.len() as i32 {
        let mut w = Writer::new();
        w.varint(id);
        assert_eq!(
            ArgumentProperties::decode(loot_table, &w.data).is_ok(),
            (id as usize) < contexts.names.len(),
            "context key set {id}"
        );
    }
    let suggestion_types = builtin.get("minecraft:command_suggestion_type").unwrap();
    for name in &suggestion_types.names {
        let suggestion = CustomSuggestion::from_json(&json!({"type": name, "values": []})).unwrap();
        let mut w = Writer::new();
        CustomSuggestion::write(&suggestion, &mut w);
        assert_eq!(Some(i32::from(w.data[0])), suggestion_types.id(name));
    }

    // A dedicated server registers every root but the integrated server's, which name no provider.
    let expected = report_suggestions(&tree.root);
    assert_eq!(expected.len(), 133);
    assert_eq!(
        packet_suggestions(&received(&tree, true, &builtin)),
        expected
    );
    let integrated = packet_suggestions(&received(&tree, false, &builtin));
    let root_of = |path: &str| path.split(' ').nth(1).unwrap_or_default().to_owned();
    assert!(
        integrated.iter().eq(expected
            .iter()
            .filter(|(path, _)| selected(&root_of(path), false)))
    );
}
