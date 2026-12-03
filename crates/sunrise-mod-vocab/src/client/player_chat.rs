//! A player chat message as its sender signed it (`PlayerChatMessage`), for
//! `client_chat_received`.
#[allow(unused_imports)]
use crate::*;

/// NeoForge's `ClientChatReceivedEvent.Player.getPlayerChatMessage()`: the
/// message as the player sent it, beside the decorated line the chat shows.
/// The signature bytes are left out; `signed` says whether one validated.
#[derive(Clone, Debug, Default, PartialEq, sunrise_mod_api_macros::Wire)]
// exhaustive: the game builds it with a literal; mods only read it
pub struct PlayerChatInfo {
    /// `signedBody().content()`: the plain text the player typed.
    pub body: String,
    /// The message carries a signature that validated (`hasSignature`).
    pub signed: bool,
    /// `timeStamp()`, in milliseconds since the epoch.
    pub timestamp_ms: i64,
    /// `salt()`.
    pub salt: i64,
    /// `unsignedContent()`: the server's replacement for `body`, if it set one.
    pub unsigned_content: Option<Text>,
    /// `filterMask()`.
    pub filter: ChatFilter,
}

/// `FilterMask`: which characters of `body` the server's filter hides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
// exhaustive: vanilla's three filter mask types
#[derive(sunrise_mod_api_macros::Wire)]
pub enum ChatFilter {
    /// `PASS_THROUGH`: nothing is hidden.
    #[default]
    PassThrough,
    /// `FULLY_FILTERED`: the whole message is hidden.
    FullyFiltered,
    /// `PARTIALLY_FILTERED`: the hidden characters, as a `BitSet`'s words:
    /// bit `i % 64` of word `i / 64` (least significant bit first) hides the
    /// `i`th UTF-16 code unit of `body`.
    Partial(Vec<u64>),
}

/// Where a chat line originated (`GuiMessageSource`), controlling display
/// filtering under the player's Chat visibility option.
///
/// The source category controls display filtering; it is not proof of a
/// sender or a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, sunrise_mod_api_macros::Wire)]
// exhaustive: mirrors vanilla GuiMessageSource's three categories
pub enum ChatLineSource {
    /// A player or disguised chat message (`GuiMessageSource.PLAYER`).
    Player,
    /// A server-side system message (`GuiMessageSource.SYSTEM_SERVER`).
    Server,
    /// A client-generated system or mod message (`GuiMessageSource.SYSTEM_CLIENT`).
    Client,
}

/// Monotonic session-local identifier for a message stored in `ChatComponent.allMessages`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
// no wire: client-local chat history identifier, never serialized over the network.
// exhaustive: opaque per-session identifier whose inner value is private.
pub struct ChatMessageId(u64);

impl ChatMessageId {
    /// Build a chat message identifier from an engine-assigned raw id.
    // hidden: only the engine assigns chat message identifiers.
    #[doc(hidden)]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Read the engine-assigned raw id.
    // hidden: only the engine maps chat message identifiers back to its history.
    #[doc(hidden)]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Read-only snapshot of a stored chat message (`GuiMessage`), paired with
/// its session-local [`ChatMessageId`].
#[derive(Clone, Debug, PartialEq)]
// no wire: local client chat history snapshot.
#[non_exhaustive]
pub struct ChatMessageInfo {
    /// Session-local monotonic identifier of this stored message.
    pub id: ChatMessageId,
    /// The message's currently stored display component (`GuiMessage.content`).
    pub content: Text,
    /// GUI tick when this message was added (`GuiMessage.addedTime`).
    pub added_tick: i64,
    /// Display-filtering source category (`GuiMessage.source`).
    pub source: ChatLineSource,
    /// Whether the message carries a player message signature (`GuiMessage.signature != null`).
    pub signed: bool,
    /// Whether the message carries a trust or system indicator tag (`GuiMessage.tag != null`).
    pub has_tag: bool,
}

impl ChatMessageInfo {
    /// Build a chat message snapshot.
    // hidden: only the engine constructs snapshots of stored chat history.
    #[doc(hidden)]
    pub fn new(
        id: ChatMessageId,
        content: Text,
        added_tick: i64,
        source: ChatLineSource,
        signed: bool,
        has_tag: bool,
    ) -> Self {
        Self {
            id,
            content,
            added_tick,
            source,
            signed,
            has_tag,
        }
    }
}
