//! A mod level's noise cells, and its columns' block biomes upscaled from them.
use super::{CLIMATE, ModTerrain, ZERO};
use crate::{
    chunk::{BIOME_STRATEGY, Chunk, NOISE_BIOME_STRATEGY, NoiseBiomes},
    fast_hash::FxHashMap,
    vanillagen::biomes::{fill_column, uniform_noise},
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock},
};
use sunrise_core::{
    biome::ChunkBiomeUpscaler, density::SamplerContext, identifier::Identifier,
    paletted::PalettedContainer, position::ChunkPos,
};
use sunrise_world::worldgen::{biome_source::ResolvedBiomeSource, mod_generators::ChunkBiomes};

/// The most chunks whose cells wait for their neighbours' columns.
const KEPT: usize = 1024;

/// The noise cells of one chunk.
#[derive(Clone)]
enum Cells {
    Uniform(u16),
    Stored(Arc<NoiseBiomes>),
}
impl Cells {
    fn get(&self, quart: [i32; 3]) -> u16 {
        match self {
            Self::Uniform(biome) => *biome,
            Self::Stored(cells) => cells.get(quart),
        }
    }
}
/// Filled once, by whichever worker needs the chunk first.
type Slot = Arc<OnceLock<Result<Cells, String>>>;

/// The cells made so far: each chunk's serve its own column and the eight around it.
#[derive(Default)]
pub(super) struct NoiseCells(
    Mutex<FxHashMap<(i32, i32), Slot>>, // LOOKUP
);
impl NoiseCells {
    pub(super) fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    fn slot(&self, pos: ChunkPos) -> Slot {
        let key = (pos.x, pos.z);
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= KEPT && !kept.contains_key(&key) {
            kept.clear();
        }
        kept.entry(key).or_default().clone()
    }
}

