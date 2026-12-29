use super::*;
use std::convert::Infallible;

const BIOMES: Strategy = Strategy::biomes(16);
const MIN_SECTION: i32 = -4;
const SECTIONS: usize = 3;
type Noise = fn([i32; 3]) -> u32;

fn scatter([x, y, z]: [i32; 3]) -> u32 {
    let mixed = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)).wrapping_add(z * 7919);
    (mixed as u32).wrapping_mul(0x9E37_79B9) >> 16
}
/// The column's noise biome, rows past its ends reading the row at the end.
fn clamped(noise: Noise, [x, y, z]: [i32; 3]) -> u32 {
    let bottom = MIN_SECTION * 4;
    noise([x, y.clamp(bottom, bottom + SECTIONS as i32 * 4 - 1), z])
}
fn upscaler(seed: i64, chunk: ChunkPos, noise: Noise) -> ChunkBiomeUpscaler {
    let read = |quart| Ok::<_, Infallible>(clamped(noise, quart));
    let Ok(upscaler) =
        ChunkBiomeUpscaler::new(BiomeZoom::new(seed), chunk, MIN_SECTION, SECTIONS, read);
    upscaler
}
/// One block's biome with nothing shared or cached: eight corners, each mixed from the seed.
fn biome_at_block(seed: i64, noise: Noise, block: [i32; 3]) -> u32 {
    let next = |value: i64, salt: i64| {
        let scaled = value
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        value.wrapping_mul(scaled).wrapping_add(salt)
    };
    let fiddle = |value: i64| ((value >> 24).rem_euclid(1024) as f64 / 1024.0 - 0.5) * 0.9;
    let shifted = block.map(|v| v - 2);
    let parent = shifted.map(|v| v >> 2);
    let fraction = shifted.map(|v| f64::from(v & 3) / 4.0);
    let mut nearest = parent;
    let mut best = f64::INFINITY;
    for i in 0..8 {
        let offset = [i >> 2 & 1, i >> 1 & 1, i & 1];
        let corner = [0, 1, 2].map(|axis| parent[axis] + offset[axis]);
        let mut value = seed;
        for coordinate in [0, 1, 2, 0, 1, 2].map(|axis| corner[axis]) {
            value = next(value, i64::from(coordinate));
        }
        let x = fraction[0] - f64::from(offset[0]) + fiddle(value);
        value = next(value, seed);
        let y = fraction[1] - f64::from(offset[1]) + fiddle(value);
        value = next(value, seed);
        let z = fraction[2] - f64::from(offset[2]) + fiddle(value);
        let distance = x * x + y * y + z * z;
        if best > distance {
            best = distance;
            nearest = corner;
        }
    }
    clamped(noise, nearest)
}
/// A section filled block by block in vanilla's order, from its own noise biome at vanilla's width.
fn reference(seed: i64, chunk: ChunkPos, index: usize, noise: Noise) -> PalettedContainer {
    let section = [chunk.x, MIN_SECTION + index as i32, chunk.z];
    let mut distinct = std::collections::BTreeSet::new();
    for x in -1..5 {
        for y in -1..5 {
            for z in -1..5 {
                let [sx, sy, sz] = section.map(|v| v * 4);
                distinct.insert(clamped(noise, [sx + x, sy + y, sz + z]));
            }
        }
    }
    let own = clamped(noise, section.map(|v| v * 4));
    let mut out = PalettedContainer::with_bits(BIOMES, own, ceil_log2(distinct.len()));
    let cells = [0..2, 2..6, 6..10, 10..14, 14..16];
    for xs in &cells {
        for zs in &cells {
            for ys in &cells {
                for x in xs.clone() {
                    for z in zs.clone() {
                        for y in ys.clone() {
                            let block = [
                                section[0] * 16 + x,
                                section[1] * 16 + y,
                                section[2] * 16 + z,
                            ];
                            let biome = biome_at_block(seed, noise, block);
                            out.set((y << 8 | z << 4 | x) as usize, biome);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Values, palette order and width of every section, at the column's ends and in between.
#[test]
fn sections_equal_a_block_by_block_fill() {
    let noises: [(&str, Noise); 5] = [
        ("few biomes everywhere", |quart| scatter(quart) % 3),
        ("many biomes everywhere", |quart| scatter(quart) % 40),
        ("a border through the chunk", |[x, _, _]| {
            u32::from(x & 3 >= 2)
        }),
        ("a border on the chunk's edge", |[_, _, z]| {
            (z >> 2) as u32 & 7
        }),
        ("layers", |[_, y, _]| (y + 16).div_euclid(5) as u32),
    ];
    for (chunk, seed) in [
        (ChunkPos::new(3, 0), 0x0123_4567_89AB_CDEF),
        (ChunkPos::new(-1, -7), -987_654_321),
    ] {
        for (name, noise) in noises {
            let mut upscaler = upscaler(seed, chunk, noise);
            for index in 0..SECTIONS {
                let what = format!("{name}, {chunk:?}, section {index}");
                let made = upscaler.section(index, BIOMES);
                let wanted = reference(seed, chunk, index, noise);
                assert_eq!(made.bits(), wanted.bits(), "{what}");
                assert_eq!(made.palette(), wanted.palette(), "{what}");
                assert!(made.same_storage(&wanted), "{what}");
            }
        }
    }
}

#[test]
fn a_uniform_neighbourhood_allocates_nothing() {
    let mut everywhere = upscaler(5, ChunkPos::new(-2, 9), |_| 6);
    for index in 0..SECTIONS {
        let section = everywhere.section(index, BIOMES);
        assert_eq!((section.uniform(), section.bits()), (Some(6), 0));
        assert_eq!(section.heap_bytes(), 0);
    }
    assert_eq!(everywhere.jitter.capacity(), 0);

    // Biome 2 starts at the column's top section, whose lowest row the section below still reads.
    let mut topped = upscaler(5, ChunkPos::new(0, 0), |[_, y, _]| {
        if y >= (MIN_SECTION + 2) * 4 { 2 } else { 1 }
    });
    assert_eq!(topped.section(0, BIOMES).heap_bytes(), 0);
    assert_eq!(topped.section(1, BIOMES).bits(), 1);
    assert_eq!(topped.section(2, BIOMES).bits(), 1);
}

/// The width counts every biome in reach, also one no block of the section takes.
#[test]
fn a_biome_in_reach_that_no_block_takes_still_widens_the_section() {
    const FAR: [i32; 3] = [4, MIN_SECTION * 4 + 8, 4];
    let noise: Noise = |quart| if quart == FAR { 2 } else { 1 };
    let unused = (0..64).find_map(|seed| {
        let section = upscaler(seed, ChunkPos::new(0, 0), noise).section(1, BIOMES);
        section.is_uniform(1).then_some(section)
    });
    let section = unused.expect("a seed whose jitter keeps the far quart outside the section");
    assert_eq!((section.bits(), section.palette()), (1, Some(&[1][..])));
}

#[test]
fn a_failed_noise_read_is_returned() {
    let read = |[x, _, _]: [i32; 3]| if x == 2 { Err("missing") } else { Ok(1) };
    let made = ChunkBiomeUpscaler::new(BiomeZoom::new(0), ChunkPos::new(0, 0), 0, 1, read);
    assert_eq!(made.err(), Some("missing"));
}
