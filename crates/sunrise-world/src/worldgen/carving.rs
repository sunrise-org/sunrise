//! Apply ordered carving-mask intervals to pre-lighting terrain.
use super::{
    material_condition::{
        CompiledSurfaceRule, MaterialConditions, MaterialDensitySources, MaterialRule,
        MaterialSurfaceQueries,
    },
    material_stage::{SurfaceError, TopMaterialInputs},
    noise_cells::{NoiseCell, NoiseCells, ceiling_below},
    terrain::{TerrainAquifer, TerrainBlockStates, TerrainChunk, TerrainError},
};
use crate::{
    heightmap::HeightmapState,
    registry::{BlockRegistry, BlockStateId},
};
use std::collections::BTreeSet;
use sunrise_core::{
    carving::CarvingMask, density::SamplerContext, noise::DensityVolume, position::BlockPos,
    random::RandomSource,
};

/// Per-state predicates resolved once from the world's block registry and
/// `minecraft:uncarvable` tag. Keep these bound to the same registry as the chunk.
pub struct CarvingBlocks {
    flags: Vec<u8>,
}
impl CarvingBlocks {
    const UNCARVABLE: u8 = 1;
    const DIRT: u8 = 2;
    pub fn from_registry(
        registry: &BlockRegistry,
        uncarvable: &BTreeSet<String>, // LOOKUP
    ) -> Result<Self, TerrainError> {
        // ORDER-FREE: sorted keys, error only
        for name in uncarvable
            .iter()
            .map(String::as_str)
            .chain(["minecraft:dirt"])
        {
            if registry.default_state(name).is_none() {
                return Err(TerrainError::InvalidState);
            }
        }
        let flags = (0..registry.len())
            .map(|index| {
                let name = &registry.state(BlockStateId(index as u32)).unwrap().name;
                let mut flags = 0;
                if uncarvable.contains(name) {
                    flags |= Self::UNCARVABLE;
                }
                if name == "minecraft:dirt" {
                    flags |= Self::DIRT;
                }
                flags
            })
            .collect();
        Ok(Self { flags })
    }
    fn flags(&self, state: BlockStateId) -> Result<u8, TerrainError> {
        self.flags
            .get(state.0 as usize)
            .copied()
            .ok_or(TerrainError::InvalidState)
    }
}

/// Carve terrain the chunk already holds, taking each of its solid blocks for the rule's.
/// The filter receives local X/Z and absolute Y of each carved cell, before any block or aquifer
/// lookup. Earlier writes, aquifer state and fluid postprocessing survive later errors.
pub fn apply_carving_mask<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    mask: &CarvingMask,
    rule: MaterialRule,
    inputs: TopMaterialInputs<'_, R, S>,
    aquifer: &mut (impl TerrainAquifer + ?Sized),
    blocks: &CarvingBlocks,
    filter: impl FnMut([i32; 3]) -> bool,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    let mut cells = NoiseCells::default();
    cells.read_blocks(chunk, chunk.min_y(), chunk.height() as usize);
    let mut mask = mask.clone();
    mask.retain(filter);
    apply_carving_mask_shared(
        chunk, &mask, &rule, &mut None, inputs, &cells, aquifer, blocks,
    )
}
/// Carve the solid cells of `mask` after the material rule gave them their blocks: the aquifer
/// decides what fills them, and a carved surface gives the dirt below it the rule's top block.
/// `shared` keeps the rule compiled for the chunks it serves (`MaterialConditions::add_shared_rule`).
pub fn apply_carving_mask_shared<
    R: RandomSource,
    S: MaterialSurfaceQueries,
    B: TerrainBlockStates,
