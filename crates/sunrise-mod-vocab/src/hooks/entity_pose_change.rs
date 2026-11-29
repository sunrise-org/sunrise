//! The `entity_pose_change` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A guest player's synchronized pose changed from `from` to `to`.
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        neoforge = "none (NeoForge has no such event)"
    )]
    fn entity_pose_change(player: u128, name: &str, from: &str, to: &str);
}
