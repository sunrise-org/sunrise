pub trait Hooks {
    /// A neighbouring block entity changed, was created or removed. Vanilla comparator processing runs first.
    #[hook(
        receiver = "read",
        dispatch = "flat",
        side = "server",
        contract = "listen",
        scope = "block",
        key = "state",
        neoforge = "IBlockExtension.onNeighborChange"
    )]
    fn on_neighbor_change(
        dimension: LevelDimension,
        pos: BlockPos,
        state: BlockState,
        neighbor: BlockPos,
    );
}
