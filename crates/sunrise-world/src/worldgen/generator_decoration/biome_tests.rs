//! The biomes a decorating region reads, and the end of an upgrading chunk's FEATURES step.
use super::{survival_part_tests::with_region, tests::registry, *};
use crate::{retrogen::RetroGen, worldgen::biome_chunk::BlockBiomes};
use sunrise_core::paletted::{PalettedContainer, Strategy};

/// The biome all of the region's chunk at `x, z` has but its lowest north-west block, which has
/// biome `10 + own`; only the palette still lists that one in the chunk at 0, 1.
fn own(x: i32, z: i32) -> u32 {
    (z * 3 + x + 4) as u32
}
fn stored(position: ChunkPos) -> Arc<BlockBiomes> {
    let own = own(position.x, position.z);
    let mut sections = vec![PalettedContainer::new(Strategy::biomes(16), own); 8];
    sections[0].set(0, 10 + own);
    if (position.x, position.z) == (0, 1) {
        sections[0].set(0, own);
    }
    Arc::new(BlockBiomes {
        position,
        min_y: -64,
        sections,
    })
}
fn with_biomes(test: impl FnOnce(&mut World<'_>)) {
    with_region(registry(), None, None, |world| {
        let biomes = world.region.chunks().map(|c| stored(c.position()));
        let biomes: Vec<_> = biomes.collect();
        // Any order: the region matches them by position.
        let biomes = biomes.into_iter().rev().collect();
        world.region.set_block_biomes(biomes).unwrap();
        test(world);
    });
}

#[test]
fn a_biome_read_across_a_chunk_border_is_the_neighbours_stored_block() {
    with_biomes(|world| {
        for ([x, y, z], expected) in [
            ([15, -64, 0], own(0, 0)),
            ([16, -64, 0], 10 + own(1, 0)),
            ([17, -64, 0], own(1, 0)),
            ([16, -63, 0], own(1, 0)),
            ([16, i32::MIN, 0], 10 + own(1, 0)),
            ([16, i32::MAX, 0], own(1, 0)),
            ([-1, 0, -1], own(-1, -1)),
            ([-16, -64, -16], 10 + own(-1, -1)),
            ([0, -64, 16], own(0, 1)),
        ] {
            let biome = world.biome_identity([x, y, z]).unwrap();
            assert_eq!(biome, BiomeId(expected), "{x} {y} {z}");
        }
        assert!(world.biome_identity([32, -64, 0]).is_err());

        let neighbour = world.region.chunk_mut(1, 0).unwrap();
        neighbour.set_generation_stage(PreLightChunkStage::NoiseBiomes);
        assert!(world.biome_identity([16, -64, 0]).is_err());
    });
}

#[test]
fn a_chunks_possible_biomes_are_its_palettes() {
    with_biomes(|world| {
        for (x, z) in [(0, 0), (1, 0), (0, 1)] {
            let biomes = world.chunk_biomes(ChunkPos::new(x, z)).unwrap();
            assert_eq!(biomes, [own(x, z), 10 + own(x, z)].map(BiomeId));
        }
        assert!(world.chunk_biomes(ChunkPos::new(2, 0)).is_err());
    });
}

#[test]
fn features_complete_an_upgrade_that_targets_them_or_reruns_nothing_later() {
    with_biomes(|world| {
        let chunk = world.region.chunk_mut(0, 0).unwrap();
        for (target, rerun, upgrading) in [
            (ChunkStatus::Features, vec![ChunkStatus::Features], false),
            (ChunkStatus::Full, vec![ChunkStatus::Biomes], false),
            (ChunkStatus::Full, vec![ChunkStatus::Light], true),
        ] {
            chunk.set_generation_stage(PreLightChunkStage::Terrain);
            chunk.set_retrogen(Some(
                RetroGen::new(target, rerun, true, Vec::new()).unwrap(),
            ));
            complete_features(chunk);
            assert_eq!(chunk.generation_stage(), PreLightChunkStage::Features);
            assert_eq!(chunk.is_upgrading(), upgrading, "{target:?}");
        }
    });
}
