//! Icebergs of a chunk its carvers crossed, against `SurfaceExtensions.extendFrozenOcean`'s own draws.
use super::*;
use crate::{
    DATA_VERSION,
    registry::BlockRegistry,
    worldgen::{
        aquifer::AquiferError,
        carving::{CarvingBlocks, apply_carving_mask_shared},
        material_extensions::{ExtensionBlocks, ExtensionNoises},
        terrain::TerrainAquifer,
    },
};
use std::collections::BTreeSet;
use sunrise_core::{
    density::ConstantSampler,
    nbt::Tag,
    noise::{NanRange, Noise},
    position::ChunkPos,
    random::XoroshiroRandom,
};

const NAMES: [&str; 7] = [
    "minecraft:air",
    "minecraft:void_air",
    "minecraft:stone",
    "minecraft:water",
    "minecraft:packed_ice",
    "minecraft:snow_block",
    "minecraft:dirt",
];
const AIR: BlockStateId = BlockStateId(0);
const STONE: BlockStateId = BlockStateId(2);
const WATER: BlockStateId = BlockStateId(3);
const ICE: BlockStateId = BlockStateId(4);
const SNOW: BlockStateId = BlockStateId(5);
const SEA: i32 = 32;

#[derive(Clone, Copy)]
struct State(BlockStateId);
impl HeightmapState for State {
    fn is_air(self) -> bool {
        self.0.0 < 2
    }
    fn is_air_block(self) -> bool {
        self.0 == AIR
    }
    fn has_fluid(self) -> bool {
        self.0 == WATER
    }
    fn blocks_motion_in_heightmap(self) -> bool {
        self.0 >= STONE && self.0 != WATER
    }
    fn blocks_motion_in_heightmap_no_leaves(self) -> bool {
        self.blocks_motion_in_heightmap()
    }
}
struct Properties;
impl TerrainBlockStates for Properties {
    type State = State;
    fn heightmap_state(&self, id: BlockStateId) -> State {
        State(id)
    }
}
#[derive(Debug)]
struct Always(f32);
impl Noise for Always {
    fn range(&self) -> Result<[f32; 2], NanRange> {
        Ok([self.0; 2])
    }
    fn get2(&self, _: f64, _: f64) -> f32 {
        self.0
    }
    fn get3(&self, _: f64, _: f64, _: f64) -> f32 {
        self.0
    }
}
struct FrozenSurface;
impl MaterialSurfaceQueries for FrozenSurface {
    fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
        1
    }
    fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
        0.
    }
    fn biome(&mut self, _: BlockPos) -> Result<Option<Arc<str>>, MaterialRuleError> {
        Ok(Some(Arc::from("minecraft:frozen_ocean")))
    }
    fn melts_frozen_ocean(
        &mut self,
        _: &str,
        _: BlockPos,
        _: i32,
    ) -> Result<bool, MaterialRuleError> {
        Ok(false)
    }
}
struct Sea;
impl TerrainAquifer for Sea {
    fn compute_substance(
        &mut self,
        _: &mut SamplerContext,
        [_, y, _]: [i32; 3],
        _: f64,
    ) -> Result<Option<BlockStateId>, AquiferError> {
        Ok(Some(if y < SEA { WATER } else { AIR }))
    }
    fn should_schedule_fluid_update(&self) -> bool {
        false
    }
}
fn registry() -> BlockRegistry {
    let states = NAMES.map(|name| Tag::compound([("id", Tag::String(name.into()))]));
    let defaults = NAMES.iter().zip(0..);
    BlockRegistry::from_nbt(&Tag::compound([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        ("states", Tag::List(states.to_vec())),
        (
            "defaults",
            Tag::Compound(
                defaults
                    .map(|(name, id)| ((*name).into(), Tag::Int(id)))
                    .collect(),
            ),
        ),
    ]))
    .unwrap()
}

