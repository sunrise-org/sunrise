//! The `controller_glyph` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Propose the glyph that shows `action` in an input prompt. `action` is a
    /// vanilla mapping name such as `key.jump`, a mod mapping as `owner:id`, or
    /// a menu job such as `menu:confirm` or `menu:cancel`. Push answers into
    /// `glyphs` in priority order; the first valid answer in dispatch order
    /// wins, and an empty label or zero-width sprite is skipped. With no
    /// answer the host read falls back to the binding's translated label, so a
    /// prompt shows the keyboard label it would show today. A provider answers
    /// from whatever it knows, its own pad mapping or the player's binding;
    /// the engine does not learn pad bindings here.
    #[hook(
        receiver = "read",
        dispatch = "api_carrier",
        side = "client",
        version = 1,
        contract = "collect",
        out = "glyphs",
        answered_by = "mod",
        neoforge = "none (Horizon controller glyph provider)"
    )]
    fn controller_glyph(action: &str, glyphs: &mut Vec<Answered<ControllerGlyph>>);
}
