//! Surface-stage column traversal and pre-lighting chunk writes.
use super::{
    DecodeError,
    anchor::WorldGenerationContext,
    material_condition::{
        BandRule, CompiledSurfaceRule, MaterialConditions, MaterialDensitySources, MaterialRule,
        MaterialRuleError, MaterialSurfaceQueries,
    },
    material_extensions::{ExtensionError, MaterialCell, MaterialColumn, MaterialExtensions},
    noise_cells::{NoiseCell, NoiseCells, ceiling_below},
    terrain::{ColumnBounds, TerrainBlockStates, TerrainChunk, TerrainError},
};
use crate::{
    heightmap::{HeightmapState, HeightmapType},
    registry::BlockStateId,
};
use std::sync::Arc;
use sunrise_core::{
    carving::CarvingMask,
    density::{DensitySampler, SamplerContext},
    noise::DensityVolume,
    position::BlockPos,
    random::{PositionalRandom, RandomSource},
};

pub struct SurfaceInputs<'a, R: RandomSource, S: MaterialSurfaceQueries> {
    pub generation: WorldGenerationContext,
    pub noise_volume: DensityVolume,
    pub root: R::Positional,
    pub surface: S,
    pub preliminary_surface: Arc<dyn DensitySampler>,
    pub density_context: &'a mut SamplerContext,
    /// Inclusive generation write bounds, contained within the chunk.
    pub write_min_y: i32,
    pub write_max_y: i32,
}
pub struct TopMaterialInputs<'a, R: RandomSource, S: MaterialSurfaceQueries> {
    pub generation: WorldGenerationContext,
    pub root: R::Positional,
    pub surface: S,
    pub preliminary_surface: Arc<dyn DensitySampler>,
    pub density_context: &'a mut SamplerContext,
}
#[derive(Debug)]
pub enum SurfaceError {
    Terrain(TerrainError),
    Rule(MaterialRuleError),
    Decode(DecodeError),
    InvalidBounds,
    InvalidVolume,
    IterationLimit,
}
impl std::fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SurfaceError {}
impl From<TerrainError> for SurfaceError {
    fn from(e: TerrainError) -> Self {
        Self::Terrain(e)
    }
}
impl From<MaterialRuleError> for SurfaceError {
    fn from(e: MaterialRuleError) -> Self {
        Self::Rule(e)
    }
}
impl From<DecodeError> for SurfaceError {
    fn from(e: DecodeError) -> Self {
        Self::Decode(e)
    }
}
impl From<ExtensionError<SurfaceError>> for SurfaceError {
    fn from(e: ExtensionError<SurfaceError>) -> Self {
        match e {
            ExtensionError::Column(e) => e,
            ExtensionError::IterationLimit => Self::IterationLimit,
        }
    }
}

