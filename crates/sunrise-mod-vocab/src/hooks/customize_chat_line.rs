//! The `customize_chat_line` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Customizes a single visible wrapped chat line during
    /// `ChatComponent.extractRenderState` (`forEachLine(AlphaCalculator, LineConsumer)`
    /// -> `LineConsumer.accept(line, lineIndex, alpha)`).
    ///
    /// Fires only when subscribed and only for visible on-screen lines.
    /// `message_id` identifies the owning stored message, `line_index` is the
    /// on-screen index from the bottom (`0` is the bottommost visible line),
    /// `age_ticks` is the fractional GUI ticks elapsed since the message was
    /// added, and `focused` is whether the chat screen is open.
    ///
    /// `alpha` arrives as vanilla computed it (`AlphaCalculator.timeBased`, or
    /// `1.0` when focused); scale it rather than recomputing vanilla's fade.
    /// `x_offset` and `y_offset` start at `0.0` (in chat-scaled GUI pixels) and
    /// `show_indicator` starts as the engine's current indicator visibility
    /// (`true` unless indicators are hidden by settings). The resulting `alpha`,
    /// `x_offset`, `y_offset` and `show_indicator` are computed once per visible
    /// line and applied to its background, text, and indicator tag alike across
    /// both render passes. Client-side.
    #[hook(
        receiver = "read",
        dispatch = "api_carrier",
        side = "client",
        contract = "listen",
        neoforge = "none (Sunrise-only; NeoForge has no counterpart)",
        cancellable = false
    )]
    fn customize_chat_line(
        message_id: ChatMessageId,
        line_index: usize,
        age_ticks: f32,
        focused: bool,
        x_offset: &mut f32,
        y_offset: &mut f32,
        alpha: &mut f32,
        show_indicator: &mut bool,
    );
}
