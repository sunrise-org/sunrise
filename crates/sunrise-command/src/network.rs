//! The command tree a server sends (ClientboundCommandsPacket) as a
//! dispatcher the chat parses, colours and completes with
//! (ClientPacketListener.handleCommands).
//!
//! The packet holds each argument's parser and its network properties. A
//! node the client's own vanilla tree has at the same path takes that node's
//! argument type and suggestion provider (the parsers' suggestion lists and
//! the custom providers are the same code on both sides); any other node
//! (another server's or a mod's) gets the type its parser and properties
//! describe.
use super::{ArgType, Dispatcher, Node, NodeKind, RegistryId, Suggests, Text};
use std::collections::VecDeque;
use sunrise_core::java_regex::Reports;
use sunrise_protocol::packets::play::{
    ARGUMENT_TYPES, ArgumentProperties, Commands, CustomSuggestion,
};

/// The command id of every executable node of a server's tree: the chat
/// sends the command, the server runs it.
pub const SERVER_COMMAND: &str = "server";

/// The dispatcher for a server's tree. `local` is the client's own tree
/// (vanilla's), whose matching nodes lend their types and providers, not executor bindings.
pub fn from_packet(packet: &Commands, local: &Dispatcher) -> Dispatcher {
    let count = packet.nodes.len();
    // A decoded packet always names a root node (`Commands::read`); a tree built in process
    // without one has nothing to convert.
    if count == 0 {
        return Dispatcher::new();
    }
    let root = usize::try_from(packet.root)
        .ok()
        .filter(|&r| r < count)
        .unwrap_or(0);
    // The packet's root becomes node 0, the others follow in packet order.
    let index = |i: usize| -> usize {
        if i == root {
            0
        } else if i < root {
            i + 1
        } else {
            i
        }
    };
    let valid = |c: &i32| usize::try_from(*c).ok().filter(|&c| c < count);
    // The local node at the same path, found breadth first from the roots
    // along children (redirects are not paths of their own).
    let mut matched: Vec<Option<usize>> = vec![None; count];
    matched[root] = Some(0);
    let mut queue = VecDeque::from([root]);
    let mut seen = [root]
        .into_iter()
        .collect::<sunrise_core::fast_hash::FxHashSet<_>>(); // LOOKUP
    while let Some(n) = queue.pop_front() {
        for c in packet.nodes[n].children.iter().filter_map(valid) {
            if !seen.insert(c) {
                continue;
            }
            let node = &packet.nodes[c];
            matched[c] = matched[n].and_then(|l| {
                local.nodes[l].children.iter().copied().find(|&lc| {
                    let ln = &local.nodes[lc];
                    ln.name() == node.name
                        && matches!(
                            (&ln.kind, node.kind),
                            (NodeKind::Literal(_), 1) | (NodeKind::Argument { .. }, 2)
                        )
                })
            });
            queue.push_back(c);
        }
    }
    let mut nodes = vec![None; count];
    let reports = Reports::default();
    for (i, node) in packet.nodes.iter().enumerate() {
        let local_node = matched[i].map(|l| &local.nodes[l]);
        let kind = match node.kind {
            1 => NodeKind::Literal(node.name.clone()),
            2 => {
                let mut ty = match local_node.map(|l| &l.kind) {
                    Some(NodeKind::Argument { ty, .. }) => ty.clone(),
                    // `Commands::read` refused every parser this could fail on.
                    _ => node
                        .parser
                        .as_ref()
                        .ok_or_else(|| sunrise_protocol::Error::new("no parser"))
                        .and_then(|(id, props)| argument_type(*id, props))
                        .unwrap_or_else(|e| panic!("command argument `{}`: {e}", node.name)),
                };
                if let ArgType::Pattern { pattern, .. } = &mut ty {
                    *pattern = pattern.clone().reporting_to(&reports);
                }
                NodeKind::Argument {
                    name: node.name.clone(),
                    ty,
                }
            }
            _ => NodeKind::Root,
        };
        // The server's own providers arrive as `ask_server` (`CustomSuggestion.serializable`).
        let suggests = node.suggestions.as_ref().map(Suggests::from);
        nodes[index(i)] = Some(Node {
            kind: if i == root { NodeKind::Root } else { kind },
            children: node.children.iter().filter_map(valid).map(index).collect(),
            command: node.executable.then_some(SERVER_COMMAND),
            redirect: node.redirect.as_ref().and_then(valid).map(index),
            // The server sent only what the player may use.
            permission: 0,
            execution_permission: 0,
            suggests,
            restricted: node.restricted,
        });
    }
    let mut d = Dispatcher::new();
    d.nodes = nodes.into_iter().flatten().collect();
    d
}

