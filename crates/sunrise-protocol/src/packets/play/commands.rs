//! The command tree (`ClientboundCommandsPacket`) and server-supplied suggestions.
use crate::{
    Result,
    buf::{Codec, Ident, List, Opt, Reader, Str, TrustedComponent, TrustedNbt, VarInt},
    packet,
};
use std::sync::Arc;
use sunrise_core::{java_regex::Pattern, nbt::Tag, vanilla_bytes::Writer};

mod custom_suggestion;
pub use custom_suggestion::CustomSuggestion;

packet!(
    /// One `ClientboundCommandSuggestionsPacket.Entry`: suggestion text and optional tooltip.
    CommandSuggestion { text: String => Str, tooltip: Option<Tag> => Opt<TrustedComponent> }
);
packet!(
    /// `ClientboundCommandSuggestionsPacket.STREAM_CODEC`.
    CommandSuggestions {
        id: i32 => VarInt,
        start: i32 => VarInt,
        length: i32 => VarInt,
        suggestions: Vec<CommandSuggestion> => List<CommandSuggestion>,
    }
);

/// One entry of ClientboundCommandsPacket: a literal or an argument node.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandNode {
    /// 0 root, 1 literal, 2 argument.
    pub kind: u8,
    pub executable: bool,
    pub restricted: bool,
    pub children: Vec<i32>,
    pub redirect: Option<i32>,
    pub name: String,
    /// Argument parser registry id and its properties.
    pub parser: Option<(i32, ArgumentProperties)>,
    /// The argument's own suggestion provider, in place of its parser's suggestions.
    pub suggestions: Option<CustomSuggestion>,
}
/// 26.4's command argument registry in protocol ID order, generated from the
/// prepared vanilla registry report by `tools/generate_command_argument_types.py`.
pub static ARGUMENT_TYPES: std::sync::LazyLock<Vec<&'static str>> =
    std::sync::LazyLock::new(|| {
        include_str!("../../../data/command_argument_types.txt")
            .lines()
            .collect()
    });
/// The properties of an argument parser (`ArgumentTypeInfo.Template`) as
/// one of the 26.4 parsers decoded from the network.
#[derive(Clone, Debug, PartialEq)]
pub enum ArgumentProperties {
    None,
    Integer {
        min: Option<i32>,
        max: Option<i32>,
    },
    Long {
        min: Option<i64>,
        max: Option<i64>,
    },
    Float {
        min: Option<f32>,
        max: Option<f32>,
    },
    Double {
        min: Option<f64>,
        max: Option<f64>,
    },
    Entity {
        single: bool,
        players_only: bool,
    },
    Vec2 {
        center: bool,
    },
    Vec3 {
        center: bool,
    },
    ScoreHolder {
        multiple: bool,
    },
    Time {
        min: Option<i32>,
        max: Option<i32>,
    },
    /// A command parser property containing a synchronized context-key-set ID.
    ContextKeySet(i32),
    /// The resource arguments' registry.
    Registry(String),
    /// Vanilla 26.4 `PatternStringArgument` (`minecraft:pattern`).
    Pattern {
        pattern: Pattern,
        error_message: Option<Arc<Tag>>,
    },
}

/// The size of 26.4's fixed `minecraft:context_key_set` registry.
const CONTEXT_KEY_SETS: i32 = 32;

