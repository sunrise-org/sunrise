//! The `entity_break_door` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A mob broke the door at `pos`.
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        neoforge = "none (NeoForge has no such event)"
    )]
    fn entity_break_door(entity: u32, kind: &str, pos: [i32; 3]);
}
