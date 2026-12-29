use super::env_witness_tests::clocks_at;
use super::*;
use crate::mobs::spawn_rules::SpawnLevel as _;
use sunrise_world::level::PrecipitationKind;
use sunrise_world::level::weather::PrecipitationReads as _;

/// An Overworld whose desert melts snow golems, as vanilla's biome file has it.
fn desert_melts_env() -> &'static Environment {
    use sunrise_assets::resource_source::{Resource, ResourceSource};
    static ENV: std::sync::OnceLock<Environment> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let files = [
            (
                "data/minecraft/dimension_type/overworld.json",
                r#"{"has_skylight": true, "has_ceiling": false, "attributes": {}}"#,
            ),
            (
                "data/minecraft/worldgen/biome/desert.json",
                r#"{"attributes": {"minecraft:gameplay/snow_golem_melts": true}}"#,
            ),
            (
                "data/minecraft/worldgen/biome/plains.json",
                r#"{"attributes": {}}"#,
            ),
        ];
        let files =
            files.map(|(path, text)| (path.to_owned(), Resource::bytes(text.as_bytes().to_vec())));
        let files = ResourceSource::indexed(std::collections::BTreeMap::from(files));
        Environment::load_dimension(&files, "overworld").unwrap()
    })
}

/// One desert block in a plains quart: every biome read of a mob's level takes the block's own.
#[test]
#[ignore = "daily"]
fn a_mobs_level_reads_the_biome_stored_for_the_block() {
    let biomes = &TestResources::prepared().biomes;
    let plains = biomes.id("minecraft:plains");
    let desert = biomes.id("minecraft:desert");
    assert_ne!(plains, desert);
    with_prepared_built_test_world(
        &[],
        |world, _| {
            let mut chunk = crate::chunk::Chunk::empty(0, 0);
            for qx in 0..4 {
                for qz in 0..4 {
                    chunk.set_biome_cell(qx, (64 - chunk.min_y()) >> 2, qz, plains);
                }
            }
            chunk.set_biome(1, 65, 1, desert);
            world.chunks.insert((0, 0), std::sync::Arc::new(chunk));
        },
        |w, _| {
            let cursor = w.world.chunk_cursor(0, 0);
            let melts = attribute("gameplay/snow_golem_melts").expect("a registered attribute");
            for chunk_cursor in [None, Some(&cursor)] {
                let mut level = w.clone();
                level.chunk_cursor = chunk_cursor;
                level.env = MobEnv::from_inputs(EnvInputs {
                    environment: desert_melts_env(),
                    rain: 0.0,
                    thunder: 0.0,
                    clocks: clocks_at(6000),
                    dim: DimensionFacts::overworld(),
                });
                for (x, biome, temperature, precipitation) in [
                    (1, desert, 2.0, PrecipitationKind::None),
                    (2, plains, 0.8, PrecipitationKind::Rain),
                ] {
                    let hot = biome == desert;
                    assert_eq!(level.biome_at(x, 65, 1), Some(biome));
                    assert_eq!(level.temperature(x, 65, 1), temperature);
                    assert_eq!(
                        level.biome_precipitation(BlockPos::new(x, 65, 1)),
                        precipitation
                    );
                    assert_eq!(
                        level.biome_tag("minecraft:spawns_gold_rabbits", x, 65, 1),
                        hot
                    );
                    let at = Vec3::new(f64::from(x) + 0.5, 65.0, 1.5);
                    assert_eq!(level.env_bool(melts, at).unwrap_or(false), hot);
                }
                assert_eq!(level.biome_at(64, 65, 1), None);
            }
        },
    );
}
