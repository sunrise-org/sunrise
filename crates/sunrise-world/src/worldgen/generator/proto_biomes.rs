//! A proto chunk's biomes: the noise cells its `noise_biomes` status samples, and the block
//! biomes its `biomes` status upscales from them and the eight chunks around it.
use super::*;
use crate::worldgen::biome_chunk::{BiomeRegion, BiomeRegionError};

/// Both biome stores of one chunk.
pub(super) struct ProtoBiomes {
    /// Shared with the biome cache; never written.
    pub(super) noise: Arc<BiomeChunk<BiomeId>>,
    /// Shared with the decoration regions that read it.
    pub(super) blocks: Arc<BlockBiomes>,
}
impl ProtoBiomes {
    /// Upscales the middle of `chunks`, the noise cells of a 3×3 square in row-major order.
    fn upscaled(
        chunks: Vec<Arc<BiomeChunk<BiomeId>>>,
        obfuscated_seed: i64,
    ) -> Result<Self, BiomeRegionError> {
        let noise = chunks.get(4).ok_or(BiomeRegionError::InvalidChunks)?;
        let noise = noise.clone();
        let region = BiomeRegion::from_shared(chunks, obfuscated_seed)?;
        let blocks = Arc::new(BlockBiomes::upscale(&noise, &region)?);
        Ok(Self { noise, blocks })
    }
    /// Shared stores count in full for every proto and cache holding them.
    pub(super) fn heap_bytes(&self) -> usize {
        self.noise.heap_bytes() + self.blocks.heap_bytes()
    }
}
impl<R: RandomSource + 'static> Pipeline<R>
where
    R::Positional: Clone + Send + Sync,
{
    /// The chunk's biomes as its `biomes` status leaves them.
    pub(super) fn proto_biomes(
        &self,
        worker: &mut WorkerState,
        pos: ChunkPos,
    ) -> Result<ProtoBiomes, GeneratorError> {
        let around = |i: usize| {
            let (dx, dz) = (i as i32 % 3 - 1, i as i32 / 3 - 1);
            ChunkPos::new(pos.x.wrapping_add(dx), pos.z.wrapping_add(dz))
        };
        // Build the chunks no other thread is building first, then wait
        // for the rest (each is built once, by whichever thread gets it).
        let mut ready: [Option<Arc<BiomeChunk<BiomeId>>>; 9] = Default::default();
        for (i, slot) in ready.iter_mut().enumerate() {
            *slot = self.biome_chunk_or_busy(worker, around(i), false)?;
        }
        let mut chunks = Vec::with_capacity(9);
        for (i, slot) in ready.into_iter().enumerate() {
            chunks.push(match slot {
                Some(chunk) => chunk,
                None => self.biome_chunk(worker, around(i))?,
            });
        }
        ProtoBiomes::upscaled(chunks, obfuscate_seed(self.seed)).map_err(stage("biomes"))
    }
}
impl ProtoChunk {
    /// The biome of a block. X/Z wrap to this chunk; Y clamps to its range.
    pub fn biome_id_at(&self, x: i32, y: i32, z: i32) -> BiomeId {
        self.biomes.blocks.biome(x, y, z)
    }
    pub fn biome_at(&self, x: i32, y: i32, z: i32) -> &str {
        self.data.biome_name(self.biome_id_at(x, y, z))
    }
    /// The noise biomes, one per 4×4×4 cell.
    pub fn biomes(&self) -> &BiomeChunk<BiomeId> {
        &self.biomes.noise
    }
    /// The noise biomes, shared rather than copied.
    pub fn biomes_arc(&self) -> Arc<BiomeChunk<BiomeId>> {
        self.biomes.noise.clone()
    }
    /// The biome of every block, which surface rules and decoration read.
    pub fn block_biomes(&self) -> &Arc<BlockBiomes> {
        &self.biomes.blocks
    }
    /// Restores saved block biomes, which must be of this chunk's position and height.
    pub fn set_block_biomes(&mut self, blocks: Arc<BlockBiomes>) {
        self.biomes.blocks = blocks;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worldgen::biome_chunk::tests::{noise_chunks, plain_zoom};

    const SEED: i64 = 0x0fed_cba9_8765_4321;
    const MIN_Y: i32 = -16;
    const HEIGHT: i32 = 48;

    /// Biome 1 west of the border at x = 0, 2 east of it, and a layer of 3 in the east alone.
    fn noise([x, y, _]: [i32; 3]) -> u32 {
        match (x < 0, y >> 2) {
            (true, _) => 1,
            (false, 1) => 3,
            (false, _) => 2,
        }
    }
    fn chunk_at(position: ChunkPos) -> ProtoBiomes {
        let chunks = noise_chunks(position, MIN_Y, HEIGHT, noise);
        ProtoBiomes::upscaled(chunks, SEED).unwrap()
    }

    #[test]
    fn stored_biomes_follow_the_zoom_across_a_chunk_border() {
        let (west, east) = (
            chunk_at(ChunkPos::new(-1, 0)),
            chunk_at(ChunkPos::new(0, 0)),
        );
        let (bottom, top) = (MIN_Y >> 2, ((MIN_Y + HEIGHT) >> 2) - 1);
        let mut crossed = [0; 2];
        for x in -4..4 {
            let chunk = if x < 0 { &west } else { &east };
            for z in 0..16 {
                for y in MIN_Y..MIN_Y + HEIGHT {
                    let [qx, qy, qz] = plain_zoom(SEED, [x, y, z]);
                    let expected = noise([qx, qy.clamp(bottom, top), qz]);
                    assert_eq!(
                        chunk.blocks.biome(x, y, z),
                        BiomeId(expected),
                        "{x} {y} {z}"
                    );
                    crossed[usize::from(x >= 0)] += usize::from((qx < 0) != (x < 0));
                }
            }
        }
        // Both sides hold blocks whose biome is the other chunk's noise cell.
        assert!(crossed.into_iter().all(|blocks| blocks > 0), "{crossed:?}");
    }

    #[test]
    fn possible_biomes_are_the_chunks_own_blocks_not_its_neighbours_cells() {
        let ids = |x| chunk_at(ChunkPos::new(x, 0)).blocks.possible_biomes();
        // Two chunks from the border no block of the chunk is the neighbour's biome.
        assert_eq!(ids(-2), [BiomeId(1)]);
        assert_eq!(ids(-1), [1, 2, 3].map(BiomeId));
        assert_eq!(ids(0), [1, 2, 3].map(BiomeId));
        assert_eq!(ids(1), [2, 3].map(BiomeId));
    }

    #[test]
    fn a_region_of_one_biome_stores_no_section_heap() {
        let chunks = noise_chunks(ChunkPos::new(5, -9), MIN_Y, HEIGHT, |_| 4);
        let biomes = ProtoBiomes::upscaled(chunks, SEED).unwrap();
        let sections = &biomes.blocks.sections;
        assert!(sections.iter().all(|section| section.heap_bytes() == 0));
        assert_eq!(
            biomes.heap_bytes(),
            biomes.noise.heap_bytes() + sections.capacity() * std::mem::size_of_val(&sections[0])
        );
    }
}