impl From<&CustomSuggestion> for Suggests {
    fn from(suggestion: &CustomSuggestion) -> Self {
        match suggestion {
            CustomSuggestion::AskServer => Self::AskServer,
            CustomSuggestion::AvailableSounds => Self::AvailableSounds,
            CustomSuggestion::SummonableEntities => Self::SummonableEntities,
            CustomSuggestion::PostEffects => Self::PostEffects,
            CustomSuggestion::Literal(values) => Self::Literal(values.clone()),
        }
    }
}

/// The argument type a parser and its properties describe (`SerializableArgument.toBrigadier`).
/// Another parser's properties, and an unknown parser, are refused.
pub fn argument_type(
    id: i32,
    properties: &ArgumentProperties,
) -> Result<ArgType, sunrise_protocol::Error> {
    let name = usize::try_from(id)
        .ok()
        .and_then(|i| ARGUMENT_TYPES.get(i))
        .copied()
        .ok_or_else(|| sunrise_protocol::Error::new(format!("unknown argument type {id}")))?;
    let resource = |id| ArgType::ResourceOrId(RegistryId::from_static(id));
    Ok(match (name, properties) {
        ("minecraft:integer", ArgumentProperties::Integer { min, max }) => ArgType::Integer {
            min: min.unwrap_or(i32::MIN),
            max: max.unwrap_or(i32::MAX),
        },
        ("minecraft:long", ArgumentProperties::Long { min, max }) => ArgType::Long {
            min: min.unwrap_or(i64::MIN),
            max: max.unwrap_or(i64::MAX),
        },
        ("minecraft:float", ArgumentProperties::Float { min, max }) => ArgType::Float {
            min: min.unwrap_or(f32::MIN),
            max: max.unwrap_or(f32::MAX),
        },
        ("minecraft:double", ArgumentProperties::Double { min, max }) => ArgType::Double {
            min: min.unwrap_or(f64::MIN),
            max: max.unwrap_or(f64::MAX),
        },
        ("minecraft:time", ArgumentProperties::Time { min, max }) => ArgType::Time {
            min: min.unwrap_or(i32::MIN),
            max: max.unwrap_or(i32::MAX),
        },
        (
            "minecraft:entity",
            ArgumentProperties::Entity {
                single,
                players_only,
            },
        ) => ArgType::Entity {
            single: *single,
            players: *players_only,
        },
        ("minecraft:vec2", ArgumentProperties::Vec2 { center }) => {
            ArgType::Vec2 { center: *center }
        }
        ("minecraft:vec3", ArgumentProperties::Vec3 { center }) => {
            ArgType::Vec3 { center: *center }
        }
        ("minecraft:score_holder", ArgumentProperties::ScoreHolder { multiple }) => {
            ArgType::ScoreHolder {
                multiple: *multiple,
            }
        }
        ("minecraft:resource", ArgumentProperties::Registry(registry)) => {
            ArgType::Res(RegistryId::from_identifier(registry.clone()))
        }
        ("minecraft:resource_or_tag", ArgumentProperties::Registry(registry)) => {
            ArgType::ResOrTag(RegistryId::from_identifier(registry.clone()))
        }
        ("minecraft:resource_selector", ArgumentProperties::Registry(registry)) => {
            ArgType::ResourceSelector(RegistryId::from_identifier(registry.clone()))
        }
        (
            "minecraft:pattern",
            ArgumentProperties::Pattern {
                pattern,
                error_message,
            },
        ) => ArgType::Pattern {
            pattern: pattern.clone(),
            error_message: error_message
                .as_deref()
                .map(|tag| Text::from(sunrise_game_data::scoreboard::tag_to_json(tag))),
        },
        ("minecraft:loot_table", ArgumentProperties::ContextKeySet(_)) => {
            resource("minecraft:loot_table")
        }
        ("minecraft:loot_predicate", ArgumentProperties::ContextKeySet(_)) => {
            resource("minecraft:predicate")
        }
        ("minecraft:loot_modifier", ArgumentProperties::ContextKeySet(_)) => {
            resource("minecraft:item_modifier")
        }
        ("minecraft:context_float_provider", ArgumentProperties::ContextKeySet(_)) => {
            resource("minecraft:context_float_provider")
        }
        ("minecraft:context_int_provider", ArgumentProperties::ContextKeySet(_)) => {
            resource("minecraft:context_int_provider")
        }
        ("minecraft:slot_source", ArgumentProperties::ContextKeySet(_)) => ArgType::SlotSource,
        ("minecraft:bool", _) => ArgType::Bool,
        ("minecraft:word", _) => ArgType::Word,
        ("minecraft:quoted_string", _) => ArgType::Str,
        ("minecraft:greedy_string", _) => ArgType::Greedy,
        ("minecraft:game_profile", _) => ArgType::GameProfile,
        ("minecraft:block_pos", _) => ArgType::BlockPos,
        ("minecraft:column_pos", _) => ArgType::ColumnPos,
        ("minecraft:block_state", _) => ArgType::BlockState,
        ("minecraft:block_predicate", _) => ArgType::BlockPredicate,
        ("minecraft:item_stack", _) => ArgType::Item,
        ("minecraft:item_predicate", _) => ArgType::ItemPredicate,
        ("minecraft:team_color", _) => ArgType::TeamColor,
        ("minecraft:hex_color", _) => ArgType::HexColor,
        ("minecraft:component", _) => ArgType::Component,
        ("minecraft:style", _) => ArgType::Style,
        ("minecraft:message", _) => ArgType::Message,
        ("minecraft:nbt_compound_tag", _) => ArgType::Nbt,
        ("minecraft:nbt_tag", _) => ArgType::NbtTag,
        ("minecraft:nbt_path", _) => ArgType::NbtPath,
        ("minecraft:objective", _) => ArgType::Objective,
        ("minecraft:objective_criteria", _) => ArgType::Criteria,
        ("minecraft:operation", _) => ArgType::Operation,
        ("minecraft:particle", _) => ArgType::Particle,
        ("minecraft:angle", _) => ArgType::Angle,
        ("minecraft:rotation", _) => ArgType::Rotation,
        ("minecraft:scoreboard_slot", _) => ArgType::ScoreboardSlot,
        ("minecraft:swizzle", _) => ArgType::Swizzle,
        ("minecraft:team", _) => ArgType::Team,
        ("minecraft:item_slot", _) => ArgType::Slot,
        ("minecraft:item_slots", _) => ArgType::Slots,
        ("minecraft:resource_location", _) => ArgType::Id("none"),
        ("minecraft:function", _) => ArgType::Function,
        ("minecraft:entity_anchor", _) => ArgType::Anchor,
        ("minecraft:int_range", _) => ArgType::IntRange,
        ("minecraft:float_range", _) => ArgType::FloatRange,
        ("minecraft:dimension", _) => ArgType::Dimension,
        ("minecraft:gamemode", _) => ArgType::GameMode,
        ("minecraft:uuid", _) => ArgType::Uuid,
        ("minecraft:dialog", _) => resource("minecraft:dialog"),
        ("minecraft:feature", _) => resource("minecraft:worldgen/feature"),
        ("minecraft:template_mirror", _) => ArgType::Enum(&["none", "front_back", "left_right"]),
        ("minecraft:template_rotation", _) => {
            ArgType::Enum(&["none", "clockwise_90", "180", "counterclockwise_90"])
        }
        ("minecraft:heightmap", _) => ArgType::Enum(&[
            "world_surface",
            "motion_blocking",
            "motion_blocking_no_leaves",
            "ocean_floor",
        ]),
        ("minecraft:swing_animation", _) => ArgType::Enum(&["none", "whack", "stab"]),
        (name, properties) => {
            return Err(sunrise_protocol::Error::new(format!(
                "command argument type {name} has no parser for {properties:?}"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use sunrise_core::{
        java_regex::{MAX_REPORTS, Pattern, Report},
        vanilla_bytes::Writer,
    };
    use sunrise_protocol::{
        buf::{Codec, Reader},
        packets::play::CommandNode,
    };

    fn decoded_type(id: i32, props: &[u8]) -> Result<ArgType, sunrise_protocol::Error> {
        argument_type(id, &ArgumentProperties::decode(id, props)?)
    }

    #[test]
    fn registry_properties_are_owned_and_use_the_vanilla_string_frame() {
        let id = ARGUMENT_TYPES
            .iter()
            .position(|&name| name == "minecraft:resource")
            .unwrap() as i32;
        let decode = |name: &str| {
            let mut props = Writer::new();
            props.string(name);
            let Ok(ArgType::Res(registry)) = decoded_type(id, &props.data) else {
                panic!("expected a resource argument");
            };
            registry
        };
        for i in 0..1025 {
            let name = format!("test:registry_{i}");
            assert_eq!(decode(&name).as_str(), name);
        }
        let mut long = format!(
            "test:registry/{}",
            "r".repeat(32767 - "test:registry/".len())
        );
        let first = decode(&long);
        let second = decode(&long);
        assert_eq!(first.as_str(), long);
        assert_eq!(second.as_str(), long);
        assert_ne!(first.as_ptr(), second.as_ptr(), "no shared global interner");
        long.push('r');
        let refused = |name: &str| {
            let mut props = Writer::new();
            props.string(name);
            decoded_type(id, &props.data).is_err()
        };
        assert!(refused(&long));
        // `Identifier.STREAM_CODEC` gives a bare path the default namespace.
        assert_eq!(decode("item").as_str(), "minecraft:item");
        assert_eq!(decode(":item").as_str(), "minecraft:item");

        for invalid in ["test:a:b", "te/st:item", "Test:item", "..:item", "test:é"] {
            assert!(refused(invalid), "{invalid:?}");
        }
    }

    fn literal(name: &str, children: Vec<i32>, executable: bool) -> CommandNode {
        CommandNode {
            kind: 1,
            executable,
            restricted: false,
            children,
            redirect: None,
            name: name.into(),
            parser: None,
            suggestions: None,
        }
    }

    fn argument(name: &str, parser: &str, props: Vec<u8>, executable: bool) -> CommandNode {
        let id = ARGUMENT_TYPES.iter().position(|p| *p == parser).unwrap() as i32;
        CommandNode {
            kind: 2,
            executable,
            restricted: false,
            children: Vec::new(),
            redirect: None,
            name: name.into(),
            parser: Some((id, ArgumentProperties::decode(id, &props).unwrap())),
            suggestions: Some(CustomSuggestion::AskServer),
        }
    }

    /// A tree with the root last (as vanilla's numbering need not put it
    /// first), a vanilla command and one the client does not know.
    fn packet() -> Commands {
        let mut range = Writer::new();
        range.u8(3);
        range.i32(1);
        range.i32(64);
        Commands {
            nodes: vec![
                literal("give", vec![2], false),
                literal("warp", vec![3], false),
                argument("targets", "minecraft:entity", vec![2], false),
                argument("count", "minecraft:integer", range.data, true),
                CommandNode {
                    kind: 0,
                    executable: false,
                    restricted: false,
                    children: vec![0, 1],
                    redirect: None,
                    name: String::new(),
                    parser: None,
                    suggestions: None,
                },
            ],
            root: 4,
        }
    }

    /// `stop` runs but is restricted, `say <message>` signs, `list` is plain.
    fn tree_for_checks() -> Dispatcher {
        let mut stop = literal("stop", Vec::new(), true);
        stop.restricted = true;
        let tree = Commands {
            nodes: vec![
                stop,
                literal("say", vec![2], false),
                argument("message", "minecraft:message", Vec::new(), true),
                literal("list", Vec::new(), true),
                CommandNode {
                    kind: 0,
                    executable: false,
                    restricted: false,
                    children: vec![0, 1, 3],
                    redirect: None,
                    name: String::new(),
                    parser: None,
                    suggestions: None,
                },
            ],
            root: 4,
        };
        from_packet(&tree, &Dispatcher::new())
    }

    #[test]
    fn is_valid_needs_a_whole_command_that_runs() {
        let tree = tree_for_checks();
        let reg = crate::Registries::default();
        assert!(tree.parse("list", &reg).is_valid());
        assert!(tree.parse("say hello", &reg).is_valid());
        // Unknown, stopping short of a command, and with something left over.
        assert!(!tree.parse("nosuchcommand", &reg).is_valid());
        assert!(!tree.parse("say", &reg).is_valid());
        assert!(!tree.parse("list extra", &reg).is_valid());
    }

    #[test]
    fn executor_keys_stay_with_authorized_nodes_in_their_dispatcher() {
        use crate::Registries;

        let mut server = Dispatcher::new();
        let warp = server.literal(0, "warp");
        let count = server.argument(warp, "count", ArgType::Integer { min: 1, max: 64 });
        let preview = server.literal(count, "preview");
        server.executes(warp, "native_mod_command");
        server.requires_execution(warp, 2);
        server.executes(count, "native_mod_command");
        server.requires_execution(count, 4);
        server.executes(preview, "preview");
        server.replace_executor_bindings([(warp, 7), (count, 8)].into());

        let mut registries = Registries {
            permission: 2,
            ..Default::default()
        };
        let parsed = server.parse("warp", &registries);
        let key = parsed.executable().unwrap().0.executor.unwrap();
        assert_eq!(key.slot(), 7, "omitting the optional count runs the prefix");
        assert!(server.owns_executor(key));

        let denied = server.parse("warp 7", &registries);
        assert!(denied.executable().is_err());
        assert_eq!(denied.context.executor, None);
        registries.permission = 4;
        let parsed = server.parse("warp 7", &registries);
        assert_eq!(parsed.executable().unwrap().0.executor.unwrap().slot(), 8);
        let parsed = server.parse("warp 7 preview", &registries);
        let (context, command) = parsed.executable().unwrap();
        assert_eq!(command, "preview");
        assert_eq!(context.executor, None, "the previous node's key is cleared");

        let mut display = packet();
        display.nodes[1].executable = true; // The authorized display of the optional prefix.
        let client = from_packet(&display, &server);
        for input in ["warp", "warp 7"] {
            let parsed = client.parse(input, &Registries::default());
            let (context, command) = parsed.executable().unwrap();
            assert_eq!(command, SERVER_COMMAND);
            assert_eq!(context.executor, None, "packets carry display data only");
        }
        assert!(!client.owns_executor(key));

        // A rebuild of the same grammar, with identical IDs, must still invalidate old keys.
        server.replace_executor_bindings([(warp, 7), (count, 8)].into());
        assert!(!server.owns_executor(key));
        let parsed = server.parse("warp", &registries);
        let new_key = parsed.executable().unwrap().0.executor.unwrap();
        assert_eq!(new_key.slot(), 7);
        assert!(server.owns_executor(new_key));
    }

    #[test]
    fn without_restricted_drops_only_restricted_nodes() {
        let tree = tree_for_checks();
        let reg = crate::Registries::default();
        assert!(tree.parse("stop", &reg).is_valid());
        let restricted = tree.without_restricted();
        assert!(!restricted.parse("stop", &reg).is_valid());
        assert!(restricted.parse("list", &reg).is_valid());
        assert!(restricted.parse("say hello", &reg).is_valid());
    }

    #[test]
    fn argument_nodes_round_trip() {
        let p = packet();
        let mut w = Writer::new();
        Commands::write(&p, &mut w);
        let back = Commands::read(&mut Reader::new(&w.data)).unwrap();
        assert_eq!(back, p);
    }

    /// What a client signs (SignableCommand.of over the server's tree): the
    /// message arguments of vanilla's /msg and of a command the client does
    /// not know, and nothing for a command without one.
    #[test]
    fn signable_arguments_of_a_server_tree() {
        let mut shout = argument("text", "minecraft:message", vec![], true);
        shout.suggestions = None;
        let mut targets = argument("targets", "minecraft:entity", vec![0], false);
        targets.children = vec![2];
        let packet = Commands {
            nodes: vec![
                literal("msg", vec![1], false),
                targets,
                argument("message", "minecraft:message", vec![], true),
                literal("shout", vec![4], false),
                shout,
                literal("spawn", vec![], true),
                CommandNode {
                    kind: 0,
                    executable: false,
                    restricted: false,
                    children: vec![0, 3, 5],
                    redirect: None,
                    name: String::new(),
                    parser: None,
                    suggestions: None,
                },
            ],
            root: 6,
        };
        let d = from_packet(&packet, super::super::vanilla::dispatcher());
        let reg = crate::Registries::default();
        let signable = |command: &str| d.parse(command, &reg).signable_arguments(&d);
        assert_eq!(
            signable("msg Steve hi there @a"),
            vec![("message".to_owned(), "hi there @a".to_owned())]
        );
        assert_eq!(
            signable("shout hello"),
            vec![("text".to_owned(), "hello".to_owned())]
        );
        assert!(signable("spawn").is_empty());
        assert!(signable("unknown words").is_empty());

        // A server that hides a signable root (`player_commands_sent`) leaves the client
        // nothing to sign it by, as NeoForge's `ClientPacketListener.sendCommand` does with its
        // own tree: the command is sent unsigned, and the server's secure-chat policy decides.
        let mut hidden = packet;
        hidden.nodes[6].children = vec![3, 5];
        let d = from_packet(&hidden, super::super::vanilla::dispatcher());
        assert!(
            d.parse("msg Steve hi there", &reg)
                .signable_arguments(&d)
                .is_empty()
        );
        assert_eq!(
            d.parse("shout hello", &reg).signable_arguments(&d),
            vec![("text".to_owned(), "hello".to_owned())]
        );
    }

    /// A server's `brigadier:long` node parses as Brigadier's long on the client, not as a
    /// double over the same bounds: a fraction is refused, and so is a value past a bound, with
    /// `argument.long.low` / `big`, as the server will refuse it.
    #[test]
    fn a_servers_long_argument_is_a_long_on_the_client() {
        let mut bounds = Writer::new();
        bounds.u8(3);
        bounds.i64(-5);
        bounds.i64(9_000_000_000);
        let packet = Commands {
            nodes: vec![
                literal("bank", vec![2], false),
                CommandNode {
                    kind: 0,
                    executable: false,
                    restricted: false,
                    children: vec![0],
                    redirect: None,
                    name: String::new(),
                    parser: None,
                    suggestions: None,
                },
                argument("total", "minecraft:long", bounds.data, true),
            ],
            root: 1,
        };
        let d = from_packet(&packet, &Dispatcher::new());
        let reg = crate::Registries::default();
        let parsed = d.parse("bank 9000000000", &reg);
        let (context, _) = parsed.executable().unwrap();
        assert_eq!(context.get("total"), Some(&crate::Arg::Long(9_000_000_000)));
        for (input, key, args) in [
            ("bank 1.5", "parsing.long.invalid", vec!["1.5".to_owned()]),
            (
                "bank 9000000001",
                "argument.long.big",
                vec!["9000000000".to_owned(), "9000000001".to_owned()],
            ),
            (
                "bank -6",
                "argument.long.low",
                vec!["-5".to_owned(), "-6".to_owned()],
            ),
        ] {
            let error = d.parse(input, &reg).executable().unwrap_err();
            let args: Vec<&dyn std::fmt::Display> =
                args.iter().map(|a| a as &dyn std::fmt::Display).collect();
            assert_eq!(error.message, crate::Text::tr(key, &args), "{input}");
        }
    }

    #[test]
    fn server_tree_becomes_a_dispatcher() {
        let local = super::super::vanilla::dispatcher();
        let d = from_packet(&packet(), local);
        assert!(matches!(d.nodes[0].kind, NodeKind::Root));
        let warp = d.find("warp").expect("warp");
        let count = d.nodes[warp].children[0];
        match &d.nodes[count].kind {
            NodeKind::Argument {
                ty: ArgType::Integer { min, max },
                ..
            } => assert_eq!((*min, *max), (1, 64)),
            other => panic!("count is {other:?}"),
        }
        assert_eq!(d.nodes[count].command, Some(SERVER_COMMAND));
        // `give <targets>` is vanilla's: it keeps the client's type.
        let give = d.find("give").expect("give");
        let targets = d.nodes[give].children[0];
        assert!(matches!(
            d.nodes[targets].kind,
            NodeKind::Argument {
                ty: ArgType::Entity {
                    single: false,
                    players: true
                },
                ..
            }
        ));
    }

    #[test]
    fn every_argument_type_decodes() {
        for (id, name) in ARGUMENT_TYPES.iter().enumerate() {
            let mut w = Writer::new();
            match *name {
                "minecraft:integer" => {
                    w.u8(3);
                    w.i32(-4);
                    w.i32(17);
                }
                "minecraft:long" => {
                    w.u8(3);
                    w.i64(-4);
                    w.i64(17);
                }
                "minecraft:float" => {
                    w.u8(3);
                    w.f32(-4.0);
                    w.f32(17.0);
                }
                "minecraft:double" => {
                    w.u8(3);
                    w.f64(-4.0);
                    w.f64(17.0);
                }
                "minecraft:time" => {
                    w.u8(3);
                    w.i32(0);
                    w.i32(20);
                }
                "minecraft:vec2" | "minecraft:vec3" => w.bool(true),
                "minecraft:context_float_provider"
                | "minecraft:context_int_provider"
                | "minecraft:loot_modifier"
                | "minecraft:loot_predicate"
                | "minecraft:loot_table"
                | "minecraft:slot_source" => w.varint(0),
                "minecraft:pattern" => {
                    w.string(".*");
                    w.bool(false);
                }
                "minecraft:entity" => w.u8(3),
                "minecraft:score_holder" => w.bool(true),
                "minecraft:resource"
                | "minecraft:resource_or_tag"
                | "minecraft:resource_selector" => {
                    w.string("minecraft:item");
                }
                _ => {}
            }
            let mut r = Reader::new(&w.data);
            ArgumentProperties::read(&mut r, id as i32).unwrap();
            assert_eq!(r.remaining(), 0, "{name}");
            decoded_type(id as i32, &w.data).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn pattern_argument_round_trips_and_validates_regex() {
        let id = ARGUMENT_TYPES
            .iter()
            .position(|&name| name == "minecraft:pattern")
            .unwrap() as i32;

        // Valid pattern with custom error message.
        let mut props = Writer::new();
        props.string("[a-z]+");
        props.bool(true);
        props.nbt(&sunrise_core::nbt::Tag::String("lowercase only".into()));
        let ty = decoded_type(id, &props.data).unwrap();
        let ArgType::Pattern {
            ref pattern,
            ref error_message,
        } = ty
        else {
            panic!("expected ArgType::Pattern, got {ty:?}");
        };
        assert_eq!(pattern.as_str(), "[a-z]+");
        assert_eq!(
            error_message.as_ref().map(|t| t.plain()),
            Some("lowercase only".to_owned())
        );

        // Parse matching prefix and reject non-matching input with custom message.
        let reg = crate::Registries::default();
        let mut ok_reader = crate::Reader::new("hello world");
        let parsed = ty.parse(&mut ok_reader, &reg).unwrap();
        assert!(matches!(parsed, crate::Arg::Str(ref s) if s == "hello"));
        assert_eq!(ok_reader.cursor, 5);

        let mut bad_reader = crate::Reader::new("123");
        let err = ty.parse(&mut bad_reader, &reg).unwrap_err();
        assert_eq!(err.message.plain(), "lowercase only");
        assert_eq!(bad_reader.cursor, 0);

        // `Matcher.lookingAt`: a match further on does not count.
        let mut later = crate::Reader::new("12 abc");
        assert!(ty.parse(&mut later, &reg).is_err());
        assert_eq!(later.cursor, 0);

        // Default error message uses argument.pattern.not_matched.
        let default_ty = ArgType::Pattern {
            pattern: Pattern::new("[0-9]+").unwrap(),
            error_message: None,
        };
        let mut bad_default = crate::Reader::new("abc");
        let default_err = default_ty.parse(&mut bad_default, &reg).unwrap_err();
        assert_eq!(
            default_err.message.translation_key(),
            Some("argument.pattern.not_matched")
        );

        // A malformed regex is rejected when the packet is decoded.
        let mut malformed = Writer::new();
        malformed.string("[unclosed");
        malformed.bool(false);
        assert!(ArgumentProperties::decode(id, &malformed.data).is_err());
    }

    /// Java's own constructs decode; one without support here fails to parse instead of dropping the packet.
    #[test]
    fn patterns_only_java_accepts_decode_and_parse() {
        let id = ARGUMENT_TYPES
            .iter()
            .position(|&name| name == "minecraft:pattern")
            .unwrap() as i32;
        let parse = |pattern: &str, input: &str| {
            let mut props = Writer::new();
            props.string(pattern);
            props.bool(false);
            let ty = decoded_type(id, &props.data).unwrap();
            let mut reader = crate::Reader::new(input);
            reader.cursor = 4;
            let parsed = ty.parse(&mut reader, &crate::Registries::default());
            parsed.is_ok().then_some(reader.cursor)
        };
        assert_eq!(parse(r"(?!no)(\w)\w*\1", "cmd abca x"), Some(8));
        assert_eq!(parse(r"(?!no)(\w)\w*\1", "cmd non"), None);
        assert_eq!(parse(r"\d+", "cmd 1\u{662}"), Some(5));
        assert_eq!(parse(r"(?U)\d+", "cmd 1\u{662}"), Some(7));
        assert_eq!(parse(r"\X", "cmd a"), None);
        assert_eq!(parse("(?:a{2147483647}){2147483647}", "cmd aaa"), None);
        assert_eq!(
            parse(r"(a*)*\1b", &format!("cmd {}", "a".repeat(200))),
            None
        );
    }

    /// The patterns of one tree share a log, and those of the next tree get their own.
    #[test]
    fn failing_patterns_are_logged_per_tree() {
        let mut props = Writer::new();
        props.string(r"\X");
        props.bool(false);
        let mut root = literal("", (1..=20).collect(), false);
        root.kind = 0;
        let mut nodes = vec![root];
        for i in 1..=20 {
            let data = props.data.clone();
            nodes.push(argument(&format!("p{i}"), "minecraft:pattern", data, true));
        }
        let packet = Commands { nodes, root: 0 };
        let mut w = Writer::new();
        Commands::write(&packet, &mut w);
        for _ in 0..2 {
            let received = Commands::read(&mut Reader::new(&w.data)).unwrap();
            let tree = from_packet(&received, &Dispatcher::new());
            let whole = tree.nodes.iter().filter(|node| match &node.kind {
                NodeKind::Argument {
                    ty: ArgType::Pattern { pattern, .. },
                    ..
                } => pattern.report() == Some(Report::Pattern),
                _ => false,
            });
            assert_eq!(whole.count(), MAX_REPORTS as usize);
        }
    }

    /// The whole component a pattern's error carries, and none that is not a component.
    #[test]
    fn a_patterns_error_message_is_a_checked_component() {
        let id = ARGUMENT_TYPES
            .iter()
            .position(|&name| name == "minecraft:pattern")
            .unwrap() as i32;
        let tree = |message: &sunrise_core::nbt::Tag| {
            let mut props = Writer::new();
            props.string("[0-9]+");
            props.bool(true);
            props.nbt(message);
            let mut node = argument("code", "minecraft:pattern", props.data, true);
            node.suggestions = None;
            Commands {
                nodes: vec![
                    CommandNode {
                        kind: 0,
                        executable: false,
                        restricted: false,
                        children: vec![1],
                        redirect: None,
                        name: String::new(),
                        parser: None,
                        suggestions: None,
                    },
                    node,
                ],
                root: 0,
            }
        };
        let text = |s: &str| sunrise_core::nbt::Tag::String(s.into());
        let read = |tree: &Commands| {
            let mut w = Writer::new();
            Commands::write(tree, &mut w);
            Commands::read(&mut Reader::new(&w.data))
        };
        let styled = tree(&sunrise_core::nbt::Tag::compound([
            ("translate", text("test.digits")),
            ("color", text("red")),
        ]));
        let received = read(&styled).unwrap();
        assert_eq!(received, styled);
        let (_, props) = received.nodes[1].parser.as_ref().unwrap();
        let ty = argument_type(id, props).unwrap();
        let error = ty
            .parse(&mut crate::Reader::new("x"), &crate::Registries::default())
            .unwrap_err();
        assert_eq!(error.message.translation_key(), Some("test.digits"));
        assert_eq!(error.message.component()["color"], "red");

        assert!(read(&tree(&sunrise_core::nbt::Tag::Int(5))).is_err());
    }

    #[test]
    fn unknown_parsers_and_truncated_properties_are_refused() {
        let position = |name: &str| ARGUMENT_TYPES.iter().position(|p| *p == name).unwrap() as i32;
        for id in [-1, ARGUMENT_TYPES.len() as i32] {
            assert!(decoded_type(id, &[]).is_err(), "{id}");
        }
        for (name, props) in [
            ("minecraft:time", vec![2, 0, 0]),
            ("minecraft:entity", vec![]),
            ("minecraft:loot_table", vec![32]),
        ] {
            assert!(decoded_type(position(name), &props).is_err(), "{name}");
        }
    }
}