/// The columns are 26.4's loop run over the same blocks with its own `XoroshiroRandomSource(26)`,
/// from y 61 down to -8. The carvers flood a shelf and the sea bed of the first one, and cross
/// cells that were water and air already.
#[test]
fn icebergs_draw_for_the_cells_a_carver_flooded_and_leave_them_alone() {
    let registry = registry();
    let mut chunk =
        TerrainChunk::new(ChunkPos::new(0, 0), -64, 128, &registry, Properties).unwrap();
    for (x, z) in (0..16).flat_map(|x| (0..16).map(move |z| (x, z))) {
        for y in -64..SEA {
            let solid = y <= 10 || (18..=24).contains(&y);
            let state = if solid { STONE } else { WATER };
            chunk.set_block_raw(x, y, z, state).unwrap();
        }
    }
    let mut cells = NoiseCells::default();
    cells.read_blocks(&chunk, -64, 128);
    let mut mask = CarvingMask::new(-63, 56).unwrap();
    for y in (6..=9).chain(20..=22).chain(28..=29).chain(40..=41) {
        mask.carve(3, y, 5).unwrap();
    }
    let noise = |value| -> Arc<dyn Noise> { Arc::new(Always(value)) };
    let root = XoroshiroRandom::new(26).fork_positional();
    let extensions = MaterialExtensions::new(
        root,
        ExtensionBlocks {
            water: WATER,
            packed_ice: ICE,
            snow: SNOW,
        },
        ExtensionNoises {
            badlands_surface: noise(0.),
            badlands_pillar: noise(0.),
            badlands_roof: noise(0.),
            iceberg_surface: noise(1.),
            iceberg_pillar: noise(1.),
            iceberg_roof: noise(0.25),
        },
        SEA,
    );
    let generation = WorldGenerationContext::new(-64, 128, SEA);
    let rule = MaterialRule::Block(STONE);
    let mut density_context = SamplerContext::cached();
    let mut shared = None;
    let mut oceans = FrozenOceans::default();
    build_surface_shared::<XoroshiroRandom, _, _>(
        &mut chunk,
        &rule,
        &mut shared,
        SurfaceInputs {
            generation,
            noise_volume: DensityVolume::new([16, 128, 16], [0, -64, 0], [1; 3]).unwrap(),
            root,
            surface: FrozenSurface,
            preliminary_surface: Arc::new(ConstantSampler(0.)),
            density_context: &mut density_context,
            write_min_y: -64,
            write_max_y: 63,
        },
        &mut cells,
        Some(&mut oceans),
        &extensions,
    )
    .unwrap();
    assert_eq!(chunk.block(9, 40, 12), AIR, "no iceberg before the carving");
    apply_carving_mask_shared(
        &mut chunk,
        &mask,
        &rule,
        &mut shared,
        TopMaterialInputs {
            generation,
            root,
            surface: FrozenSurface,
            preliminary_surface: Arc::new(ConstantSampler(0.)),
            density_context: &mut density_context,
        },
        &cells,
        &mut Sea,
        &CarvingBlocks::from_registry(&registry, &BTreeSet::new()).unwrap(),
    )
    .unwrap();
    extend_frozen_oceans(
        &mut chunk,
        &oceans,
        &mask,
        &mut cells,
        FrozenSurface,
        [-64, 63],
        &extensions,
    )
    .unwrap();
    let column = |x, z| -> String {
        let letter = |y| match chunk.block(x, y, z) {
            AIR => 'a',
            STONE => 's',
            WATER => 'w',
            ICE => 'i',
            SNOW => 'n',
            state => panic!("{state:?} at {x} {y} {z}"),
        };
        (-8..=61).rev().map(letter).collect()
    };
    assert_eq!(
        column(3, 5),
        "annaiiiiiiiiiiiaiiiiaaiiiiiiiiiwwwiwwsswwwssiiiiiiiswwwwssssssssssssss"
    );
    assert_eq!(
        column(9, 12),
        "anniiiiaiiiiiiiiiiiiiiiiiiiiiiiiiwiiisssssssiiiwwiisssssssssssssssssss"
    );
}