impl ArgumentProperties {
    /// ArgumentTypeInfo.deserializeFromNetwork for parser `id`.
    pub fn read(r: &mut Reader, id: i32) -> Result<Self> {
        let name = usize::try_from(id)
            .ok()
            .and_then(|i| ARGUMENT_TYPES.get(i))
            .ok_or_else(|| crate::Error::new(format!("unknown argument type {id}")))?;
        let flagged = |r: &mut Reader| -> Result<(bool, bool)> {
            let f = r.u8()?;
            Ok((f & 1 != 0, f & 2 != 0))
        };
        Ok(match *name {
            "minecraft:integer" => {
                let (min, max) = flagged(r)?;
                let min = if min { Some(r.i32()?) } else { None };
                let max = if max { Some(r.i32()?) } else { None };
                Self::Integer { min, max }
            }
            "minecraft:long" => {
                let (min, max) = flagged(r)?;
                let min = if min { Some(r.i64()?) } else { None };
                let max = if max { Some(r.i64()?) } else { None };
                Self::Long { min, max }
            }
            "minecraft:float" => {
                let (min, max) = flagged(r)?;
                let min = if min { Some(r.f32()?) } else { None };
                let max = if max { Some(r.f32()?) } else { None };
                Self::Float { min, max }
            }
            "minecraft:double" => {
                let (min, max) = flagged(r)?;
                let min = if min { Some(r.f64()?) } else { None };
                let max = if max { Some(r.f64()?) } else { None };
                Self::Double { min, max }
            }
            "minecraft:entity" => {
                let f = r.u8()?;
                Self::Entity {
                    single: f & 1 != 0,
                    players_only: f & 2 != 0,
                }
            }
            "minecraft:score_holder" => Self::ScoreHolder {
                multiple: r.bool()?,
            },
            "minecraft:vec2" => Self::Vec2 { center: r.bool()? },
            "minecraft:vec3" => Self::Vec3 { center: r.bool()? },
            "minecraft:time" => {
                let flags = r.u8()?;
                let min = (flags & 1 != 0).then(|| r.i32()).transpose()?;
                let max = (flags & 2 != 0).then(|| r.i32()).transpose()?;
                Self::Time { min, max }
            }
            "minecraft:resource" | "minecraft:resource_or_tag" | "minecraft:resource_selector" => {
                Self::Registry(Ident::read(r)?)
            }
            "minecraft:context_float_provider"
            | "minecraft:context_int_provider"
            | "minecraft:loot_modifier"
            | "minecraft:loot_predicate"
            | "minecraft:loot_table"
            | "minecraft:slot_source" => {
                let id = r.varint()?;
                if !(0..CONTEXT_KEY_SETS).contains(&id) {
                    return Err(crate::Error::new(format!(
                        "unknown context key set id {id}"
                    )));
                }
                Self::ContextKeySet(id)
            }
            "minecraft:pattern" => {
                let pattern = r.string(32767)?;
                let pattern = Pattern::new(&pattern).map_err(|err| {
                    crate::Error::new(format!("Invalid regex pattern '{pattern}': {err}"))
                })?;
                let error_message = <Opt<TrustedNbt> as Codec<Option<Tag>>>::read(r)?.map(Arc::new);
                Self::Pattern {
                    pattern,
                    error_message,
                }
            }
            "minecraft:angle"
            | "minecraft:block_pos"
            | "minecraft:block_predicate"
            | "minecraft:block_state"
            | "minecraft:bool"
            | "minecraft:column_pos"
            | "minecraft:component"
            | "minecraft:dialog"
            | "minecraft:dimension"
            | "minecraft:entity_anchor"
            | "minecraft:feature"
            | "minecraft:float_range"
            | "minecraft:function"
            | "minecraft:game_profile"
            | "minecraft:gamemode"
            | "minecraft:greedy_string"
            | "minecraft:heightmap"
            | "minecraft:hex_color"
            | "minecraft:int_range"
            | "minecraft:item_predicate"
            | "minecraft:item_slot"
            | "minecraft:item_slots"
            | "minecraft:item_stack"
            | "minecraft:message"
            | "minecraft:nbt_compound_tag"
            | "minecraft:nbt_path"
            | "minecraft:nbt_tag"
            | "minecraft:objective"
            | "minecraft:objective_criteria"
            | "minecraft:operation"
            | "minecraft:particle"
            | "minecraft:quoted_string"
            | "minecraft:resource_location"
            | "minecraft:rotation"
            | "minecraft:scoreboard_slot"
            | "minecraft:style"
            | "minecraft:swing_animation"
            | "minecraft:swizzle"
            | "minecraft:team"
            | "minecraft:team_color"
            | "minecraft:template_mirror"
            | "minecraft:template_rotation"
            | "minecraft:uuid"
            | "minecraft:word" => Self::None,
            _ => {
                return Err(crate::Error::new(format!(
                    "unsupported command argument type {name}"
                )));
            }
        })
    }
    /// The properties of parser `id` in `bytes`.
    pub fn decode(id: i32, bytes: &[u8]) -> Result<Self> {
        Self::read(&mut Reader::new(bytes), id)
    }
    /// The bytes [`Self::write`] puts on the wire.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        self.write(&mut w);
        w.data
    }
    /// The property bytes after the parser's registry id.
    pub fn write(&self, w: &mut Writer) {
        /// `MinMaxBounds.Bounds.createStreamCodec`: presence flags, then the bounds.
        fn bounds<T: Copy>(
            w: &mut Writer,
            min: Option<T>,
            max: Option<T>,
            put: impl Fn(&mut Writer, T),
        ) {
            w.u8(u8::from(min.is_some()) | u8::from(max.is_some()) << 1);
            for bound in [min, max].into_iter().flatten() {
                put(w, bound);
            }
        }
        match self {
            Self::None => {}
            Self::Integer { min, max } | Self::Time { min, max } => {
                bounds(w, *min, *max, |w, v| w.i32(v));
            }
            Self::Long { min, max } => bounds(w, *min, *max, |w, v| w.i64(v)),
            Self::Float { min, max } => bounds(w, *min, *max, |w, v| w.f32(v)),
            Self::Double { min, max } => bounds(w, *min, *max, |w, v| w.f64(v)),
            Self::Entity {
                single,
                players_only,
            } => w.u8(u8::from(*single) | u8::from(*players_only) << 1),
            Self::Vec2 { center } | Self::Vec3 { center } => w.bool(*center),
            Self::ScoreHolder { multiple } => w.bool(*multiple),
            Self::ContextKeySet(id) => w.varint(*id),
            Self::Registry(name) => w.string(name),
            Self::Pattern {
                pattern,
                error_message,
            } => {
                w.string(pattern.as_str());
                w.bool(error_message.is_some());
                if let Some(message) = error_message {
                    <TrustedNbt as Codec<Tag>>::write(message, w);
                }
            }
        }
    }
}

