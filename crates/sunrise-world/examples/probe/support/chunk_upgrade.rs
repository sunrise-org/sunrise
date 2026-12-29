//! `ProtoChunk` status steps the chunk stage and feature region probes share.
use sunrise_world::{
    chunk_status::ChunkStatus,
    retrogen::RetroGen,
    worldgen::terrain::{PreLightChunkStage, TerrainBlockStates, TerrainChunk},
};

/// `setPersistedStatus(updateRetroGenStatus(status))`; false when the upgrade skips past the pre-light stages.
pub fn complete_status<B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    status: ChunkStatus,
) -> bool {
    let next = chunk.update_retrogen_status(status);
    let stage = PreLightChunkStage::ALL
        .into_iter()
        .find(|stage| stage.status() == next);
    if let Some(stage) = stage {
        chunk.set_generation_stage(stage);
    }
    stage.is_some()
}

/// A below-zero upgrade to `target` that reruns every status up to it.
pub fn full_rerun(target: ChunkStatus) -> std::io::Result<RetroGen> {
    let rerun = ChunkStatus::ALL
        .into_iter()
        .filter(|&status| status > ChunkStatus::Empty && status <= target)
        .collect();
    RetroGen::new(target, rerun, true, Vec::new())
}