>(
    chunk: &mut TerrainChunk<'_, B>,
    mask: &CarvingMask,
    rule: &MaterialRule,
    shared: &mut Option<CompiledSurfaceRule<R>>,
    inputs: TopMaterialInputs<'_, R, S>,
    cells: &NoiseCells,
    aquifer: &mut (impl TerrainAquifer + ?Sized),
    blocks: &CarvingBlocks,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    if mask.is_empty() {
        return Ok(());
    }
    // One worker serves the pass; only its 1x1x1 density bindings move.
    let TopMaterialInputs {
        generation,
        root,
        surface,
        preliminary_surface,
        density_context,
    } = inputs;
    let volume =
        DensityVolume::new([1; 3], [0; 3], [1; 3]).map_err(|_| SurfaceError::InvalidVolume)?;
    let sources = MaterialDensitySources::new(
        surface,
        volume,
        preliminary_surface,
        SamplerContext::default(),
    )?;
    let mut worker =
        MaterialConditions::<R, _>::with_possible_biomes(generation, root, sources, None);
    worker.adopt_shared_buffers(shared);
    let result = carve_columns(
        chunk,
        mask,
        rule,
        shared,
        &mut worker,
        density_context,
        cells,
        aquifer,
        blocks,
    );
    // On failure too: `shared` keeps the lent rule and the density storage.
    worker.finish_shared(shared);
    result
}
fn carve_columns<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    mask: &CarvingMask,
    rule: &MaterialRule,
    shared: &mut Option<CompiledSurfaceRule<R>>,
    worker: &mut MaterialConditions<R, MaterialDensitySources<S>>,
    density_context: &mut SamplerContext,
    cells: &NoiseCells,
    aquifer: &mut (impl TerrainAquifer + ?Sized),
    blocks: &CarvingBlocks,
) -> Result<(), SurfaceError>
where
    R::Positional: Clone,
{
    let rule = worker.add_shared_rule(rule, shared)?;
    // The lowest carved y of each column: runs come lowest first.
    let mut lowest = [[None; 16]; 16];
    for run in mask.columns() {
        lowest[run.x as usize][run.z as usize].get_or_insert(run.min_y);
    }
    for (lx, by_z) in (0..).zip(&lowest) {
        for (lz, &lowest) in (0..).zip(by_z) {
            if let Some(lowest) = lowest {
                carve_column(
                    chunk,
                    mask,
                    rule,
                    worker,
                    density_context,
                    cells,
                    aquifer,
                    blocks,
                    [lx, lz],
                    lowest,
                )?;
            }
        }
    }
    Ok(())
}
fn carve_column<R: RandomSource, S: MaterialSurfaceQueries, B: TerrainBlockStates>(
    chunk: &mut TerrainChunk<'_, B>,
    mask: &CarvingMask,
    rule: usize,
    worker: &mut MaterialConditions<R, MaterialDensitySources<S>>,
    density_context: &mut SamplerContext,
    cells: &NoiseCells,
    aquifer: &mut (impl TerrainAquifer + ?Sized),
    blocks: &CarvingBlocks,
    [lx, lz]: [i32; 2],
    lowest: i32,
) -> Result<(), SurfaceError> {
    let x = chunk.position().x.wrapping_shl(4).wrapping_add(lx);
    let z = chunk.position().z.wrapping_shl(4).wrapping_add(lz);
    let column = cells.column(lx, lz);
    let mut above = 0;
    let mut water = i32::MIN;
    let mut carved_top = false;
    for (index, &cell) in column.iter().enumerate().rev() {
        let y = cells.min_y() + index as i32;
        if y < lowest && !carved_top {
            break;
        }
        let carved = mask.is_carved(lx, y, lz);
        match cell {
            NoiseCell::Air => {
                above = 0;
                water = i32::MIN;
                carved_top &= carved;
                continue;
            }
            NoiseCell::Fluid => {
                if water == i32::MIN {
                    water = y + 1;
                }
                carved_top &= carved;
                continue;
            }
            NoiseCell::Solid => above += 1,
        }
        let block = chunk.block(x, y, z);
        let flags = blocks.flags(block)?;
        if carved
            && flags & CarvingBlocks::UNCARVABLE == 0
            && let Some(state) = aquifer
                .compute_substance(density_context, [x, y, z], 0.)
                .map_err(TerrainError::from)?
        {
            carved_top |= above == 1;
            if chunk.block_properties(block).has_fluid() {
                chunk.unmark_postprocessing(x, y, z);
            }
            chunk.set_block_worldgen(x, y, z, state)?;
            if aquifer.should_schedule_fluid_update() && chunk.block_properties(state).has_fluid() {
                chunk.mark_postprocessing(x, y, z);
            }
            continue;
        }
        if std::mem::take(&mut carved_top) && flags & CarvingBlocks::DIRT != 0 {
            let [gx, gz] = cells.gradient(lx, lz);
            worker.retarget_surface_densities([x, y, z])?;
            worker.update_xz(x, z, gx, gz);
            worker.update_y(1, index as i32 - ceiling_below(column, index) + 1, water, y);
            if let Some(top) = worker.try_apply(rule, BlockPos::new(x, y, z))? {
                chunk.set_block_worldgen(x, y, z, top)?;
                if chunk.block_properties(top).has_fluid() {
                    chunk.mark_postprocessing(x, y, z);
                }
            }
        }
    }
    Ok(())
}