impl ModTerrain {
    /// The chunk's noise cells, by their world quarts.
    pub(super) fn noise_cells(&self, pos: ChunkPos) -> Result<NoiseBiomes, String> {
        Ok(match self.cells(pos)? {
            Cells::Uniform(biome) => uniform_noise(self.shape, biome),
            Cells::Stored(cells) => Arc::unwrap_or_clone(cells),
        })
    }
    /// Gives `column` its block biomes, upscaled from its noise cells and its neighbours'.
    ///
    /// A chunk among the nine whose cells cannot be made fails the column.
    pub(super) fn fill_biomes(&self, column: &mut Chunk) -> Result<(), String> {
        let center = ChunkPos::new(column.x, column.z);
        let own = self.cells(center)?;
        let mut around = Vec::with_capacity(9);
        for dz in -1..=1 {
            for dx in -1..=1 {
                around.push(if (dx, dz) == (0, 0) {
                    own.clone()
                } else {
                    let (x, z) = (center.x.wrapping_add(dx), center.z.wrapping_add(dz));
                    self.cells(ChunkPos::new(x, z))?
                });
            }
        }
        if let Cells::Uniform(biome) = own
            && around
                .iter()
                .all(|cells| matches!(cells, Cells::Uniform(other) if *other == biome))
        {
            for section in &mut column.sections {
                Arc::make_mut(section).biomes =
                    PalettedContainer::new(BIOME_STRATEGY, u32::from(biome));
            }
            return Ok(());
        }
        let count = self.shape.section_count();
        let Ok(mut upscaler) = ChunkBiomeUpscaler::new(
            self.zoom,
            center,
            self.shape.min_section(),
            count,
            |quart: [i32; 3]| {
                let dx = (quart[0] >> 2).wrapping_sub(center.x) + 1;
                let dz = (quart[2] >> 2).wrapping_sub(center.z) + 1;
                Ok::<_, Infallible>(u32::from(around[(dz * 3 + dx) as usize].get(quart)))
            },
        );
        let sections = (0..count)
            .map(|index| upscaler.section(index, BIOME_STRATEGY))
            .collect();
        fill_column(column, self.shape.min_y, sections);
        Ok(())
    }
    fn cells(&self, pos: ChunkPos) -> Result<Cells, String> {
        let slot = self.noise.slot(pos);
        slot.get_or_init(|| self.make_cells(pos)).clone()
    }
    /// The cells the chunk is saved with, else the biome source's, which the generator may then
    /// answer with its own.
    fn make_cells(&self, pos: ChunkPos) -> Result<Cells, String> {
        if let Some(saved) = self.saved_noise.get().and_then(|saved| saved(pos.x, pos.z)) {
            return Ok(Cells::Stored(Arc::new(saved)));
        }
        let mut biomes = Biomes {
            terrain: self,
            pos,
            cells: self.source_cells(pos)?,
            error: None,
        };
        self.generator.create_biomes(&mut biomes);
        match biomes.error {
            Some(error) => Err(format!("{}: {error}", self.level)),
            None => Ok(biomes.cells),
        }
    }
    fn source_cells(&self, pos: ChunkPos) -> Result<Cells, String> {
        if let ResolvedBiomeSource::Fixed(source) = self.source.as_ref() {
            return Ok(Cells::Uniform(self.biome_ids[&source.biome]));
        }
        let mut resolver = self.source.resolver(&CLIMATE, &ZERO);
        let mut context = SamplerContext::default();
        self.fill(pos, |quart| {
            // A registered source's failure (its code panicked, or its mod is off) fails the chunk.
            let name = resolver
                .sample(&mut context, quart)
                .map_err(|error| error.to_string())?;
            Ok(self.biome_ids[name])
        })
    }
    /// Asks `biome` for each cell of a chunk: sections bottom up, and x, then y, then z in each.
    fn fill<E>(
        &self,
        pos: ChunkPos,
        mut biome: impl FnMut([i32; 3]) -> Result<u16, E>,
    ) -> Result<Cells, E> {
        let min_section = self.shape.min_section();
        let (west, north) = (pos.x.wrapping_mul(4), pos.z.wrapping_mul(4));
        let mut sections = Vec::with_capacity(self.shape.section_count());
        for section in 0..self.shape.section_count() as i32 {
            let bottom = (min_section + section) * 4;
            let mut cells = [0u32; 64];
            for x in 0..4 {
                for y in 0..4 {
                    for z in 0..4 {
                        cells[(y << 4 | z << 2 | x) as usize] =
                            u32::from(biome([west + x, bottom + y, north + z])?);
                    }
                }
            }
            sections.push(PalettedContainer::from_values(NOISE_BIOME_STRATEGY, &cells));
        }
        if let Some(only) = sections[0].uniform()
            && sections.iter().all(|section| section.is_uniform(only))
        {
            return Ok(Cells::Uniform(only as u16));
        }
        Ok(Cells::Stored(Arc::new(NoiseBiomes {
            min_section,
            sections,
        })))
    }
}

/// A chunk's noise cells as its generator fills them.
struct Biomes<'a> {
    terrain: &'a ModTerrain,
    pos: ChunkPos,
    cells: Cells,
    /// The first biome the world does not have.
    error: Option<String>,
}
impl ChunkBiomes for Biomes<'_> {
    fn pos(&self) -> ChunkPos {
        self.pos
    }
    fn level(&self) -> &str {
        &self.terrain.level
    }
    fn seed(&self) -> i64 {
        self.terrain.seed
    }
    fn min_y(&self) -> i32 {
        self.terrain.shape.min_y
    }
    fn height(&self) -> i32 {
        self.terrain.shape.height
    }
    fn fill_biomes_from_noise(&mut self, resolver: &mut dyn FnMut([i32; 3]) -> Identifier) {
        let terrain = self.terrain;
        let error = &mut self.error;
        let Ok(cells) = terrain.fill(self.pos, |quart| {
            let name = resolver(quart);
            let known = terrain.biome_ids.get(name.as_str()).copied();
            Ok::<_, Infallible>(known.unwrap_or_else(|| {
                // The error fails the chunk: this id is never published.
                error.get_or_insert_with(|| format!("unknown biome {name}"));
                0
            }))
        });
        self.cells = cells;
    }
}
