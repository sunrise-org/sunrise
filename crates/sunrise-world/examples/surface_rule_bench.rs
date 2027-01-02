//! Surface-rule benchmark, no mods loaded: a vanilla sequence (stone_depth,
//! noise_threshold, vertical_gradient, y_above, water, steep, hole,
//! above_preliminary_surface, bandlands, block) applied over chunk columns.
//! Prints ns per position and a checksum so runs are comparable.
//! Run: cargo run --release -p sunrise-world --example surface_rule_bench
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Instant,
};
use sunrise_core::{
    nbt::Tag,
    noise::{NanRange, Noise},
    position::BlockPos,
    random::{LegacyRandom, RandomSource},
};
use sunrise_world::{
    DATA_VERSION,
    registry::{BlockRegistry, BlockStateId, BlockStateJsonCodec},
    worldgen::{
        anchor::WorldGenerationContext,
        density::DensityRegistry,
        material_condition::{
            MaterialConditionRegistry, MaterialConditions, MaterialRuleLibrary,
            MaterialSurfaceQueries,
        },
    },
};

#[derive(Debug)]
struct BenchNoise {
    offset: f32,
}

impl Noise for BenchNoise {
    fn range(&self) -> Result<[f32; 2], NanRange> {
        Ok([-0.5, 0.5])
    }

    fn get2(&self, x: f64, z: f64) -> f32 {
        (((x + z) * 0.0625) as f32).sin() * 0.5 + self.offset
    }

    fn get3(&self, x: f64, y: f64, z: f64) -> f32 {
        (((x + z + y * 0.25) * 0.0625) as f32).sin() * 0.5 + self.offset
    }
}

struct BenchSurface {
    densities: usize,
}

impl MaterialSurfaceQueries for BenchSurface {
    fn preliminary_surface(
        &mut self,
        position: BlockPos,
    ) -> Result<f32, sunrise_world::worldgen::material_condition::MaterialRuleError> {
        let x = position.x as f32;
        let z = position.z as f32;
        Ok(64.0 + x * 0.5 - z * 0.25 + ((x * 0.128).sin() * 4.0))
    }

    fn biome(
        &mut self,
        _: BlockPos,
    ) -> Result<Option<Arc<str>>, sunrise_world::worldgen::material_condition::MaterialRuleError>
    {
        Ok(Some(Arc::from("minecraft:plains")))
    }

    fn bind_noise(
        &mut self,
        name: &str,
    ) -> Result<Arc<dyn Noise>, sunrise_world::worldgen::DecodeError> {
        let offset = match name {
            "minecraft:surface" => 0.0,
            other => (other.len() as f32) * 0.001,
        };
        Ok(Arc::new(BenchNoise { offset }))
    }

    fn bind_density(
        &mut self,
        _: Arc<dyn sunrise_core::density::DensitySampler>,
        _: bool,
    ) -> Result<usize, sunrise_world::worldgen::DecodeError> {
        let index = self.densities;
        self.densities += 1;
        Ok(index)
    }

    fn bound_densities(&self) -> usize {
        self.densities
    }

    fn density(
        &mut self,
        index: usize,
        position: BlockPos,
    ) -> Result<f32, sunrise_world::worldgen::material_condition::MaterialRuleError> {
        Ok((index as f32) * 0.125 + (position.y as f32) * 0.01)
    }

    fn surface_depth(&mut self, x: i32, z: i32) -> i32 {
        (x.wrapping_mul(3).wrapping_add(z)).rem_euclid(5)
    }

    fn surface_secondary(&mut self, x: i32, z: i32) -> f64 {
        (((x.wrapping_mul(3).wrapping_add(z)) % 7) as f64) / 7.0 - 0.5
    }

    fn band(
        &mut self,
        _: BlockPos,
    ) -> Result<BlockStateId, sunrise_world::worldgen::material_condition::MaterialRuleError> {
        Ok(BlockStateId(1))
    }
}

