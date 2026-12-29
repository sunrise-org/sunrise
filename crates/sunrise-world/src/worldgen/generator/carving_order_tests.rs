//! The order of a terrain step: the surface rule, the carvers, then the icebergs.
use super::tests::prepared_with;
use super::*;
use serde_json::json;

/// Solid up to y 29 and in a shelf at y 55 to 58, with the sea between and above them. Every
/// iceberg reaches below the shelf: down to y 54 at least.
const BELOW_SHELF: std::ops::Range<i32> = 30..55;
const ABOVE_SHELF: std::ops::Range<i32> = 59..128;

/// `ProtoStage::Surface` runs without a carving mask and draws its icebergs at once. Icebergs drawn
/// before the carvers would read the same blocks and only lose the ice of masked cells, so ice where
/// that stage has none was drawn for cells a carver had flooded already. And a surface rule run after
/// the carvers would fill the deepslate they removed.
#[test]
#[ignore = "daily"]
fn icebergs_are_drawn_after_the_carvers_and_the_carvers_run_after_the_surface() {
    let data = prepared_with(&WorldgenOverrides::default());
    let generator_json = json!({
        "type": "minecraft:noise",
        "settings": "minecraft:overworld",
        "biome_source": {"type": "minecraft:fixed", "biome": "minecraft:frozen_ocean"},
    });
    let mut settings: Value = serde_json::from_str(&data.settings["minecraft:overworld"]).unwrap();
    let solid = |from: i32, to: i32, other: Value| {
        json!({
            "type": "minecraft:range_choice",
            "input": "minecraft:y",
            "min_inclusive": from,
            "max_exclusive": to,
            "when_in_range": 1.0,
            "when_out_of_range": other,
        })
    };
    let shelf = solid(BELOW_SHELF.end, ABOVE_SHELF.start, json!(-1.0));
    settings["noise_router"]["final_density"] = solid(-64, BELOW_SHELF.start, shelf);
    // Icebergs reach down to the minimum surface level.
    settings["noise_router"]["chunk_surface_level"] = json!(0.0);
    // Without aquifers a carved block below sea level is water, or lava near the bottom.
    settings.as_object_mut().unwrap().remove("aquifers");
    let pipeline = Pipeline::new(
        data,
        1234,
        XoroshiroRandom::new(1234),
        &generator_json,
        &settings,
        false,
        Some((-64, 384)),
        None,
    )
    .expect("pipeline");
    let generator = OverworldGenerator {
        pipeline: Arc::new(pipeline),
        noise_clamped: None,
        mod_biome_keys: Default::default(),
        monster_room_mobs: Default::default(),
        level_key: None,
        worldgen_session: Default::default(),
    };
    let mut worker = generator.worker();

    let (mut icebergs, mut redrawn, mut carved) = (0, 0, 0);
    // Caves cut the shelf under the icebergs of these chunks.
    for (cx, cz) in (0..4).flat_map(|x| (-10..-6).map(move |z| (x, z))) {
        let mut stage = |stage| {
            let chunk = worker.generate_proto_stage(ChunkPos::new(cx, cz), stage);
            chunk.unwrap()
        };
        let (surface, done) = (stage(ProtoStage::Surface), stage(ProtoStage::Carvers));
        for (x, z) in (0..16).flat_map(|x| (0..16).map(move |z| (cx * 16 + x, cz * 16 + z))) {
            for y in BELOW_SHELF.chain(ABOVE_SHELF) {
                let ice = |chunk: &ProtoChunk| chunk.block_name(x, y, z) == "minecraft:packed_ice";
                icebergs += usize::from(ice(&done));
                redrawn += usize::from(ice(&done) && !ice(&surface));
            }
            for y in -50..0 {
                let before = surface.block_name(x, y, z) == "minecraft:deepslate";
                carved += usize::from(before && done.block_name(x, y, z) == "minecraft:water");
            }
        }
    }
    assert!(icebergs > 0, "the chunks have icebergs");
    assert!(redrawn > 0, "no iceberg was drawn over a carved shelf");
    assert!(carved > 0, "no carved block stayed carved");
}
