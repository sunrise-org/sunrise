//! The `client_local_chat_line_pre` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A client-local chat line is about to enter `ChatComponent.addMessage`
    /// (after the `visibleMessageFilter` / Chat visibility check and before
    /// `logChatMessage`, history insertion, wrapping, or display).
    ///
    /// NeoForge has no counterpart event: `ClientChatReceivedEvent` fires only
    /// from `ChatListener` for server-sent lines (`client_chat_received`), so
    /// this hook covers every `ChatComponent.addMessage` call site that did not
    /// pass through `client_chat_received`, with no line reported twice:
    /// - `ClientHost::chat_line` and `ClientHost::chat_line_tagged` when
    ///   inserting a new line (`ChatComponent.addClientSystemMessage`), connected
    ///   or offline (an in-place `chat_line_tagged` replacement updates the
    ///   existing line directly and does not fire this hook);
    /// - client-generated system notices (`client_system_message`, demo/menu
    ///   notices, screenshot save/cancel notices);
    /// - offline local player chat (`handle_chat_input` with no remote);
    /// - client-side chat validation-error lines (`ChatListener.handleChatMessageError`).
    ///
    /// Does not fire for received server player, disguised, or system chat
    /// (`client_chat_received`), nor on redraw, rewrap, or `refresh_chat`.
    /// `source` is the engine-assigned [`ChatLineSource`] (for display filtering;
    /// not proof of a sender or signature). Replace `message` to decorate the
    /// line, or set `cancel` to suppress insertion and its accounting. Receives
    /// `&mut dyn ClientHost` so a listener can update an earlier stored line
    /// (such as [`ClientHost::chat_replace_message`]) in the same moment it
    /// cancels a repeat. Dispatched only when subscribed. Client-side.
    #[hook(
        dispatch = "api_carrier",
        side = "client",
        contract = "cancel",
        out = "cancel",
        neoforge = "none (Sunrise-only; NeoForge has no counterpart)",
        cancellable = true
    )]
    fn client_local_chat_line_pre(source: ChatLineSource, message: &mut Text, cancel: &mut bool);
}
