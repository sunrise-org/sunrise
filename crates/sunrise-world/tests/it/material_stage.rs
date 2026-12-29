use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use sunrise_core::{
    density::{
        CachingDensitySampler, ConstantSampler, ContextBoundSampler, DensitySampler, SampleError,
        SamplerContext, WorldField, WorldFields,
    },
    noise::{DensityVolume, NanRange, Noise},
    position::{BlockPos, ChunkPos},
    random::{RandomSource, XoroshiroRandom},
};
use {
    sunrise_core::nbt::Tag,
    sunrise_world::{
        DATA_VERSION,
        heightmap::HeightmapState,
        registry::{BlockRegistry, BlockStateId},
        worldgen::{
            anchor::WorldGenerationContext,
            aquifer::AquiferError,
            material_condition::{
                MaterialCondition, MaterialRule, MaterialRuleError, MaterialSurfaceQueries,
            },
            material_extensions::{ExtensionBlocks, ExtensionNoises, MaterialExtensions},
            material_stage::{
                SurfaceInputs, TopMaterialInputs, build_surface, build_surface_shared, top_material,
            },
            noise_cells::NoiseCells,
            terrain::{TerrainAquifer, TerrainBlockStates, TerrainChunk, fill_noise_with_scratch},
        },
    },
};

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
#[derive(Debug)]
struct Zero;
impl Noise for Zero {
    fn range(&self) -> Result<[f32; 2], NanRange> {
        Ok([0.; 2])
    }
    fn get2(&self, _: f64, _: f64) -> f32 {
        0.
    }
    fn get3(&self, _: f64, _: f64, _: f64) -> f32 {
        0.
    }
}
struct Surface {
    calls: usize,
    fail_at: Option<usize>,
}
impl MaterialSurfaceQueries for Surface {
    fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
        1
    }
    fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
        0.
    }
    fn biome(&mut self, _: BlockPos) -> Result<Option<Arc<str>>, MaterialRuleError> {
        self.calls += 1;
        if self.fail_at == Some(self.calls) {
            Err(MaterialRuleError::MissingBiome)
        } else {
            Ok(Some(Arc::from("minecraft:plains")))
        }
    }
}
#[derive(Debug)]
struct Count(Arc<AtomicUsize>);
impl DensitySampler for Count {
    fn sample_value(&self, _: &mut SamplerContext, _: [i32; 3]) -> Result<f32, SampleError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(42.)
    }
}
#[derive(Debug)]
struct Fails;
impl DensitySampler for Fails {
    fn sample_value(&self, _: &mut SamplerContext, _: [i32; 3]) -> Result<f32, SampleError> {
        Err(SampleError::RecursiveCache)
    }
}
fn registry() -> BlockRegistry {
    let names = [
        "minecraft:air",
        "minecraft:void_air",
        "minecraft:stone",
        "minecraft:water",
    ];
    BlockRegistry::from_nbt(&Tag::compound([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        (
            "states",
            Tag::List(
                names
                    .iter()
                    .map(|name| Tag::compound([("id", Tag::String((*name).into()))]))
                    .collect(),
            ),
        ),
        (
            "defaults",
            Tag::Compound(
                names
                    .iter()
                    .enumerate()
                    .map(|(id, name)| ((*name).into(), Tag::Int(id as i32)))
                    .collect(),
            ),
        ),
    ]))
    .unwrap()
}

fn extensions() -> MaterialExtensions<<XoroshiroRandom as RandomSource>::Positional> {
    MaterialExtensions::new(
        XoroshiroRandom::new(0).fork_positional(),
        ExtensionBlocks {
            water: BlockStateId(3),
            packed_ice: BlockStateId(2),
            snow: BlockStateId(2),
        },
        ExtensionNoises {
            badlands_surface: Arc::new(Zero),
            badlands_pillar: Arc::new(Zero),
            badlands_roof: Arc::new(Zero),
            iceberg_surface: Arc::new(Zero),
            iceberg_pillar: Arc::new(Zero),
            iceberg_roof: Arc::new(Zero),
        },
        8,
    )
}
fn inputs<'a>(
    surface: &'a mut Surface,
    density_context: &'a mut SamplerContext,
) -> SurfaceInputs<'a, XoroshiroRandom, &'a mut Surface> {
    SurfaceInputs {
        generation: WorldGenerationContext::new(0, 16, 8),
        noise_volume: DensityVolume::new([16; 3], [0; 3], [1; 3]).unwrap(),
        root: XoroshiroRandom::new(0).fork_positional(),
        surface,
        preliminary_surface: Arc::new(ConstantSampler(0.)),
        density_context,
        write_min_y: 0,
        write_max_y: 15,
    }
}

