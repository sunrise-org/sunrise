//! Owned data for client play-packet submission; protocol decoding stays in the game.

use crate::Identifier;

/// A serverbound play packet encoded in the connected game's vanilla protocol.
///
/// The game resolves the type name and validates its body once at submission. The packet
/// reserves outgoing credit and can publish only after the current root transaction
/// commits and any covering packet holds release it. A phase change or disconnect
/// before publication cancels it. Registered and engine-reserved custom payload
/// channels require their payload/service API instead.
/// This is not a connection or protocol implementation; submission applies no local effects.
/// Typed play packets are built from a [`PlayPacketRequest`](crate::PlayPacketRequest) by
/// [`NetworkClientHost::build_play_packet`](crate::prelude::NetworkClientHost::build_play_packet).
/// A `container_click`, whose carried stacks the game hashes, is built by
/// [`NetworkClientHost::container_click`](crate::prelude::NetworkClientHost::container_click).
/// Signed chat, signed commands and chat sessions have no typed builders:
/// ```compile_fail
/// mod_vocab::ServerboundPlayPacket::chat("hello");
/// ```
/// ```compile_fail
/// mod_vocab::ServerboundPlayPacket::chat_command_signed("help");
/// ```
/// ```compile_fail
/// mod_vocab::ServerboundPlayPacket::chat_session_update();
/// ```
// no wire: the local submission envelope carries an already-encoded vanilla body.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ServerboundPlayPacket {
    /// Packet type, for example `minecraft:pong` or `minecraft:custom_payload`.
    pub id: Identifier,
    /// Vanilla packet body, without the packet id, length prefix or compression framing.
    pub body: Vec<u8>,
}

impl ServerboundPlayPacket {
    /// Construct a packet envelope; the game validates the body when it is submitted.
    pub fn new(id: Identifier, body: Vec<u8>) -> Self {
        Self { id, body }
    }
}

/// Presentation-only clientbound play packet envelope for PlayerRef::send_packets, type name plus vanilla body; nothing applied on server.
// no wire: the local submission envelope carries an already-encoded vanilla body.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ClientboundPlayPacket {
    /// Packet type, for example `minecraft:level_particles` or `minecraft:custom_payload`.
    pub id: Identifier,
    /// Vanilla packet body, without the packet id, length prefix or compression framing.
    pub body: Vec<u8>,
}

impl ClientboundPlayPacket {
    /// Construct a packet envelope; the game validates the body when the list is sent.
    pub fn new(id: Identifier, body: Vec<u8>) -> Self {
        Self { id, body }
    }
}

/// Only these packets may be emitted; no connection lifecycle or state-sync packet listed.
pub const CLIENTBOUND_PRESENTATION_PACKETS: &[&str] = &[
    "animate",
    "block_destruction",
    "boss_event",
    "clear_titles",
    "custom_payload",
    "damage_event",
    "entity_event",
    "game_event",
    "hurt_animation",
    "level_event",
    "level_particles",
    "player_combat_end",
    "player_combat_enter",
    "player_combat_kill",
    "post_effects",
    "set_action_bar_text",
    "set_subtitle_text",
    "set_title_text",
    "set_titles_animation",
    "sound",
    "sound_entity",
    "stop_sound",
    "swing_animation",
    "system_chat",
    "tab_list",
];

/// Why a list of clientbound play packets was not sent. The whole list is checked before the first packet goes out, so any refusal sends nothing.
// no wire: returned locally by the player packet service.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendPacketsError {
    /// Called on a client; packets are sent from the server.
    Client,
    /// The host has no game; distinct from wrong side.
    NoBackend,
    /// The handle no longer names a listed player.
    Stale,
    /// The player has no connection to send on, as a fake player does not.
    NoConnection,
    /// No clientbound play packet has this type name.
    UnknownPacket {
        /// Index of the refused packet in the list.
        index: usize,
        /// The submitted type name.
        id: Identifier,
    },
    /// The body does not decode as the named packet, or re-encoding differs from the submitted body.
    InvalidBody {
        /// Index of the refused packet in the list.
        index: usize,
    },
    /// The packet type is not a presentation packet and may not be emitted.
    NotPresentation {
        /// Index of the refused packet in the list.
        index: usize,
        /// The submitted type name.
        id: Identifier,
    },
    /// A custom payload on a reserved, registered or engine-owned channel.
    ProtectedPayload {
        /// Index of the refused packet in the list.
        index: usize,
        /// The protected custom-payload channel.
        channel: crate::PayloadId,
    },
    /// The list exceeds 4096 packets bundled or not. Checked before any validation.
    ListTooLong {
        /// How many packets the list carried.
        len: usize,
    },
    /// No outgoing resource credit remains; nothing was queued.
    Backpressure,
    /// A packet exceeds this connection's framing bound.
    FrameTooLarge {
        /// Index of the refused packet in the list.
        index: usize,
        /// Packet bytes at the refused framing stage.
        size: u64,
        /// Maximum bytes accepted at that stage.
        limit: u64,
    },
}