/// One column of a chunk with its cells, as the rule and the extensions write it.
struct Column<'a, 'r, B: TerrainBlockStates> {
    chunk: &'a mut TerrainChunk<'r, B>,
    cells: &'a mut [NoiseCell],
    cells_min_y: i32,
    x: i32,
    z: i32,
    /// Inclusive write bounds.
    min: i32,
    max: i32,
    /// Carved cells an extension may not write.
    carved: Option<&'a CarvingMask>,
    /// This column's `TerrainChunk::worldgen_column_bounds`: most writes are
    /// far below the heightmaps and need no update.
    bounds: Option<ColumnBounds>,
}
impl<'a, 'r, B: TerrainBlockStates> Column<'a, 'r, B> {
    fn new(
        chunk: &'a mut TerrainChunk<'r, B>,
        cells: &'a mut NoiseCells,
        [x, z]: [i32; 2],
        [min, max]: [i32; 2],
    ) -> Self {
        let bounds = chunk.worldgen_column_bounds(x, z);
        Self {
            chunk,
            cells_min_y: cells.min_y(),
            cells: cells.column_mut(x & 15, z & 15),
            x,
            z,
            min,
            max,
            carved: None,
            bounds,
        }
    }
    fn cell_index(&self, y: i32) -> Option<usize> {
        let index = usize::try_from(y.checked_sub(self.cells_min_y)?).ok()?;
        (index < self.cells.len()).then_some(index)
    }
    /// Whether `state` may be written at a whole run at once (`fill_opaque`):
    /// it is opaque for every heightmap the current stage keeps, and carries
    /// no fluid, so `set_block` would have marked no post-processing block.
    /// The column's bounds must be known: a missing map takes the single-block
    /// path, which primes it.
    fn fills_runs(&self, state: BlockStateId) -> bool {
        self.bounds.is_some() && self.chunk.stage_heightmaps_opaque(state)
    }
    /// Write `state` at every y in `low..=high`, high first: the top block takes
    /// the single-block path, the run below it the section fill.
    ///
    /// `state` is opaque, so `Heightmap::update` can only raise a map, at the
    /// y written: the top write raises it once and every lower y is then at or
    /// below `first_available - 2`, where the single-block path skips it. One
    /// update at the top therefore leaves the maps (and their bounds, which
    /// only follow a change) as a write per block leaves them.
    fn fill_opaque(
        &mut self,
        low: i32,
        high: i32,
        state: BlockStateId,
    ) -> Result<(), SurfaceError> {
        let high = high.min(self.max);
        let low = low.max(self.min);
        if high < low {
            return Ok(());
        }
        self.set_block(high, state)?;
        if high > low {
            if self.bounds.is_some() {
                self.chunk
                    .fill_solid_run(self.x, high - 1, self.z, high - low, state)?;
            } else {
                for y in (low..high).rev() {
                    self.set_block(y, state)?;
                }
            }
        }
        Ok(())
    }
}
impl<B: TerrainBlockStates> MaterialColumn for Column<'_, '_, B> {
    type Error = SurfaceError;
    fn cell(&mut self, y: i32) -> Result<MaterialCell, SurfaceError> {
        let solid = self
            .cell_index(y)
            .is_some_and(|index| self.cells[index] == NoiseCell::Solid);
        Ok(if solid {
            MaterialCell::Solid
        } else {
            MaterialCell::Block(self.block(y)?)
        })
    }
    fn block(&mut self, y: i32) -> Result<BlockStateId, SurfaceError> {
        Ok(self.chunk.block(self.x, y, self.z))
    }
    fn set_block(&mut self, y: i32, state: BlockStateId) -> Result<(), SurfaceError> {
        let carved = self
            .carved
            .is_some_and(|mask| mask.is_carved(self.x & 15, y, self.z & 15));
        if y >= self.min && y <= self.max && !carved {
            // Most of the Nether's rule writes netherrack over netherrack.
            if self.chunk.block(self.x, y, self.z) != state {
                self.chunk
                    .set_block_worldgen_column(self.x, y, self.z, state, &mut self.bounds)?;
            }
            if self.chunk.block_properties(state).has_fluid() {
                self.chunk.mark_postprocessing(self.x, y, self.z);
            }
        }
        Ok(())
    }
    fn set_solid(&mut self, y: i32) -> Result<(), SurfaceError> {
        // Pillars start at the highest cell there is: one above the noise range adds nothing.
        if let Some(index) = self.cell_index(y) {
            self.cells[index] = NoiseCell::Solid;
        }
        Ok(())
    }
    fn is_air(&self, state: BlockStateId) -> bool {
        self.chunk.block_properties(state).is_air()
    }
    fn same_block(&self, left: BlockStateId, right: BlockStateId) -> bool {
        self.chunk.same_block(left, right)
    }
}
fn first_available<B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    x: i32,
    z: i32,
) -> Result<i32, SurfaceError> {
    if chunk.heightmap(HeightmapType::WorldSurfaceWg).is_none() {
        chunk.prime_heightmaps(&[HeightmapType::WorldSurfaceWg])?;
    }
    chunk
        .heightmap(HeightmapType::WorldSurfaceWg)
        .unwrap()
        .first_available(x, z)
        .map_err(TerrainError::from)
        .map_err(SurfaceError::from)
}
/// Evaluate the replacement surface under a carved block. Each call binds a
/// fresh one-cell material context, without restricting possible biomes, and
/// uses one stone block above/below. The caller applies the returned state.
/// Required heightmaps may be primed; block values are not changed here.
/// The caller's density context is retained on successful and failed evaluation.
pub fn top_material<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    rule: MaterialRule,
    inputs: TopMaterialInputs<'_, R, S>,
    position: BlockPos,
    submerged: bool,
) -> Result<Option<BlockStateId>, SurfaceError> {
    let volume = DensityVolume::new([1; 3], [position.x, position.y, position.z], [1; 3])
        .map_err(|_| SurfaceError::InvalidVolume)?;
    let mut sources = MaterialDensitySources::new(
        inputs.surface,
        volume,
        inputs.preliminary_surface,
        SamplerContext::default(),
    )?;
    std::mem::swap(sources.sampler_context_mut(), inputs.density_context);
    let mut worker = MaterialConditions::<R, _>::with_possible_biomes(
        inputs.generation,
        inputs.root,
        sources,
        None,
    );
    let result = (|| {
        let rule = worker.add_rule(rule)?;
        let (lx, lz) = (position.x & 15, position.z & 15);
        let mut top = |x: i32, z: i32| first_available(chunk, x.clamp(0, 15), z.clamp(0, 15));
        let gx = top(lx + 1, lz)?.wrapping_sub(top(lx - 1, lz)?);
        let gz = top(lx, lz + 1)?.wrapping_sub(top(lx, lz - 1)?);
        worker.update_xz(position.x, position.z, gx, gz);
        let water = if submerged {
            position.y.wrapping_add(1)
        } else {
            i32::MIN
        };
        worker.update_y(1, 1, water, position.y);
        Ok(worker.try_apply(rule, position)?)
    })();
    let (_, mut context) = worker.into_surface().into_parts();
    std::mem::swap(&mut context, inputs.density_context);
    result
}