/// Water below y 8 but for a barrier at y 3 to 5 of the column at 0 0.
struct Barrier;
impl TerrainAquifer for Barrier {
    fn compute_substance(
        &mut self,
        _: &mut SamplerContext,
        [x, y, z]: [i32; 3],
        _: f64,
    ) -> Result<Option<BlockStateId>, AquiferError> {
        Ok(if [x, z] == [0, 0] && (3..=5).contains(&y) {
            None
        } else {
            Some(BlockStateId(if y < 8 { 3 } else { 0 }))
        })
    }
    fn should_schedule_fluid_update(&self) -> bool {
        false
    }
}

#[test]
fn an_aquifer_barrier_gets_the_rules_block() {
    let registry = registry();
    let mut chunk = TerrainChunk::new(ChunkPos::new(0, 0), 0, 16, &registry, Properties).unwrap();
    let mut context = SamplerContext::cached();
    let mut cells = NoiseCells::default();
    fill_noise_with_scratch(
        &mut chunk,
        DensityVolume::new([16; 3], [0; 3], [1; 3]).unwrap(),
        &ConstantSampler(-0.5),
        &mut context,
        &mut Barrier,
        None,
        &mut Vec::new(),
        Some(&mut cells),
    )
    .unwrap();
    let mut surface = Surface {
        calls: 0,
        fail_at: None,
    };
    build_surface_shared(
        &mut chunk,
        &MaterialRule::Block(BlockStateId(2)),
        &mut None,
        inputs(&mut surface, &mut context),
        &mut cells,
        None,
        &extensions(),
    )
    .unwrap();
    let column = |x| -> [u32; 9] { std::array::from_fn(|y| chunk.block(x, y as i32, 0).0) };
    assert_eq!(column(0), [3, 3, 3, 2, 2, 2, 3, 3, 0]);
    assert_eq!(column(1), [3, 3, 3, 3, 3, 3, 3, 3, 0]);
}

#[test]
fn blocks_the_rule_has_no_answer_for_stay() {
    let registry = registry();
    let mut chunk = TerrainChunk::new(ChunkPos::new(0, 0), 0, 16, &registry, Properties).unwrap();
    chunk.set_block_raw(0, 5, 0, BlockStateId(2)).unwrap();
    let mut surface = Surface {
        calls: 0,
        fail_at: None,
    };
    build_surface(
        &mut chunk,
        MaterialRule::Condition {
            if_true: MaterialCondition::Biome(vec!["minecraft:desert".to_owned()]),
            then_run: Box::new(MaterialRule::Block(BlockStateId(3))),
        },
        inputs(&mut surface, &mut SamplerContext::cached()),
        &extensions(),
    )
    .unwrap();
    assert_eq!(chunk.block(0, 5, 0), BlockStateId(2));
}

/// Answers whole volumes only, so a read outside the sampled volume fails.
#[derive(Debug)]
struct VolumesOnly;
impl DensitySampler for VolumesOnly {
    fn sample_value(&self, _: &mut SamplerContext, _: [i32; 3]) -> Result<f32, SampleError> {
        Err(SampleError::RecursiveCache)
    }
    fn sample_volume(
        &self,
        _: &mut SamplerContext,
        buffer: &mut [f32],
        _: DensityVolume,
    ) -> Result<(), SampleError> {
        buffer.fill(0.);
        Ok(())
    }
}

#[test]
fn vein_densities_are_sampled_up_to_the_highest_column() {
    let registry = registry();
    let mut chunk = TerrainChunk::new(ChunkPos::new(0, 0), 0, 48, &registry, Properties).unwrap();
    // The last column is not the highest one.
    for (x, z, y) in [(0, 0, 40), (15, 15, 2)] {
        chunk.set_block_raw(x, y, z, BlockStateId(2)).unwrap();
    }
    let sampler: Arc<dyn DensitySampler> = Arc::new(VolumesOnly);
    let mut surface = Surface {
        calls: 0,
        fail_at: None,
    };
    build_surface(
        &mut chunk,
        MaterialRule::OreVein {
            ore: BlockStateId(3),
            raw_ore: BlockStateId(3),
            filler: BlockStateId(3),
            raw_ore_chance: 0.5,
            density: sampler.clone(),
            richness: sampler.clone(),
            filler_gap: sampler,
            positive_y: [0, 47],
        },
        SurfaceInputs {
            generation: WorldGenerationContext::new(0, 48, 8),
            noise_volume: DensityVolume::new([16, 48, 16], [0; 3], [1; 3]).unwrap(),
            write_max_y: 47,
            ..inputs(&mut surface, &mut SamplerContext::cached())
        },
        &extensions(),
    )
    .unwrap();
}

