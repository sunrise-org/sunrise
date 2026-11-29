//! The `player_advancement_done` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A server player completed an advancement, after progress was recorded.
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        neoforge = "AdvancementEvent.AdvancementEarnEvent",
        cancellable = false
    )]
    fn player_advancement_done(player: u128, name: &str, advancement: &str);
}
