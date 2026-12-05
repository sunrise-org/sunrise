//! The `entity_enter_block` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A bee entered the hive at `pos` and was stored there.
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        neoforge = "none (NeoForge has no such event)"
    )]
    fn entity_enter_block(entity: u32, kind: &str, pos: [i32; 3], block: &str);
}
