//! Finishes chunks from before 26.4 as they load: the biome of each block, made from the noise
//! biomes their record keeps and those of the eight chunks around them.
use super::biomes::{Cells, level_biomes, place, read_containers, read_noise_biomes};
use super::*;
use crate::{chunk::NoiseBiomes, fast_hash::FxHashSet};
use std::convert::Infallible;
use sunrise_core::biome::{BiomeZoom, ChunkBiomeUpscaler};
use sunrise_world::retrogen::RetroGen;

/// What a level needs beside its records to upgrade a chunk ([`SaveDir::set_biome_upgrade`]).
pub struct BiomeUpgrade {
    /// The level's zoom, of its hashed seed.
    pub zoom: BiomeZoom,
    /// The noise biomes the level's generator gives a chunk that is not saved. It must not keep
    /// the generator alive, whose old world holds the folder.
    pub generated: Box<dyn Fn(i32, i32) -> Option<NoiseBiomes> + Send + Sync>,
}

/// A noise biome without a value, among the at most 216 biomes a section is upscaled from: its
/// palette lists them all, so none is cut to the width of a biome id.
const NO_BIOME: u32 = u32::MAX;

/// Chunks in each half of [`NoiseCells`], about 3 KB each.
pub(super) const HALF: usize = 512;

/// The noise biomes read from saved chunks, each kept until its chunk is written again: a chunk
/// is read for its neighbours' upgrades and for its own, and decoding it is most of the cost. A
/// failed read is kept too, so that it is reported once and not for every neighbour.
#[derive(Default)]
pub(super) struct NoiseCells(Mutex<Kept>);
/// `writes` counts the region writes queued, so a reader that read a chunk while it was being
/// written again doesn't keep what it read.
#[derive(Default)]
struct Kept {
    recent: FxHashMap<(i32, i32), Read>, // LOOKUP
    /// The half that was `recent` before it filled up.
    older: FxHashMap<(i32, i32), Read>, // LOOKUP
    /// The chunks reported for a biome without a value.
    reported: FxHashSet<(i32, i32)>, // LOOKUP
    writes: u64,
}
/// What reading a saved chunk gave; `cells` is `None` when it failed.
#[derive(Clone)]
struct Read {
    /// Whose ids the cells are: another table reads the chunk for itself.
    table: usize,
    cells: Option<Arc<Cells>>,
}
fn table_of(biomes: &Biomes) -> usize {
    std::ptr::from_ref(biomes).addr()
}
impl NoiseCells {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// The folder queued these chunks to be written; the queued records are already where a
    /// read finds them.
    pub(super) fn written(&self, folder: Folder, chunks: impl Iterator<Item = (i32, i32)>) {
        if folder != Folder::Region {
            return;
        }
        let mut kept = self.kept();
        kept.writes += 1;
        // ORDER-FREE: iterates the argument, not the maps
        for key in chunks {
            kept.recent.remove(&key);
            kept.older.remove(&key);
            kept.reported.remove(&key);
        }
    }
    /// Warns that a saved chunk has biomes without a value, once until it is written again.
    fn report_missing(&self, (x, z): (i32, i32)) {
        if self.kept().reported.insert((x, z)) {
            log::warn!(
                "Sunrise: saved chunk {x} {z}: some of its biomes have no value, so the chunks beside it are made without them"
            );
        }
    }
    /// The region writes queued so far, taken before reading a record to [`Self::keep`].
    pub(super) fn writes(&self) -> u64 {
        self.kept().writes
    }
    /// What an earlier read of the chunk with this biome table gave, `Some(None)` if it failed.
    pub(super) fn get(&self, key: (i32, i32), biomes: &Biomes) -> Option<Option<Arc<Cells>>> {
        let kept = self.kept();
        kept.recent
            .get(&key)
            .or_else(|| kept.older.get(&key))
            .filter(|read| read.table == table_of(biomes))
            .map(|read| read.cells.clone())
    }
    pub(super) fn keep(
        &self,
        key: (i32, i32),
        biomes: &Biomes,
        cells: Option<Arc<Cells>>,
        writes: u64,
    ) {
        let mut kept = self.kept();
        if kept.writes != writes {
            return;
        }
        if kept.recent.len() >= HALF {
            kept.older = std::mem::take(&mut kept.recent);
        }
        let table = table_of(biomes);
        kept.recent.insert(key, Read { table, cells });
    }
}

impl SaveDir {
    /// Lets loads of this folder finish chunks from before 26.4. Set once, before its first load.
    pub fn set_biome_upgrade(&self, upgrade: BiomeUpgrade) {
        if self.biome_upgrade.set(upgrade).is_err() {
            log::warn!(
                "Sunrise: {}: a second biome upgrade is ignored",
                self.root.display()
            );
        }
    }

