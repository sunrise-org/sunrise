//! The `crafter_craft` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A crafter at `pos` completed recipe `recipe`.
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        neoforge = "none (NeoForge has no such event)"
    )]
    fn crafter_craft(pos: [i32; 3], recipe: &str);
}