/// Build one chunk's surface in vanilla X/Z/descending-Y order, over the blocks it already holds.
/// Providers, rule roots, extensions and random settings must belong to one world.
/// Failures retain prior chunk writes and fluid postprocessing entries.
pub fn build_surface<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    rule: MaterialRule,
    inputs: SurfaceInputs<'_, R, S>,
    extensions: &MaterialExtensions<R::Positional>,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    let mut cells = NoiseCells::default();
    cells.read_blocks(chunk, chunk.min_y(), chunk.height() as usize);
    build_surface_shared(
        chunk, &rule, &mut None, inputs, &mut cells, None, extensions,
    )
}
/// `build_surface` over the cells a fill recorded, with the rule compiled once for the chunks
/// `shared` serves (`MaterialConditions::add_shared_rule`): one world's, one worker's.
///
/// Icebergs read their column carved. For a chunk that is carved after this, `uncarved` takes
/// the columns that may hold one, and [`extend_frozen_oceans`] raises them once it is.
pub fn build_surface_shared<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    rule: &MaterialRule,
    shared: &mut Option<CompiledSurfaceRule<R>>,
    inputs: SurfaceInputs<'_, R, S>,
    cells: &mut NoiseCells,
    uncarved: Option<&mut FrozenOceans>,
    extensions: &MaterialExtensions<R::Positional>,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    let min = chunk.min_y();
    let max = min + chunk.height() - 1;
    if inputs.write_min_y < min
        || inputs.write_max_y > max
        || inputs.write_min_y > inputs.write_max_y
    {
        return Err(SurfaceError::InvalidBounds);
    }
    if cells.min_y() < min
        || i64::from(cells.min_y()) + cells.height() as i64 > i64::from(max) + 1
        || cells.height() == 0
    {
        return Err(SurfaceError::InvalidVolume);
    }
    // The ore veins' densities are sampled over this volume, each over its
    // own vein's rows of it when one of them is first read
    // (`bind_density_rows`). Above the highest y a vein can place a block at,
    // no density is asked for. Cutting the volume's top keeps every value
    // below it (interpolation steps up from each cell's bottom).
    let top = (cells.highest_top() - 1).min(rule.ore_vein_top());
    let sizes = inputs.noise_volume.sizes();
    let origin = inputs.noise_volume.minimum();
    let height = top.wrapping_sub(origin[1]).wrapping_add(1).max(1);
    let expected = DensityVolume::new([sizes[0] as i32, height, sizes[2] as i32], origin, [1; 3])
        .map_err(|_| SurfaceError::InvalidVolume)?;
    let mut sources = MaterialDensitySources::new(
        inputs.surface,
        expected,
        inputs.preliminary_surface,
        SamplerContext::default(),
    )?;
    std::mem::swap(sources.sampler_context_mut(), inputs.density_context);
    let mut worker = MaterialConditions::<R, _>::new(inputs.generation, inputs.root, sources);
    worker.adopt_shared_buffers(shared);
    let result = build_columns(
        chunk,
        rule,
        shared,
        &mut worker,
        extensions,
        [inputs.write_min_y, inputs.write_max_y],
        cells,
        uncarved,
    );
    // On failure too: `shared` keeps the lent rule and the density storage.
    let (_, mut context) = worker.finish_shared(shared);
    std::mem::swap(&mut context, inputs.density_context);
    result
}
fn build_columns<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    rule: &MaterialRule,
    shared: &mut Option<CompiledSurfaceRule<R>>,
    worker: &mut MaterialConditions<R, S>,
    extensions: &MaterialExtensions<R::Positional>,
    [write_min_y, write_max_y]: [i32; 2],
    cells: &mut NoiseCells,
    mut uncarved: Option<&mut FrozenOceans>,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    let min = cells.min_y();
    let rule = worker.add_shared_rule(rule, shared)?;
    let mut variants = worker.surface_variants(rule)?;
    let cx = chunk.position().x.wrapping_shl(4);
    let cz = chunk.position().z.wrapping_shl(4);
    for lx in 0..16 {
        for lz in 0..16 {
            let x = cx.wrapping_add(lx);
            let z = cz.wrapping_add(lz);
            let top = cells.top(lx, lz);
            let [gx, gz] = cells.gradient(lx, lz);
            let biome = worker
                .biome_at(BlockPos::new(x, top, z))?
                .ok_or(MaterialRuleError::MissingBiome)?;
            let mut column = Column::new(chunk, cells, [x, z], [write_min_y, write_max_y]);
            let mut above_highest = (top - min) as usize;
            if biome.as_ref() == "minecraft:eroded_badlands" {
                extensions.eroded_badlands(&mut column, x, z, top, min)?;
                above_highest = column
                    .cells
                    .iter()
                    .rposition(|&cell| cell != NoiseCell::Air)
                    .map_or(0, |highest| highest + 1);
            }
            worker.update_xz(x, z, gx, gz);
            let mut above = 0i32;
            let mut water = i32::MIN;
            let mut ceiling = i32::MAX;
            // The walk descends, so the band only steps down.
            let mut band = variants.band(min + above_highest as i32);
            let mut band_low = variants.band_bounds(band)[0];
            // The column's minimum surface level, read once when first needed.
            let mut minimum = None;
            let mut index = above_highest;
            while index > 0 {
                index -= 1;
                let y = min + index as i32;
                match column.cells[index] {
                    NoiseCell::Air => {
                        above = 0;
                        water = i32::MIN;
                    }
                    NoiseCell::Fluid => {
                        if water == i32::MIN {
                            water = y + 1;
                        }
                    }
                    NoiseCell::Solid => {
                        if index as i32 <= ceiling {
                            ceiling = ceiling_below(column.cells, index);
                        }
                        above += 1;
                        if y < write_min_y || y > write_max_y {
                            continue;
                        }
                        let surface = variants.surface
                            && y >= match minimum {
                                Some(level) => level,
                                None => *minimum.insert(worker.minimum_surface_level()?),
                            };
                        while y < band_low {
                            band -= 1;
                            band_low = variants.band_bounds(band)[0];
                        }
                        // Where the rule gives no block, the block's context
                        // is not needed: each application sets its own first.
                        let Some(band_rule) = worker.surface_variant(&mut variants, band, surface)
                        else {
                            continue;
                        };
                        worker.update_y(above, index as i32 - ceiling + 1, water, y);
                        // A run of blocks the rule gives one state where
                        // none of its ore veins places one is written
                        // through the section fill, down to the first y
                        // where a vein can place a block, the band's
                        // bottom or the write bounds.
                        if let BandRule::Fill(_, fill) = band_rule {
                            let fill = variants.fill(fill);
                            if column.fills_runs(fill.block)
                                && worker.veins_miss(fill, BlockPos::new(x, y, z))?
                            {
                                // A run above the minimum surface level stops
                                // there too: below it the band takes its other
                                // variant (`surface` is false).
                                let lowest = match minimum {
                                    Some(level) if surface => band_low.max(write_min_y).max(level),
                                    _ => band_low.max(write_min_y),
                                };
                                let mut run_low = y;
                                while index > 0
                                    && run_low > lowest
                                    && column.cells[index - 1] == NoiseCell::Solid
                                    && worker.veins_miss(fill, BlockPos::new(x, run_low - 1, z))?
                                {
                                    index -= 1;
                                    run_low -= 1;
                                }
                                column.fill_opaque(run_low, y, fill.block)?;
                                above += y - run_low;
                                continue;
                            }
                        }
                        // No block from the rule leaves what is there: air, or a mod's terrain.
                        if let Some(state) =
                            worker.try_apply(band_rule.rule(), BlockPos::new(x, y, z))?
                        {
                            column.set_block(y, state)?;
                        }
                    }
                }
            }
            if matches!(
                biome.as_ref(),
                "minecraft:frozen_ocean" | "minecraft:deep_frozen_ocean"
            ) {
                let ocean = FrozenOcean {
                    x,
                    z,
                    top,
                    minimum: worker.minimum_surface_level()?,
                    biome,
                };
                match &mut uncarved {
                    Some(oceans) => oceans.0.push(ocean),
                    None => {
                        ocean.extend(&mut column, extensions, |biome, position, sea| {
                            worker.melts_frozen_ocean(biome, position, sea)
                        })?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// The frozen ocean columns [`build_surface_shared`] left until their chunk is carved.
#[derive(Debug, Default)]
pub struct FrozenOceans(Vec<FrozenOcean>);
#[derive(Debug)]
struct FrozenOcean {
    x: i32,
    z: i32,
    /// The y above the column's highest cell, before its carving.
    top: i32,
    /// The minimum surface level.
    minimum: i32,
    biome: Arc<str>,
}
impl FrozenOcean {
    fn extend<P: PositionalRandom, B: TerrainBlockStates>(
        &self,
        column: &mut Column<'_, '_, B>,
        extensions: &MaterialExtensions<P>,
        melts: impl FnOnce(&str, BlockPos, i32) -> Result<bool, MaterialRuleError>,
    ) -> Result<(), SurfaceError> {
        extensions.frozen_ocean_with_melt(
            column,
            [self.x, self.z],
            self.top,
            self.minimum,
            |position, sea| melts(&self.biome, position, sea).map_err(SurfaceError::from),
        )?;
        Ok(())
    }
}
/// Raises the icebergs of `oceans` in a chunk `mask` was carved out of, up to the inclusive write
/// bounds: they are drawn over the carved blocks, and leave the cells of `mask` alone.
pub fn extend_frozen_oceans<
    P: PositionalRandom,
    S: MaterialSurfaceQueries,
    B: TerrainBlockStates,
>(
    chunk: &mut TerrainChunk<'_, B>,
    oceans: &FrozenOceans,
    mask: &CarvingMask,
    cells: &mut NoiseCells,
    mut surface: S,
    write_bounds: [i32; 2],
    extensions: &MaterialExtensions<P>,
) -> Result<(), SurfaceError> {
    for ocean in &oceans.0 {
        let mut column = Column::new(chunk, cells, [ocean.x, ocean.z], write_bounds);
        column.carved = Some(mask);
        ocean.extend(&mut column, extensions, |biome, position, sea| {
            surface.melts_frozen_ocean(biome, position, sea)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod frozen_ocean_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DATA_VERSION,
        heightmap::{HeightmapState, HeightmapType},
        registry::{BlockRegistry, BlockStateId},
        worldgen::terrain::{PreLightChunkStage, TerrainBlockStates},
    };
    use sunrise_core::{nbt::Tag, position::ChunkPos};

    const STONE: BlockStateId = BlockStateId(2);

    #[derive(Clone, Copy)]
    struct State(u32);
    impl HeightmapState for State {
        fn is_air(self) -> bool {
            self.0 < 2
        }
        fn is_air_block(self) -> bool {
            self.0 == 0
        }
        fn has_fluid(self) -> bool {
            self.0 == 3
        }
        fn blocks_motion_in_heightmap(self) -> bool {
            self.0 == 2
        }
        fn blocks_motion_in_heightmap_no_leaves(self) -> bool {
            self.0 == 2
        }
    }
    struct Properties;
    impl TerrainBlockStates for Properties {
        type State = State;
        fn heightmap_state(&self, id: BlockStateId) -> State {
            State(id.0)
        }
    }
    fn registry() -> BlockRegistry {
        let names = ["minecraft:air", "minecraft:void_air", "minecraft:stone"];
        let states = names.map(|name| Tag::compound([("id", Tag::String(name.into()))]));
        let defaults = names
            .iter()
            .enumerate()
            .map(|(id, name)| ((*name).into(), Tag::Int(id as i32)))
            .collect();
        BlockRegistry::from_nbt(&Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            ("states", Tag::List(states.to_vec())),
            ("defaults", Tag::Compound(defaults)),
        ]))
        .unwrap()
    }
    /// A chunk whose columns are stone up to `top` and air above it, written
    /// without a stage, so neither heightmap exists yet.
    fn chunk(registry: &BlockRegistry, top: i32) -> TerrainChunk<'_, Properties> {
        let mut chunk =
            TerrainChunk::new(ChunkPos::new(0, 0), -64, 128, registry, Properties).unwrap();
        chunk.set_generation_stage(PreLightChunkStage::Biomes);
        for y in -64..=top {
            for x in 0..16 {
                for z in 0..16 {
                    chunk.set_block_raw(x, y, z, STONE).unwrap();
                }
            }
        }
        chunk
    }
    /// The path `fill_opaque` replaces: one `set_block` per y, top down.
    fn write_per_block(
        chunk: &mut TerrainChunk<'_, Properties>,
        x: i32,
        z: i32,
        low: i32,
        high: i32,
        state: BlockStateId,
    ) {
        let mut bounds = chunk.worldgen_column_bounds(x, z);
        for y in (low..=high).rev() {
            if chunk.block(x, y, z) != state {
                chunk
                    .set_block_worldgen_column(x, y, z, state, &mut bounds)
                    .unwrap();
            }
        }
    }
    fn assert_same(a: &TerrainChunk<'_, Properties>, b: &TerrainChunk<'_, Properties>) {
        for section in 0..a.height() as usize / 16 {
            assert_eq!(
                a.section(section).unwrap().to_nbt().unwrap(),
                b.section(section).unwrap().to_nbt().unwrap(),
                "section {section}"
            );
        }
        for kind in HeightmapType::ALL {
            assert_eq!(
                a.heightmap(kind).map(|map| map.raw_data()),
                b.heightmap(kind).map(|map| map.raw_data()),
                "{kind:?}"
            );
        }
        assert_eq!(a.postprocessing(), b.postprocessing());
        for y in a.min_y()..a.min_y() + a.height() {
            for x in 0..16 {
                for z in 0..16 {
                    assert_eq!(a.block(x, y, z), b.block(x, y, z), "{x} {y} {z}");
                }
            }
        }
    }

    /// A run fill leaves the chunk and its heightmaps exactly as one write per
    /// block does, with the maps missing (so the first write primes them) and
    /// present, over runs that start in air, in stone or on the chunk's floor.
    #[test]
    fn fill_opaque_writes_what_a_write_per_block_writes() {
        let registry = registry();
        let mut cells = NoiseCells::default();
        cells.read_blocks(&chunk(&registry, -64), -64, 128);
        for primed in [false, true] {
            for (top, low, high) in [
                (0, -40, 12),
                (0, -64, 63),
                (0, -16, -1),
                (0, 0, 0),
                (0, 5, 12),
                (40, -60, 40),
            ] {
                let (mut per_block, mut filled) = (chunk(&registry, top), chunk(&registry, top));
                if primed {
                    for chunk in [&mut per_block, &mut filled] {
                        chunk.prime_heightmaps(&HeightmapType::ALL).unwrap();
                    }
                }
                write_per_block(&mut per_block, 3, 5, low, high, STONE);
                Column::new(&mut filled, &mut cells, [3, 5], [-64, 63])
                    .fill_opaque(low, high, STONE)
                    .unwrap();
                assert_same(&per_block, &filled);
            }
        }
        // A write that changes nothing either way, and one the write bounds
        // clip, leave the same chunk.
        let (mut per_block, mut filled) = (chunk(&registry, 0), chunk(&registry, 0));
        write_per_block(&mut per_block, 0, 0, -70, -64, STONE);
        Column::new(&mut filled, &mut cells, [0, 0], [-64, 0])
            .fill_opaque(-70, -64, STONE)
            .unwrap();
        assert_same(&per_block, &filled);
        // Below the chunk: the run stops at the write bounds.
        assert_ne!(filled.block(0, -70, 0), STONE);
    }
}
