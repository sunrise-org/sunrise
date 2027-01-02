//! The `key_pre` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A key event before handling; cancel skips dispatch and `input_key`, and synthetic, agent-control and game-made-up keys skip it.
    #[notes = r#"## Raw key input

- **`key_pre(key, layout_key, raw_code, action, modifiers, canceled)`** sees real key events on any screen handled by a ready `ClientGame`, before normal dispatch: one press, then one release for a tap, including repeats and consumed shortcuts (`InputEvent.Key`). Physical key bookkeeping has not run yet for this event. The loading screen (including its missing-resources state) and the startup menu run before the game is ready, so their keys never reach it. `key` is vanilla's name for the physical key (`key.keyboard.a`, `key.keyboard.unknown` for one it doesn't name; `getKey`), `layout_key` its name for the key the keyboard layout produced (`getKeycode`: AZERTY's key at QWERTY's W gives `key.keyboard.z`; a named key such as Enter keeps the physical name; `None` for a character other than one ASCII letter or digit, a dead key's accent included since it arrives as its character, and for a key vanilla doesn't name), and `raw_code` a code telling physical keys apart, named or not (`getScanCode`: the platform scan code, stable within a platform only; 0 when the platform reports none). A single ASCII alphanumeric layout name may be present even when the physical code is unnamed. `action` is what it did, and `modifiers` the screen hooks' GLFW encoding. The names are the physical key's, taken before `follow_keymap` remaps it for dispatch.
- Cancelling skips dispatch: the key never reaches mappings, screens, or shortcuts, and `input_key` never fires for it. Cancellation is per edge: an allowed repeat after a vetoed press can still establish a hold. A cancelled press never happened, so no hold is created; a cancelled repeat drops only its own action and keeps the hold an accepted press made; a cancelled release retires any hold the accepted press left (the physical key, the held text, the device keys and movement, and the native mappings) without reaching screens, shortcuts, or `input_key`. Synthetic, agent-control and game-made-up keys skip it, as synthetic clicks skip `mouse_button_pre`. No NeoForge counterpart: `InputEvent.Key` is not cancellable."#]
    #[hook(
        target = "sunrise_client_gameplay::game::native_hooks::base::ClientGame<'_>::native_key_pre",
        dispatch = "flat",
        side = "client",
        contract = "cancel",
        out = "canceled"
    )]
    fn key_pre(
        key: &str,
        layout_key: Option<&str>,
        raw_code: u32,
        action: mod_api::KeyAction,
        modifiers: u32,
        canceled: &mut bool,
    );
}
