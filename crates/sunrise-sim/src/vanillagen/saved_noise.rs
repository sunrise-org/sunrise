//! The noise biomes saved chunks still hold, given to the generator with the old world's.
use super::biomes::BiomeIds;
use crate::fast_hash::FxHashMap;
use std::sync::{Arc, Mutex, OnceLock};
use sunrise_core::position::ChunkPos;
use sunrise_level::chunk_streamer::SavedNoiseBiomes;
use sunrise_world::worldgen::{
    biome::BiomeId,
    biome_chunk::BiomeChunk,
    blending::{BlendingData, OldWorld, SavedStart},
};

/// The most chunks whose converted cells are kept.
const KEPT: usize = 1024;

/// A level's saved chunks as its generator reads them: the old ones it blends with, in a level
/// that blends, and the noise biomes any chunk was saved with. Generation goes on from those, as
/// a chunk loaded at the `noise_biomes` status does not run that step again.
pub(super) struct SavedWorld {
    ids: Arc<BiomeIds>,
    old: OnceLock<Arc<dyn OldWorld>>,
    noise: OnceLock<Arc<SavedNoiseBiomes>>,
    cells: Mutex<FxHashMap<(i32, i32), Arc<BiomeChunk<BiomeId>>>>, // LOOKUP
}
impl SavedWorld {
    pub(super) fn new(ids: Arc<BiomeIds>) -> Self {
        Self {
            ids,
            old: OnceLock::new(),
            noise: OnceLock::new(),
            cells: Default::default(),
        }
    }
    /// Set once; a later one is ignored.
    pub(super) fn set_old(&self, old: Arc<dyn OldWorld>) {
        let _ = self.old.set(old);
    }
    /// Drops the converted cells, once no chunk is being made.
    pub(super) fn release(&self) {
        *self.cells.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    }
    /// Set by each worker, to the same source.
    pub(super) fn set_noise(&self, noise: Arc<SavedNoiseBiomes>) {
        let _ = self.noise.set(noise);
    }
}
impl OldWorld for SavedWorld {
    fn is_old_chunk_around(&self, center: ChunkPos, range: i32) -> bool {
        (self.old.get()).is_some_and(|old| old.is_old_chunk_around(center, range))
    }
    fn is_old_chunk(&self, x: i32, z: i32) -> bool {
        self.old.get().is_some_and(|old| old.is_old_chunk(x, z))
    }
    fn blending(&self, x: i32, z: i32) -> Option<Arc<BlendingData>> {
        self.old.get()?.blending(x, z)
    }
    fn old_biomes(&self, x: i32, z: i32) -> Option<Arc<BiomeChunk<BiomeId>>> {
        if let Some(biomes) = self.old.get().and_then(|old| old.old_biomes(x, z)) {
            return Some(biomes);
        }
        let kept = || self.cells.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cells) = kept().get(&(x, z)) {
            return Some(cells.clone());
        }
        let saved = self.noise.get()?(x, z)?;
        let cells = Arc::new(self.ids.saved_noise(ChunkPos::new(x, z), &saved)?);
        let mut kept = kept();
        if kept.len() >= KEPT {
            kept.clear();
        }
        kept.insert((x, z), cells.clone());
        Some(cells)
    }
    fn saved_starts(&self, x: i32, z: i32) -> Vec<SavedStart> {
        (self.old.get()).map_or_else(Vec::new, |old| old.saved_starts(x, z))
    }
}
