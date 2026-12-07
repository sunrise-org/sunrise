//! The `neighbor_changed` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Fires on an authoritative server before `Block.neighborChanged`, lending `&mut dyn LevelWriteHost` for signal reads, tick scheduling, block writes, and `BlockEntityPartState::edit_state_in` (which journals with any open transaction and marks the chunk dirty without comparator notifications).
    #[hook(
        dispatch = "flat",
        side = "server",
        contract = "listen",
        scope = "block",
        key = "state",
        version = 3,
        neoforge = "none (vanilla Block.neighborChanged; NeoForge adds no event or extension for it); BlockEvent.NeighborNotifyEvent is the neighbour broadcast, a different point"
    )]
    fn neighbor_changed(
        dimension: LevelDimension,
        pos: BlockPos,
        state: BlockState,
        changed: mod_api::BlockKey,
        moved: bool,
        #[engine] ticks: &mut Ticks,
    );
}