/// Reads an argument node's parser properties, checking the component a pattern may carry.
fn read_argument_properties(r: &mut Reader, id: i32) -> Result<ArgumentProperties> {
    let properties = ArgumentProperties::read(r, id)?;
    if let ArgumentProperties::Pattern {
        error_message: Some(message),
        ..
    } = &properties
    {
        TrustedComponent::validate_tag(message, r)?;
    }
    Ok(properties)
}

/// Whether following `edges` from any node never comes back to it. An index
/// outside the nodes leads nowhere (the dispatcher drops it).
fn acyclic(nodes: &[CommandNode], edges: impl Fn(&CommandNode) -> &[i32]) -> bool {
    const NEW: u8 = 0;
    const ON_PATH: u8 = 1;
    const DONE: u8 = 2;
    let mut state = vec![NEW; nodes.len()];
    // Depth first without recursion: a node and how many of its edges are followed.
    let mut path: Vec<(usize, usize)> = Vec::new();
    for start in 0..nodes.len() {
        if state[start] != NEW {
            continue;
        }
        state[start] = ON_PATH;
        path.push((start, 0));
        while let Some(&(node, followed)) = path.last() {
            let Some(&edge) = edges(&nodes[node]).get(followed) else {
                state[node] = DONE;
                path.pop();
                continue;
            };
            if let Some(top) = path.last_mut() {
                top.1 += 1;
            }
            let Some(next) = usize::try_from(edge).ok().filter(|&e| e < nodes.len()) else {
                continue;
            };
            match state[next] {
                ON_PATH => return false,
                NEW => {
                    state[next] = ON_PATH;
                    path.push((next, 0));
                }
                _ => {}
            }
        }
    }
    true
}

