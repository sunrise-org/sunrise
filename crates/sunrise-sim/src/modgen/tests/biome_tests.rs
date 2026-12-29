use super::*;
use sunrise_core::position::BlockPos;

/// A biome per quart that changes every few cells on each axis, over chunk borders too.
fn patchwork([x, y, z]: [i32; 3]) -> u16 {
    (((x >> 1) * 7) ^ ((y >> 2) * 3) ^ z) as u16 & 1
}
struct Patchwork(Vec<String>);
impl ModBiomeSource for Patchwork {
    fn possible_biomes(&self) -> &[String] {
        &self.0
    }
    fn noise_biome(&self, quart: [i32; 3], _: i64) -> Result<u16, String> {
        Ok(patchwork(quart))
    }
}
fn patchwork_level(shape: LevelShape, seed: i64) -> ModTerrain {
    let names = ["minecraft:plains", "minecraft:desert"].map(str::to_owned);
    let sources = ModBiomeSources::from([(
        "test:patchwork".to_owned(),
        Arc::new(Patchwork(names.into())) as _,
    )]);
    let stem = json!({"type": "test:pocket", "generator": {"type": "test:slab", "biome_source": {"type": "test:patchwork"}}});
    for_stem(
        "test:pocket",
        &stem,
        &generators(),
        &sources,
        registry(),
        biome_id,
        shape,
        seed,
    )
    .unwrap()
    .unwrap()
}
/// The world biome of a patchwork quart: plains 0, desert 3.
fn patchwork_id(quart: [i32; 3]) -> u16 {
    patchwork(quart) * 3
}

/// Checks each block of `chunk` against `cells` at the quart the zoom picks, past the level its
/// nearest block, and counts the blocks another chunk's cell answers.
pub(super) fn assert_zoomed(
    chunk: &Chunk,
    shape: LevelShape,
    seed: i64,
    cells: impl Fn([i32; 3]) -> u16,
) -> usize {
    let zoom = BiomeZoom::new(obfuscate_seed(seed));
    let mut from_neighbors = 0;
    for x in chunk.x * 16..chunk.x * 16 + 16 {
        for z in chunk.z * 16..chunk.z * 16 + 16 {
            for y in shape.min_y..shape.max_y() {
                let [qx, qy, qz] = zoom.quart_at_block(BlockPos::new(x, y, z));
                let qy = qy.clamp(shape.min_y >> 2, (shape.max_y() >> 2) - 1);
                assert_eq!(chunk.biome(x, y, z), cells([qx, qy, qz]), "{x} {y} {z}");
                from_neighbors += usize::from((qx >> 2, qz >> 2) != (chunk.x, chunk.z));
            }
            for y in chunk.min_y()..chunk.max_y() {
                let nearest = y.clamp(shape.min_y, shape.max_y() - 1);
                assert_eq!(
                    chunk.biome(x, y, z),
                    chunk.biome(x, nearest, z),
                    "{x} {y} {z}"
                );
            }
        }
    }
    from_neighbors
}

/// Both sides of a chunk edge take the zoom's biome, also where the other chunk's cell is nearer.
#[test]
fn a_mod_levels_biomes_are_zoomed_across_chunk_edges() {
    for shape in [LevelShape::OVERWORLD, LevelShape::NETHER] {
        let terrain = patchwork_level(shape, 2);
        for (x, z) in [(-1, -2), (0, -2)] {
            let chunk = chunk(&terrain, x, z);
            assert!(assert_zoomed(&chunk, shape, 2, patchwork_id) > 0);
        }
    }
}

#[test]
fn a_mod_levels_noise_cells_are_its_sources() {
    let terrain = patchwork_level(LevelShape::NETHER, 2);
    let noise = terrain.noise_biome_chunk(-1, 3).unwrap();
    assert_eq!((noise.min_section, noise.sections.len()), (0, 16));
    for x in -4..0 {
        for z in 12..16 {
            for y in 0..64 {
                let quart = [x, y, z];
                assert_eq!(noise.get(quart), patchwork_id(quart), "{quart:?}");
            }
        }
    }
    let fixed = super::terrain(&stem("test:slab"), LevelShape::NETHER, 2).unwrap();
    let noise = fixed.noise_biome_chunk(5, 5).unwrap();
    assert_eq!((noise.min_section, noise.sections.len()), (0, 16));
    assert_eq!(noise.get([20, 9, 20]), 7);
    let column = chunk(&fixed, 5, 5);
    assert!(column.sections.iter().all(|s| s.biomes.is_uniform(7)));
}

/// A chunk saved at `noise_biomes` goes on from its cells, which its neighbours read too.
#[test]
fn a_mod_level_goes_on_from_saved_noise_cells() {
    let shape = LevelShape::NETHER;
    let saved = crate::vanillagen::biomes::uniform_noise(shape, 11);
    let terrain = patchwork_level(shape, 2);
    terrain.set_saved_noise_biomes(Arc::new(move |x, z| {
        ((x, z) == (0, 0)).then(|| saved.clone())
    }));
    let cells = |quart: [i32; 3]| match (quart[0] >> 2, quart[2] >> 2) {
        (0, 0) => 11,
        _ => patchwork_id(quart),
    };
    for x in [0, 1] {
        assert!(assert_zoomed(&chunk(&terrain, x, 0), shape, 2, cells) > 0);
    }
}
