//! The `debug_key_pressed` hooks and helpers: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// The debug modifier (`key.debug.modifier`, F3) is held and `key` (`key.keyboard.r`) is
    /// pressed, and no debug mapping of the game is bound to it (`KeyboardHandler.handleDebugKeys`
    /// found none). Set `handled` to mark the combination as used, as the game's own debug
    /// actions do: the debug overlay then stays as it is when the modifier is released. `shift` is
    /// whether Shift is held. Not told for a key a debug mapping is bound to, nor without the
    /// modifier. No NeoForge counterpart. Client-side.
    #[hook(
        dispatch = "flat",
        side = "client",
        contract = "cancel",
        out = "handled"
    )]
    fn debug_key_pressed(key: &str, shift: bool, handled: &mut bool);
}