/// The command tree: nodes and the index of the root.
#[derive(Clone, Debug, PartialEq)]
pub struct Commands {
    pub nodes: Vec<CommandNode>,
    pub root: i32,
}
impl Codec<Commands> for Commands {
    fn read(r: &mut Reader) -> Result<Self> {
        let n = r.count(r.remaining())?;
        let mut nodes = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            let flags = r.u8()?;
            let count = r.count(r.remaining())?;
            let children = (0..count).map(|_| r.varint()).collect::<Result<_>>()?;
            let redirect = if flags & 8 != 0 {
                Some(r.varint()?)
            } else {
                None
            };
            // Any type but literal and argument reads as a root (`ClientboundCommandsPacket.read`).
            let kind = match flags & 3 {
                kind @ (1 | 2) => kind,
                _ => 0,
            };
            let (mut name, mut parser, mut suggestions) = (String::new(), None, None);
            if kind >= 1 {
                name = r.string(32767)?;
            }
            if kind == 2 {
                let id = r.varint()?;
                parser = Some((id, read_argument_properties(r, id)?));
                if flags & 16 != 0 {
                    suggestions = Some(CustomSuggestion::read(r)?);
                }
            }
            nodes.push(CommandNode {
                kind,
                executable: flags & 4 != 0,
                restricted: flags & 32 != 0,
                children,
                redirect,
                name,
                parser,
                suggestions,
            });
        }
        // ClientboundCommandsPacket.validateEntries: every node's redirect builds
        // first (canBuild), then its children (canResolve). A cycle in either never
        // does, and walking it would recurse without end.
        if !acyclic(&nodes, |n| n.redirect.as_slice()) || !acyclic(&nodes, |n| &n.children) {
            return Err(crate::Error::new("Server sent an impossible command tree"));
        }
        // The root index must name a root node of the tree; a missing, out-of-range or
        // non-root entry is an impossible tree, never index 0 in its place.
        let root = r.varint()?;
        let names_root = usize::try_from(root)
            .ok()
            .and_then(|root| nodes.get(root))
            .is_some_and(|node| node.kind == 0);
        if !names_root {
            return Err(crate::Error::new("Server sent an impossible command tree"));
        }
        Ok(Self { nodes, root })
    }
    fn write(v: &Self, w: &mut Writer) {
        w.varint(v.nodes.len() as i32);
        for n in &v.nodes {
            let mut flags = n.kind & 3;
            if n.executable {
                flags |= 4;
            }
            if n.redirect.is_some() {
                flags |= 8;
            }
            if n.kind == 2 && n.suggestions.is_some() {
                flags |= 16;
            }
            if n.restricted {
                flags |= 32;
            }
            w.u8(flags);
            w.varint(n.children.len() as i32);
            n.children.iter().for_each(|c| w.varint(*c));
            if let Some(r) = n.redirect {
                w.varint(r);
            }
            if n.kind >= 1 {
                w.string(&n.name);
            }
            if n.kind == 2 {
                let (id, props) = n
                    .parser
                    .as_ref()
                    .expect("a command argument node must have a parser");
                w.varint(*id);
                props.write(w);
                if let Some(suggestion) = &n.suggestions {
                    CustomSuggestion::write(suggestion, w);
                }
            }
        }
        w.varint(v.root);
    }
}

// Generated retained-allocation traversals; regenerate with protocol-retained-gen.
impl crate::retained::OwnedHeap for CommandNode {
    fn owned_heap_bytes(&self) -> usize {
        let Self {
            kind,
            executable,
            restricted,
            children,
            redirect,
            name,
            parser,
            suggestions,
        } = self;
        0usize
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(kind))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(executable))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(restricted))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(children))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(redirect))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(name))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(parser))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(suggestions))
    }
}
impl crate::retained::OwnedHeap for ArgumentProperties {
    fn owned_heap_bytes(&self) -> usize {
        match self {
            Self::None => 0usize,
            Self::Integer { min, max } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(min))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(max)),
            Self::Long { min, max } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(min))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(max)),
            Self::Float { min, max } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(min))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(max)),
            Self::Double { min, max } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(min))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(max)),
            Self::Entity {
                single,
                players_only,
            } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(single))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(players_only)),
            Self::Vec2 { center } => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(center))
            }
            Self::Vec3 { center } => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(center))
            }
            Self::ScoreHolder { multiple } => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(multiple))
            }
            Self::Time { min, max } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(min))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(max)),
            Self::ContextKeySet(field_0) => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(field_0))
            }
            Self::Registry(field_0) => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(field_0))
            }
            Self::Pattern {
                pattern,
                error_message,
            } => 0usize
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(pattern))
                .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(error_message)),
        }
    }
}
impl crate::retained::OwnedHeap for Commands {
    fn owned_heap_bytes(&self) -> usize {
        let Self { nodes, root } = self;
        0usize
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(nodes))
            .saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(root))
    }
}
// End generated retained traversals.
