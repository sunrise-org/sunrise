//! Biomes between a generator's ids and the world's table: columns, save records and noise cells.
use crate::{
    biome::Biomes,
    chunk::{BIOME_STRATEGY, Chunk, LevelShape, NOISE_BIOME_STRATEGY, NoiseBiomes},
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use sunrise_core::{paletted::PalettedContainer, position::ChunkPos};
use sunrise_world::worldgen::{
    biome::BiomeId,
    biome_chunk::{BiomeChunk, BlockBiomes},
};

/// A generator's biome ids as the world's, and the world's as the generator's.
pub(super) struct BiomeIds {
    /// World biome by generator id; plains for a name the world lacks.
    to_world: Vec<u16>,
    /// Generator biome by world id, where the generator has the name.
    to_generator: Vec<Option<BiomeId>>,
    plains: u16,
    /// World biomes the generator lacks that a restored chunk has been reported for.
    reported: Mutex<BTreeSet<u32>>, // LOOKUP
}
impl BiomeIds {
    pub(super) fn new(names: &[Arc<str>], biomes: &Biomes, dimension: &str) -> Self {
        let plains = biomes.id("minecraft:plains");
        let mut to_generator = Vec::new();
        let mut missing = Vec::new();
        let mut to_world = Vec::with_capacity(names.len());
        for (id, name) in names.iter().enumerate() {
            let Some(world) = biomes.try_id(name) else {
                missing.push(&**name);
                to_world.push(plains);
                continue;
            };
            let slot = usize::from(world);
            if to_generator.len() <= slot {
                to_generator.resize(slot + 1, None);
            }
            to_generator[slot] = Some(BiomeId(id as u32));
            to_world.push(world);
        }
        if !missing.is_empty() {
            // Capped, so a broken pack can't flood the log.
            const NAMED: usize = 20;
            log::warn!(
                "Sunrise: {dimension}: {} generated biomes are not in this world's biomes and \
                 become plains: {}{}",
                missing.len(),
                missing[..missing.len().min(NAMED)].join(", "),
                if missing.len() > NAMED { ", ..." } else { "" }
            );
        }
        Self {
            to_world,
            to_generator,
            plains,
            reported: Default::default(),
        }
    }
    pub(super) fn world(&self, id: BiomeId) -> u16 {
        let world = self.to_world.get(id.0 as usize).copied();
        world.unwrap_or_else(|| {
            log::warn!(
                "Sunrise: generated biome id {} is past the generator's {} biomes; it becomes plains",
                id.0,
                self.to_world.len()
            );
            self.plains
        })
    }
    fn generator(&self, world: u32) -> Option<BiomeId> {
        self.to_generator.get(world as usize).copied().flatten()
    }
    /// One warning per world biome the generator can't tell its features about.
    fn report_unknown(&self, world: u32) {
        let mut reported = self.reported.lock().unwrap_or_else(|e| e.into_inner());
        if reported.insert(world) {
            log::warn!(
                "Sunrise: saved chunks hold biome id {world}, which the generator does not have; \
                 features there read the generated biome"
            );
        }
    }
    /// Gives `column` the block biomes of its generated chunk.
    pub(super) fn fill_column(&self, column: &mut Chunk, blocks: &BlockBiomes) {
        let world = |id| u32::from(self.world(BiomeId(id)));
        let sections = blocks
            .sections
            .iter()
            .map(|section| section.map_values(BIOME_STRATEGY, world))
            .collect();
        fill_column(column, blocks.min_y, sections);
    }
    /// A chunk's noise cells as its save record holds them.
    pub(super) fn noise(&self, cells: &BiomeChunk<BiomeId>) -> NoiseBiomes {
        let sections = (0..)
            .map_while(|index| cells.section(index))
            .map(|section| {
                let values = section.map(|id| u32::from(self.world(id)));
                PalettedContainer::from_values(NOISE_BIOME_STRATEGY, &values)
            })
            .collect();
        NoiseBiomes {
            min_section: cells.min_y() >> 4,
            sections,
        }
    }
    /// The noise cells of a save record as the generator holds them, plains for a biome it lacks.
    pub(super) fn saved_noise(
        &self,
        at: ChunkPos,
        saved: &NoiseBiomes,
    ) -> Option<BiomeChunk<BiomeId>> {
        let plains = self.generator(u32::from(self.plains));
        let (min_y, height) = (saved.min_section * 16, saved.sections.len() as i32 * 16);
        let filled = BiomeChunk::new(at, min_y, height, BiomeId(0))
            .map_err(|error| error.to_string())
            .and_then(|mut cells| {
                let fill = cells.fill(min_y, min_y + height - 1, |quart| {
                    let world = saved.get(quart);
                    self.generator(u32::from(world)).or(plains).ok_or(world)
                });
                fill.map_err(|error| format!("{error:?}"))?;
                Ok(cells)
            });
        filled
            .inspect_err(|error| {
                log::warn!(
                    "Sunrise: the noise biomes saved for chunk {} {} are generated again: {error}",
                    at.x,
                    at.z
                );
            })
            .ok()
    }
    /// `generated` with the biomes `column` stores, and whether the generator has all of them.
    ///
    /// A block whose stored biome it lacks, or that was saved without one, keeps the generated one.
    pub(super) fn restored(&self, generated: &BlockBiomes, column: &Chunk) -> (BlockBiomes, bool) {
        let mut complete = true;
        let sections = generated
            .sections
            .iter()
            .enumerate()
            .map(|(index, own)| {
                let y = generated.min_y + index as i32 * 16;
                let Some(at) = column.layout().section_index(y) else {
                    return own.clone();
                };
                let saved = &column.sections[at].biomes;
                let mut known = !saved.has_missing();
                let mapped = saved.map_values(BIOME_STRATEGY, |world| {
                    let id = self.generator(world);
                    known &= id.is_some();
                    id.map_or(0, |id| id.0)
                });
                if known {
                    return mapped;
                }
                complete = false;
                let (mut values, mut kept) = ([0u32; 4096], [0u32; 4096]);
                saved.unpack(&mut values);
                own.unpack(&mut kept);
                for (block, (value, kept)) in values.iter_mut().zip(kept).enumerate() {
                    let id = saved.value(block).map(|world| {
                        let id = self.generator(world);
                        if id.is_none() {
                            self.report_unknown(world);
                        }
                        id
                    });
                    *value = id.flatten().map_or(kept, |id| id.0);
                }
                PalettedContainer::from_values(BIOME_STRATEGY, &values)
            })
            .collect();
        let blocks = BlockBiomes {
            position: generated.position,
            min_y: generated.min_y,
            sections,
        };
        (blocks, complete)
    }
}

/// What a proto read from the save keeps beside the generator's own biomes.
#[derive(Default)]
pub(super) struct SavedBiomes {
    /// The column's biomes, when the generator lacks one of their names.
    pub(super) blocks: Option<SavedBiomeCells>,
    /// The noise cells it was saved with, until it is decorated.
    pub(super) noise: Option<NoiseBiomes>,
}
pub(super) struct SavedBiomeCells {
    min_y: i32,
    sections: Vec<PalettedContainer>,
}
impl SavedBiomeCells {
    pub(super) fn capture(column: &Chunk) -> Self {
        Self {
            min_y: column.min_y(),
            sections: column.sections.iter().map(|s| s.biomes.clone()).collect(),
        }
    }
    pub(super) fn apply(&self, column: &mut Chunk) {
        for (index, biomes) in self.sections.iter().enumerate() {
            let y = self.min_y + index as i32 * 16;
            if let Some(target) = column.layout().section_index(y) {
                Arc::make_mut(&mut column.sections[target]).biomes = biomes.clone();
            }
        }
    }
}

/// Gives `column` a level's block biomes, `sections` counted from block `min_y`.
///
/// A column is wider than some levels: the sections past the level repeat its nearest block layer.
pub(crate) fn fill_column(column: &mut Chunk, min_y: i32, sections: Vec<PalettedContainer>) {
    let layout = column.layout();
    let first = layout
        .section_index(min_y)
        .expect("a column holds its level");
    let end = first + sections.len();
    let below = (first > 0).then(|| repeated_layer(&sections[0], 0));
    let above =
        (end < layout.sections()).then(|| repeated_layer(&sections[sections.len() - 1], 15));
    let mut level = sections.into_iter();
    for (index, section) in column.sections.iter_mut().enumerate() {
        let biomes = if index < first {
            below.clone()
        } else {
            level.next().or_else(|| above.clone())
        };
        Arc::make_mut(section).biomes = biomes.expect("an edge layer past the level");
    }
}
/// Block layer `y` of `section` in all sixteen layers.
fn repeated_layer(section: &PalettedContainer, y: usize) -> PalettedContainer {
    if let Some(biome) = section.uniform() {
        return PalettedContainer::new(BIOME_STRATEGY, biome);
    }
    let mut values = [0u32; 4096];
    section.unpack(&mut values);
    let mut layer = [0u32; 256];
    layer.copy_from_slice(&values[y * 256..][..256]);
    for row in values.as_chunks_mut::<256>().0 {
        row.copy_from_slice(&layer);
    }
    PalettedContainer::from_values(BIOME_STRATEGY, &values)
}
/// The noise cells of any chunk of a level with one biome.
pub(crate) fn uniform_noise(shape: LevelShape, biome: u16) -> NoiseBiomes {
    let section = PalettedContainer::new(NOISE_BIOME_STRATEGY, u32::from(biome));
    NoiseBiomes {
        min_section: shape.min_section(),
        sections: vec![section; shape.section_count()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generator biomes 0, 1 and 2 are world biomes 5, 9 and 4; world biome 7 is not generated.
    fn ids() -> BiomeIds {
        let mut to_generator = vec![None; 10];
        to_generator[5] = Some(BiomeId(0));
        to_generator[9] = Some(BiomeId(1));
        to_generator[4] = Some(BiomeId(2));
        BiomeIds {
            to_world: vec![5, 9, 4],
            to_generator,
            plains: 4,
            reported: Default::default(),
        }
    }
    /// A Nether-shaped chunk of generator biome 0 with one block of 1 in its lowest and highest layers.
    fn nether_blocks() -> BlockBiomes {
        let mut sections = vec![PalettedContainer::new(BIOME_STRATEGY, 0); 16];
        sections[0].set(3 << 4 | 2, 1);
        sections[15].set(15 << 8 | 6 << 4 | 1, 1);
        BlockBiomes {
            position: ChunkPos::new(2, -1),
            min_y: 0,
            sections,
        }
    }

    #[test]
    fn a_column_repeats_the_levels_edge_layers_past_it() {
        let mut column = Chunk::with_layout(2, -1, LevelShape::NETHER.column());
        ids().fill_column(&mut column, &nether_blocks());
        for y in -64..320 {
            let marked = |low: bool| if low { 9 } else { 5 };
            assert_eq!(column.biome(2, y, 3), marked(y <= 0), "{y}");
            assert_eq!(column.biome(1, y, 6), marked(y >= 255), "{y}");
            assert_eq!(column.biome(8, y, 8), 5, "{y}");
        }
        // The level's uniform sections stay a single value.
        assert_eq!(column.sections[8].biomes.heap_bytes(), 0);
    }

    #[test]
    fn restored_blocks_are_the_saved_ones_the_generator_knows() {
        let ids = ids();
        let mut column = Chunk::with_layout(2, -1, LevelShape::NETHER.column());
        ids.fill_column(&mut column, &nether_blocks());
        // One block of a filled biome, as `/fillbiome` leaves it.
        column.set_biome(33, 70, -9, 4);
        let (blocks, complete) = ids.restored(&nether_blocks(), &column);
        assert!(complete);
        assert_eq!(blocks.biome(33, 70, -9), BiomeId(2));
        assert_eq!(blocks.biome(34, 70, -9), BiomeId(0));
        assert_eq!(blocks.biome(34, 0, -13), BiomeId(1));
        assert_eq!(blocks.sections[8].heap_bytes(), 0);

        column.set_biome(34, 0, -13, 7);
        column.set_biome(35, 1, -13, 9);
        let (blocks, complete) = ids.restored(&nether_blocks(), &column);
        assert!(!complete, "the generator has no biome for 7");
        assert_eq!(blocks.biome(34, 0, -13), BiomeId(1), "the generated one");
        assert_eq!(blocks.biome(35, 1, -13), BiomeId(1), "the saved one");
    }

    /// Features beside a chunk whose biomes have no value read the generated ones, and the chunk
    /// goes back to the save as broken as it was.
    #[test]
    fn a_block_saved_without_a_biome_is_generated_for_features_and_stays_without() {
        let ids = ids();
        let mut column = Chunk::with_layout(2, -1, LevelShape::NETHER.column());
        ids.fill_column(&mut column, &nether_blocks());
        let section = column.section_index(0).unwrap();
        let block = crate::chunk::index(34, 0, -13);
        let biomes = &mut Arc::make_mut(&mut column.sections[section]).biomes;
        biomes.unset(block, 4);
        let (blocks, complete) = ids.restored(&nether_blocks(), &column);
        assert!(!complete);
        assert_eq!(blocks.biome(34, 0, -13), BiomeId(1), "the generated one");
        assert!(blocks.sections.iter().all(|section| !section.has_missing()));
        assert!(ids.reported.lock().unwrap().is_empty());

        let mut saved = Chunk::with_layout(2, -1, LevelShape::NETHER.column());
        ids.fill_column(&mut saved, &blocks);
        SavedBiomeCells::capture(&column).apply(&mut saved);
        assert_eq!(saved.sections[section].biomes.value(block), None);
        assert!(
            saved
                .sections
                .iter()
                .zip(&column.sections)
                .all(|(a, b)| a.biomes == b.biomes)
        );
    }

    #[test]
    fn noise_cells_take_the_worlds_ids_at_their_quarts() {
        let mut cells = BiomeChunk::new(ChunkPos::new(2, -1), 0, 32, BiomeId(0)).unwrap();
        cells
            .fill(0, 31, |[x, y, z]| {
                Ok::<_, ()>(BiomeId(u32::from([x, y, z] == [9, 6, -2]) * 2))
            })
            .unwrap();
        let noise = ids().noise(&cells);
        assert_eq!((noise.min_section, noise.sections.len()), (0, 2));
        assert_eq!(noise.get([9, 6, -2]), 4);
        assert_eq!(noise.get([9, 5, -2]), 5);
        assert_eq!(noise.get([8, 6, -2]), 5);
    }

    /// A chunk saved at `noise_biomes` goes on from its cells, in a level with no old world too.
    #[test]
    fn saved_noise_cells_are_given_to_the_generator() {
        use super::super::saved_noise::SavedWorld;
        use sunrise_world::worldgen::blending::OldWorld;
        let at = ChunkPos::new(2, -1);
        let mut section = PalettedContainer::new(NOISE_BIOME_STRATEGY, 5);
        section.set(2 << 4 | 2 << 2 | 1, 9);
        section.set(0, 7);
        let saved = NoiseBiomes {
            min_section: 0,
            sections: vec![section; 2],
        };
        let world = SavedWorld::new(Arc::new(ids()));
        assert!(world.old_biomes(2, -1).is_none());
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = reads.clone();
        world.set_noise(Arc::new(move |x, z| {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (at == ChunkPos::new(x, z)).then(|| saved.clone())
        }));
        let cells = world.old_biomes(2, -1).expect("the chunk is saved");
        assert_eq!(*cells.noise_biome([9, 6, -2]), BiomeId(1));
        assert_eq!(*cells.noise_biome([9, 5, -2]), BiomeId(0));
        assert_eq!(*cells.noise_biome([8, 4, -4]), BiomeId(2), "plains for 7");
        assert!(world.old_biomes(3, -1).is_none());
        assert!(!world.is_old_chunk_around(at, 8));

        // The cells are kept until the workers rest.
        let reads = || reads.load(std::sync::atomic::Ordering::Relaxed);
        let before = reads();
        assert!(Arc::ptr_eq(&cells, &world.old_biomes(2, -1).unwrap()));
        assert_eq!((reads(), Arc::strong_count(&cells)), (before, 2));
        world.release();
        assert_eq!(Arc::strong_count(&cells), 1);
        let again = world.old_biomes(2, -1).unwrap();
        assert_eq!(*again.noise_biome([9, 6, -2]), BiomeId(1));
        assert_eq!(reads(), before + 1);
    }
}