#[test]
fn density_context_survives_success_binding_failure_and_partial_chunk_failure() {
    let registry = registry();
    for scenario in 0..3 {
        let mut chunk =
            TerrainChunk::new(ChunkPos::new(0, 0), 0, 16, &registry, Properties).unwrap();
        chunk.set_block_raw(0, 5, 0, BlockStateId(2)).unwrap();
        chunk.set_block_raw(0, 5, 1, BlockStateId(2)).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let cached = CachingDensitySampler::new(0, Arc::new(Count(count.clone()))).unwrap();
        let mut context = SamplerContext::cached().with_world_fields(
            WorldFields::default()
                .with_field(WorldField::BlendOffset, Arc::new(ConstantSampler(73.))),
        );
        assert_eq!(cached.sample_value(&mut context, [100, 2, 3]).unwrap(), 42.);
        let root = XoroshiroRandom::new(0).fork_positional();
        let extensions = extensions();
        let mut surface = Surface {
            calls: 0,
            fail_at: (scenario == 1).then_some(2),
        };
        let rule = if scenario == 2 {
            MaterialRule::OreVein {
                ore: BlockStateId(2),
                raw_ore: BlockStateId(2),
                filler: BlockStateId(2),
                raw_ore_chance: 0.5,
                density: Arc::new(Fails),
                richness: Arc::new(ConstantSampler(1.)),
                filler_gap: Arc::new(ConstantSampler(-1.)),
                positive_y: [i32::MIN, i32::MAX],
            }
        } else {
            MaterialRule::Block(BlockStateId(3))
        };
        let result = build_surface(
            &mut chunk,
            rule,
            SurfaceInputs::<XoroshiroRandom, _> {
                generation: WorldGenerationContext::new(0, 16, 8),
                noise_volume: DensityVolume::new([16; 3], [0; 3], [1; 3]).unwrap(),
                root,
                surface: &mut surface,
                preliminary_surface: Arc::new(ConstantSampler(0.)),
                density_context: &mut context,
                write_min_y: 0,
                write_max_y: 15,
            },
            &extensions,
        );
        assert_eq!(result.is_ok(), scenario == 0);
        assert_eq!(cached.sample_value(&mut context, [100, 2, 3]).unwrap(), 42.);
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "the caller's cache was lost"
        );
        assert_eq!(
            ContextBoundSampler::new(WorldField::BlendOffset)
                .sample_value(&mut context, [0; 3])
                .unwrap(),
            73.
        );
        assert_eq!(
            chunk.block(0, 5, 0),
            BlockStateId(if scenario == 2 { 2 } else { 3 })
        );
        assert_eq!(
            chunk.block(0, 5, 1),
            BlockStateId(if scenario == 0 { 3 } else { 2 })
        );
        assert_eq!(chunk.postprocessing()[0].len(), [2, 1, 0][scenario]);
        assert_eq!(surface.calls, [256, 2, 0][scenario]);
    }
}

#[test]
fn top_material_retains_context_on_failure_and_ignores_possible_biome_shortcuts() {
    struct Restricted(Surface);
    impl MaterialSurfaceQueries for Restricted {
        fn possible_biomes(&self) -> Option<std::collections::BTreeSet<String>> {
            Some(std::collections::BTreeSet::new())
        }
        fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
            1
        }
        fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
            0.
        }
        fn biome(&mut self, p: BlockPos) -> Result<Option<Arc<str>>, MaterialRuleError> {
            self.0.biome(p)
        }
    }
    let registry = registry();
    for fail in [false, true] {
        let mut chunk =
            TerrainChunk::new(ChunkPos::new(0, 0), 0, 16, &registry, Properties).unwrap();
        chunk.set_block_raw(0, 5, 0, BlockStateId(2)).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let cached = CachingDensitySampler::new(0, Arc::new(Count(count.clone()))).unwrap();
        let mut context = SamplerContext::cached().with_world_fields(
            WorldFields::default()
                .with_field(WorldField::BlendOffset, Arc::new(ConstantSampler(73.))),
        );
        assert_eq!(cached.sample_value(&mut context, [100, 2, 3]).unwrap(), 42.);
        let mut surface = Restricted(Surface {
            calls: 0,
            fail_at: fail.then_some(1),
        });
        let rule = MaterialRule::Condition {
            if_true: MaterialCondition::Biome(vec!["minecraft:plains".to_owned()]),
            then_run: Box::new(MaterialRule::Block(BlockStateId(3))),
        };
        let result = top_material(
            &mut chunk,
            rule,
            TopMaterialInputs::<XoroshiroRandom, _> {
                generation: WorldGenerationContext::new(0, 16, 8),
                root: XoroshiroRandom::new(0).fork_positional(),
                surface: &mut surface,
                preliminary_surface: Arc::new(ConstantSampler(0.)),
                density_context: &mut context,
            },
            BlockPos::new(0, 5, 0),
            true,
        );
        if fail {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), Some(BlockStateId(3)));
        }
        assert_eq!(surface.0.calls, 1);
        assert_eq!(cached.sample_value(&mut context, [100, 2, 3]).unwrap(), 42.);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(
            ContextBoundSampler::new(WorldField::BlendOffset)
                .sample_value(&mut context, [0; 3])
                .unwrap(),
            73.
        );
        assert_eq!(chunk.block(0, 5, 0), BlockStateId(2));
        assert!(chunk.postprocessing()[0].is_empty());
    }
}
