#[derive(Clone, Copy)]
pub(super) enum Step {
    PrepareLevel,
    Effects,
    PlayerUsing,
    PostprocessChunks,
    Blocks,
    DragonFight,
    SaveFrozenChunks,
    ChunkMapTick,
    BlockEvents,
    Thunder,
    Lecterns,
    MapsAndCompasses,
    Entities,
    ContainerViewers,
    End,
    FlushEntityChanges,
    Sleep,
    LateWindPushes,
    MovingPistons,
    BlockEntities,
    Sculk,
    BlockEntityServers,
    LoadEntitiesAndVehicle,
    ClearPendingEntities,
    GameTests,
    PublishBossBars,
}

pub(super) enum Phase {
    Always(&'static [Step]),
    Running(&'static [Step]),
    Frozen(&'static [Step]),
}

pub(super) const LEVEL_SCHEDULE: &[Phase] = {
    use Phase::{Always, Frozen, Running};
    use Step::*;

    &[
        Always(&[PrepareLevel, Effects, PlayerUsing, PostprocessChunks]),
        Running(&[Blocks, DragonFight]),
        Frozen(&[SaveFrozenChunks]),
        Always(&[ChunkMapTick]),
        Running(&[BlockEvents, Thunder, Lecterns, MapsAndCompasses]),
        Always(&[Entities]),
        Running(&[ContainerViewers, End]),
        Always(&[FlushEntityChanges, Sleep]),
        Running(&[
            LateWindPushes,
            MovingPistons,
            BlockEntities,
            Sculk,
            BlockEntityServers,
        ]),
        Always(&[LoadEntitiesAndVehicle, ClearPendingEntities]),
        Running(&[GameTests]),
        Always(&[PublishBossBars]),
    ]
};