    /// Makes the biomes of an upgraded chunk's blocks, which completes it. The chunk is
    /// `unsaved` from then on. `writes` is [`NoiseCells::writes`] from before its record was
    /// read; without `cached_regions` the neighbours are read past the region file cache.
    ///
    /// It never fails: a neighbour's cell without a value is the one its generator makes, and
    /// where that is not known either, the chunk's own edge cells stand in, with a warning. A block
    /// whose noise biome is one of the chunk's own without a value has none either.
    pub(super) fn finish_upgrade(
        &self,
        mut upgrade: ColumnUpgrade,
        biomes: &Biomes,
        writes: u64,
        cached_regions: bool,
    ) -> SavedColumn {
        let own = Arc::new(upgrade.cells.clone());
        let column = upgrade.column_mut();
        let (x, z) = (column.x, column.z);
        if own.has_missing() {
            self.noise_cells.report_missing((x, z));
        }
        (self.noise_cells).keep((x, z), biomes, Some(own.clone()), writes);
        let context = self.biome_upgrade.get();
        // A neighbour's saved cells, then the generated ones for what those lack.
        let around: [[Option<Arc<Cells>>; 2]; 9] = std::array::from_fn(|i| {
            let at = (x + i as i32 % 3 - 1, z + i as i32 / 3 - 1);
            if at == (x, z) {
                return [Some(own.clone()), None];
            }
            let saved = self.saved_cells(at, biomes, cached_regions);
            if saved.as_ref().is_some_and(|cells| !cells.has_missing()) {
                return [saved, None];
            }
            let generated = context.and_then(|context| (context.generated)(at.0, at.1));
            [
                saved,
                generated.map(|noise| Arc::new(Cells::of_noise(noise))),
            ]
        });
        let complete = |cells: &Option<Arc<Cells>>| {
            (cells.as_ref()).is_some_and(|cells| !cells.has_missing() || Arc::ptr_eq(cells, &own))
        };
        let unknown = |sources: &&[_; 2]| !sources.iter().any(complete);
        let missing = around.iter().filter(unknown).count();
        if missing != 0 {
            log::warn!(
                "Sunrise: saved chunk {x} {z}: the biomes of {missing} neighbours are unknown, so its own edge biomes stand in while it is upgraded"
            );
        }
        let zoom = context.map_or_else(
            || {
                log::warn!(
                    "Sunrise: saved chunk {x} {z}: its level has no biome zoom, so its biome borders are upgraded with seed 0"
                );
                BiomeZoom::new(0)
            },
            |context| context.zoom,
        );
        let (min_section, count) = (self.shape.min_section(), self.shape.section_count());
        let read = |[qx, qy, qz]: [i32; 3]| {
            let (dx, dz) = ((qx >> 2) - x, (qz >> 2) - z);
            let mut sources = around[(dz * 3 + dx + 4) as usize].iter().flatten();
            let edge = [qx.clamp(x * 4, x * 4 + 3), qy, qz.clamp(z * 4, z * 4 + 3)];
            let biome = sources
                .find_map(|cells| cells.get([qx, qy, qz]))
                .or_else(|| own.get(edge));
            Ok::<_, Infallible>(biome.map_or(NO_BIOME, u32::from))
        };
        let pos = ChunkPos::new(x, z);
        let mut upscaler = ChunkBiomeUpscaler::new(zoom, pos, min_section, count, read)
            .unwrap_or_else(|never| match never {});
        let plains = u32::from(biomes.id("minecraft:plains"));
        let sections = (0..count)
            .map(|index| {
                let blocks = upscaler.section(index, BIOME_STRATEGY);
                if !own.has_missing() {
                    return blocks;
                }
                let known = |biome| if biome == NO_BIOME { plains } else { biome };
                blocks
                    .map_values(BIOME_STRATEGY, known)
                    .with_missing(|block| blocks.get(block) == NO_BIOME)
            })
            .collect();
        crate::vanillagen::biomes::fill_column(column, min_section * 16, sections);
        column.unsaved = true;
        upgrade.finish()
    }

    /// The noise biomes a saved chunk gives its neighbours' `biomes` step (`None` when it is not
    /// saved or not that far): those its record keeps, else its blocks' at each cell's origin.
    /// `None` too when one has no value, as a generator's chunk has a biome in each cell.
    pub(crate) fn saved_noise_biomes(&self, x: i32, z: i32, biomes: &Biomes) -> Option<Arc<Cells>> {
        self.saved_cells((x, z), biomes, true)
            .filter(|cells| !cells.has_missing())
    }
    /// The noise biomes a saved chunk keeps itself, which generation goes on from; `None` for
    /// one that is not saved, not that far or past needing them, or with a cell without a value.
    pub(super) fn kept_noise_biomes(&self, x: i32, z: i32, biomes: &Biomes) -> Option<NoiseBiomes> {
        let cells = self.saved_noise_biomes(x, z, biomes)?;
        cells.kept.then(|| cells.noise.clone())
    }
    /// Those of a saved chunk, whichever of them have a value; `None` when it has none to give.
    fn saved_cells(
        &self,
        key: (i32, i32),
        biomes: &Biomes,
        cached_regions: bool,
    ) -> Option<Arc<Cells>> {
        if let Some(kept) = self.noise_cells.get(key, biomes) {
            return kept;
        }
        let writes = self.noise_cells.writes();
        let read = match self.region_record(key, cached_regions, Record::tag_for_metadata) {
            Ok(Some(root)) => record_cells(&root.tag, self.shape, biomes).inspect_err(|problem| {
                log::warn!(
                    "Sunrise: saved {}: its biomes are not used beside it: {problem}",
                    place(&root.tag)
                );
            }),
            Ok(None) => Ok(None),
            Err(error) => {
                self.report_unreadable(key, &error);
                Err(error.to_string())
            }
        };
        let cells = match read {
            Ok(cells) => Some(Arc::new(cells?)),
            Err(_) => None,
        };
        if cells.as_ref().is_some_and(|cells| cells.has_missing()) {
            self.noise_cells.report_missing(key);
        }
        self.noise_cells.keep(key, biomes, cells.clone(), writes);
        cells
    }