const SURFACE_RULE: &str = r#"{
    "type": "minecraft:sequence",
    "sequence": [
        {"type":"minecraft:condition","if_true":{"type":"minecraft:hole"},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:steep"},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:stone_depth","offset":0,"surface_type":"floor","add_surface_depth":false,"secondary_depth_range":0},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:noise_threshold","noise":"minecraft:surface","min_threshold":-0.25,"max_threshold":0.25},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:vertical_gradient","random_name":"minecraft:surface","true_at_and_below":{"absolute":-60},"false_at_and_above":{"absolute":-40}},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:y_above","anchor":{"absolute":60},"surface_depth_multiplier":0,"add_stone_depth":false},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:water","offset":0,"surface_depth_multiplier":0,"add_stone_depth":false},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:condition","if_true":{"type":"minecraft:above_preliminary_surface"},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},
        {"type":"minecraft:bandlands"},
        {"type":"minecraft:block","result_state":"minecraft:stone"}
    ]
}"#;

fn main() {
    let reps: usize = std::env::var("SURFACE_BENCH_REPS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(200);

    let registry = BlockRegistry::from_nbt(&Tag::compound([
        ("DataVersion", Tag::Int(DATA_VERSION)),
        (
            "states",
            Tag::List(vec![
                Tag::compound([("id", Tag::String("minecraft:stone".into()))]),
                Tag::compound([("id", Tag::String("minecraft:dirt".into()))]),
            ]),
        ),
        (
            "defaults",
            Tag::compound([
                ("minecraft:stone", Tag::Int(0)),
                ("minecraft:dirt", Tag::Int(1)),
            ]),
        ),
    ]))
    .unwrap();
    let registry = Box::leak(Box::new(registry));
    let blocks = BlockStateJsonCodec::new(registry, BTreeSet::new()).unwrap();
    let conditions = MaterialConditionRegistry::default();
    let definitions = BTreeMap::from([("minecraft:surface".to_owned(), SURFACE_RULE.to_owned())]);
    let mut library = MaterialRuleLibrary::from_json(
        &definitions,
        &conditions,
        &blocks,
        DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
        0,
        false,
    )
    .unwrap();
    let rule = library.rule("minecraft:surface").unwrap();

    let mut random = LegacyRandom::new(0);
    let root = random.fork_positional();
    let mut worker = MaterialConditions::<LegacyRandom, _>::new(
        WorldGenerationContext::new(-64, 384, 63),
        root,
        BenchSurface { densities: 0 },
    );
    let rule_index = worker.add_rule(rule).unwrap();

    let run = |worker: &mut MaterialConditions<LegacyRandom, BenchSurface>| -> u64 {
        let mut checksum = 0u64;
        for x in 0..16 {
            for z in 0..16 {
                worker.update_xz(x, z, x - 8, 8 - z);
                for y in -64..320 {
                    let stone_above = (70 - y).clamp(0, 64);
                    let stone_below = (y - 60).max(0);
                    worker.update_y(stone_above, stone_below, 63, y);
                    let placed = worker
                        .try_apply(rule_index, BlockPos::new(x, y, z))
                        .unwrap();
                    checksum = checksum.wrapping_add(match placed {
                        Some(state) => u64::from(state.0) + 1,
                        None => 0,
                    });
                }
            }
        }
        checksum
    };

    let _ = run(&mut worker);

    let started = Instant::now();
    let mut checksum = 0u64;
    for _ in 0..reps {
        checksum = checksum.wrapping_add(run(&mut worker));
    }
    let elapsed = started.elapsed();
    let positions = (reps as u64) * 16 * 16 * 384;

    println!("positions={positions}");
    println!("elapsed_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
    println!(
        "ns_per_position={:.2}",
        elapsed.as_nanos() as f64 / positions as f64
    );
    println!("checksum={checksum}");
}