impl crate::NoBackend for SendPacketsError {
    fn no_backend() -> Self {
        Self::NoBackend
    }
    fn wrong_side() -> Self {
        Self::Client
    }
}

/// Why the client could not submit a play packet.
// no wire: returned locally by the client packet service.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendPacketError {
    /// There is no server connection.
    NotConnected,
    /// The player has not joined, or the connection is reconfiguring.
    NotInPlay,
    /// The channel belongs to a registered payload or an engine service. Use its
    /// payload/service API rather than bypassing negotiation through raw packets.
    ProtectedPayload {
        /// The protected custom-payload channel.
        id: crate::PayloadId,
    },
    /// No outgoing resource credit remains; nothing was queued.
    Backpressure,
    /// The encoded or uncompressed packet exceeds this physical connection's framing bound.
    FrameTooLarge {
        /// Packet bytes at the refused framing stage.
        size: u64,
        /// Maximum bytes accepted at that stage.
        limit: u64,
    },
    /// The physical encoder could not prepare the packet.
    EncodeFailed {
        /// The encoder's diagnostic.
        message: String,
    },
    /// This protocol has no serverbound packet with the given type name.
    UnknownPacket {
        /// The submitted type name.
        id: Identifier,
    },
    /// The body does not decode completely as the named play packet.
    InvalidBody,
    /// A custom payload exceeds vanilla's size limit.
    PayloadTooLarge {
        /// Number of payload bytes, excluding the channel name.
        size: u64,
        /// Maximum number of payload bytes vanilla accepts.
        limit: u64,
    },
}

/// Opaque identity of a mod's packet hold for one physical play incarnation.
// no wire: only the issuing connection's local hold table resolves this ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
// exhaustive: the private field prevents mods constructing or destructuring the id
pub struct HoldId(pub(crate) u64);
impl HoldId {
    /// Construct an identity for the game implementation.
    // hidden: game-side identity construction
    #[doc(hidden)]
    pub fn new(value: u64) -> Self {
        Self(value)
    }
}

/// Why a hold operation was refused.
// no wire: returned locally by packet-hold operations.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HoldError {
    /// The Host call is unavailable, or no joined physical play connection is available to start a hold.
    NoWorld,
    /// The call has no owning native mod.
    NoOwner,
    /// The hold ended or does not belong to the current play incarnation.
    Unknown,
    /// The hold belongs to another mod. Nothing changed.
    WrongOwner,
    /// Publication failed. The rest of the newly unblocked prefix was discarded.
    /// A closed connection or protocol change also invalidates the other holds on it.
    Send {
        /// Packets successfully published before the failure.
        sent: usize,
        /// The existing packet service's refusal.
        error: SendPacketError,
    },
}
impl crate::NoBackend for HoldError {
    fn no_backend() -> Self {
        Self::NoWorld
    }
}

/// Why a client mod's `disconnect` was refused.
// no wire: returned locally by the client disconnect operation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisconnectError {
    /// No server or world is joined: there is nothing to leave.
    Unavailable,
    /// The reason exceeds the text boundary's size or nesting limits.
    Text(crate::TextFormError),
}

impl From<crate::TextFormError> for DisconnectError {
    fn from(error: crate::TextFormError) -> Self {
        Self::Text(error)
    }
}

impl crate::NoBackend for DisconnectError {
    /// No game: nothing is joined.
    fn no_backend() -> Self {
        Self::Unavailable
    }
}