    /// A saved chunk as its record holds it, for readers that need no biome per block: it is not
    /// upgraded, the generator is not asked and no load hooks run. `Err` when the read failed.
    fn stored_column(
        &self,
        key: (i32, i32),
        full_only: bool,
        registry: &BlockRegistry,
        biomes: &Biomes,
    ) -> std::result::Result<Option<SavedColumn>, ()> {
        let root = self
            .region_record(key, true, Record::tag_for_metadata)
            .map_err(|error| self.report_unreadable(key, &error))?
            .filter(|root| !full_only || loaded_status(root) == Some(ChunkStatus::Full));
        let column = root.map(|root| self.classify(&root, key, registry, biomes, None));
        if let Some(SavedColumn::Unusable(Some(problem))) = &column {
            self.report_unreadable(key, problem);
        }
        Ok(column)
    }
    /// The blocks of a saved full chunk; the biomes of one from before 26.4 are not made.
    pub(super) fn stored_full(
        &self,
        x: i32,
        z: i32,
        registry: &BlockRegistry,
        biomes: &Biomes,
    ) -> std::result::Result<Option<Chunk>, ()> {
        let column = match self.stored_column((x, z), true, registry, biomes)? {
            Some(SavedColumn::Upgrade(upgrade)) => Some(upgrade.finish()),
            column => column,
        };
        Ok(match column {
            Some(SavedColumn::Full(chunk)) => Some(chunk),
            _ => None,
        })
    }
    /// A saved chunk with the noise biomes its record keeps, for the blending of new terrain,
    /// which reads it while a generator works. Biomes without a value are still marked in both.
    pub(crate) fn stored_chunk(
        &self,
        x: i32,
        z: i32,
        registry: &BlockRegistry,
        biomes: &Biomes,
    ) -> Option<(Chunk, Option<NoiseBiomes>)> {
        let column = self.stored_column((x, z), false, registry, biomes);
        let (column, noise) = match column.ok()?? {
            SavedColumn::Upgrade(upgrade) => {
                let noise = upgrade.saved_noise().cloned();
                (upgrade.finish(), noise)
            }
            column => (column, None),
        };
        let (chunk, noise) = match column {
            SavedColumn::Full(chunk) => (chunk, noise),
            SavedColumn::Proto(proto) => (proto.column, noise.or(proto.noise_biomes)),
            SavedColumn::Upgrade(_) | SavedColumn::Unusable(_) => return None,
        };
        let missing = match &noise {
            Some(noise) => noise.sections.iter().any(|cells| cells.has_missing()),
            None => level_biomes(&chunk, self.shape).any(|(_, biomes)| biomes.has_missing()),
        };
        if missing {
            self.noise_cells.report_missing((x, z));
        }
        Some((chunk, noise))
    }
}

/// The noise biomes one record gives its neighbours, whichever of them have a value.
pub(super) fn record_cells(
    root: &Tag,
    shape: LevelShape,
    biomes: &Biomes,
) -> std::result::Result<Option<Cells>, String> {
    let status = text(root.get("status")).and_then(|name| ChunkStatus::parse(&name).ok());
    let Some(status) = status.filter(|&status| status >= ChunkStatus::NoiseBiomes) else {
        return Ok(None);
    };
    let (min_section, count) = (shape.min_section(), shape.section_count());
    let kept = read_noise_biomes(root, min_section, count, biomes)?.map(Cells::of_noise);
    let reached = |retrogen: &Tag| {
        RetroGen::from_nbt(retrogen).is_ok_and(|r| r.target_status() >= ChunkStatus::Biomes)
    };
    if kept.is_some() || status < ChunkStatus::Biomes && !root.get("retrogen").is_some_and(reached)
    {
        return Ok(kept);
    }
    let blocks = read_containers(root, "biomes", BIOME_STRATEGY, min_section, count, biomes)?;
    let blocks = blocks.unwrap_or_else(|| {
        let plains = u32::from(biomes.id("minecraft:plains"));
        vec![PalettedContainer::new(BIOME_STRATEGY, plains); count]
    });
    Ok(Some(Cells::of_blocks(min_section, &blocks)))
}
