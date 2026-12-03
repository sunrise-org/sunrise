//! The `chat_message_visible` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Decides whether a stored chat message enters `ChatComponent.trimmedMessages`
    /// (vanilla's `ChatComponent.visibleMessageFilter`, tested in `addMessage` and
    /// `refreshTrimmedMessages`).
    ///
    /// Fires only when subscribed, once per eligible message when it is added
    /// (after `client_chat_received` or `client_local_chat_line_pre`) and once
    /// per stored message when [`ClientHost::refresh_chat`] or a chat rescale /
    /// visibility-option change rewraps history — never per frame. `visible`
    /// starts `true`; set it to `false` to hide the message's wrapped lines
    /// while keeping the message in `allMessages` so a later `refresh_chat` can
    /// show it again. Client-side.
    #[hook(
        receiver = "read",
        dispatch = "api_carrier",
        side = "client",
        contract = "listen",
        neoforge = "none (Sunrise-only; NeoForge has no counterpart)",
        cancellable = false
    )]
    fn chat_message_visible(message: &ChatMessageInfo, visible: &mut bool);
}
