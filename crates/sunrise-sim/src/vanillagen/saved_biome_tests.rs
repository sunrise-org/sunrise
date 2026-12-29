use super::*;
use crate::chunk::{BIOME_STRATEGY, NOISE_BIOME_STRATEGY};
use sunrise_core::prepared_test_support::WORLDGEN_INPUTS;
use sunrise_world::worldgen::biome::BiomeId;

fn open() -> (VanillaTerrain, Biomes) {
    let root = crate::prepared_test_root::prepared_root(&[WORLDGEN_INPUTS]);
    let assets = crate::assets::Assets::load(&root).expect("assets");
    let biomes = Biomes::load(&sunrise_assets::resource_source::ResourceRoot::directory(
        root.clone(),
    ))
    .expect("biomes");
    let item_data = crate::test_resources::item_data(
        &root,
        sunrise_world::native_load_context::DataLoadOrigin::ServerDataLoad,
    )
    .expect("item data");
    let terrain = VanillaTerrain::new(
        TerrainResources {
            data: None,
            dir: &root.join("worldgen"),
            registry: assets.registry,
            biomes: &biomes,
            item_data: &item_data,
        },
        12345,
    )
    .expect("terrain");
    (terrain, biomes)
}
/// The biome a feature reads at a block of the proto.
fn feature_biome(proto: &Proto, x: i32, y: i32, z: i32) -> BiomeId {
    let Some(VanillaProto::Ready(chunk)) = proto.downcast_ref::<VanillaProto>() else {
        panic!("a generated proto");
    };
    chunk.block_biomes().biome(x, y, z)
}

#[test]
#[ignore = "daily"]
fn restored_proto_keeps_saved_biomes_when_saved_again_and_finished() {
    let (terrain, biomes) = open();
    let mut worker = terrain.worker();
    let mut proto = terrain.proto(&mut worker, 0, 0).unwrap();
    let mut saved = terrain.saved_proto(&proto).expect("generated proto");
    let missing = biomes.saved_id("missing:proto_biome");
    let forest = biomes.id("minecraft:forest");
    let forest_block = |section: usize| section * 171;
    for (i, section) in saved.column.sections.iter_mut().enumerate() {
        let section = Arc::make_mut(section);
        section.biomes = PalettedContainer::new(BIOME_STRATEGY, u32::from(missing));
        section.biomes.set(forest_block(i), u32::from(forest));
    }
    let expected = saved.column.clone();
    let generated = feature_biome(&proto, 4, expected.min_y(), 0);
    terrain.restore_proto(&mut proto, saved);
    // Features read the saved forest, and the generated biome where the generator lacks the saved one.
    let forest_id = terrain.generator_data().biome_id("minecraft:forest");
    let min_y = expected.min_y();
    assert_eq!(Some(feature_biome(&proto, 0, min_y, 0)), forest_id);
    assert_eq!(feature_biome(&proto, 4, min_y, 0), generated);
    let resaved = terrain.saved_proto(&proto).expect("restored proto");
    let finished = terrain.finish(proto);
    for column in [&resaved.column, &finished] {
        for (index, (section, expected)) in
            column.sections.iter().zip(&expected.sections).enumerate()
        {
            assert!(section.biomes == expected.biomes, "section {index}");
        }
    }
    assert_eq!(
        biomes.saved_name(finished.biome(4, min_y, 0)),
        "missing:proto_biome"
    );
}

/// A proto saved at `terrain` holds its noise cells, the ones it was saved with after a reload,
/// and none from `features` on.
#[test]
#[ignore = "daily"]
fn a_proto_saves_its_noise_biomes_until_it_is_decorated() {
    let (terrain, biomes) = open();
    let mut worker = terrain.worker();
    let mut proto = terrain.proto(&mut worker, 3, -2).unwrap();
    let mut saved = terrain.saved_proto(&proto).expect("generated proto");
    let generated = saved.noise_biomes.clone().expect("noise biomes at terrain");
    assert_eq!(terrain.noise_biome_chunk(3, -2), Some(generated.clone()));
    let mut kept = generated.clone();
    kept.sections[0] = PalettedContainer::new(
        NOISE_BIOME_STRATEGY,
        u32::from(biomes.id("minecraft:the_end")),
    );
    assert_ne!(kept, generated);
    saved.noise_biomes = Some(kept.clone());
    terrain.restore_proto(&mut proto, saved);
    let mut resaved = terrain.saved_proto(&proto).expect("restored proto");
    assert_eq!(resaved.noise_biomes, Some(kept.clone()));

    resaved.decorated = true;
    terrain.restore_proto(&mut proto, resaved);
    let decorated = terrain.saved_proto(&proto).expect("decorated proto");
    assert!(decorated.decorated);
    assert_eq!(decorated.noise_biomes, None);
}

/// A biome `/fillbiome` put in a final chunk is what features decorating beside it read there.
#[test]
#[ignore = "daily"]
fn features_read_the_biomes_a_final_chunk_stores() {
    let (terrain, biomes) = open();
    let mut worker = terrain.worker();
    let proto = terrain.proto(&mut worker, -1, 4).unwrap();
    let mut column = terrain.finish(proto);
    column.set_biome(-11, 70, 73, biomes.id("minecraft:warped_forest"));
    let beside = terrain
        .proto_beside_final(&mut worker, &column)
        .expect("a proto of the final chunk");
    let id = |name| terrain.generator_data().biome_id(name);
    let read = feature_biome(&beside, -11, 70, 73);
    assert_eq!(Some(read), id("minecraft:warped_forest"));
    let other = feature_biome(&beside, -10, 70, 73);
    assert_eq!(
        Some(other),
        id(biomes.name(column.biome(-10, 70, 73))),
        "the block beside it keeps its own"
    );
    assert_eq!(
        terrain.finish(beside).biome(-11, 70, 73),
        column.biome(-11, 70, 73)
    );
}
