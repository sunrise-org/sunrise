//! Quart-resolution noise biomes with section-atomic filling, and the per-block biomes upscaled from them.
use super::biome::BiomeId;
use crate::heightmap::{Heightmap, HeightmapError, HeightmapType};
use std::{collections::BTreeMap, sync::Arc};
use sunrise_core::{
    biome::{BiomeZoom, ChunkBiomeUpscaler},
    paletted::{PalettedContainer, Strategy},
    position::ChunkPos,
};

#[derive(Clone, Debug)]
pub struct BiomeChunk<T> {
    position: ChunkPos,
    min_y: i32,
    height: i32,
    sections: Vec<[T; 64]>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum BiomeFillError<E> {
    InvalidBounds,
    Resolve(E),
}
impl<E: std::fmt::Display> std::fmt::Display for BiomeFillError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBounds => f.write_str("biome generation bounds are outside the chunk"),
            Self::Resolve(error) => error.fmt(f),
        }
    }
}
impl<E: std::error::Error + 'static> std::error::Error for BiomeFillError<E> {}
impl<T: Clone> BiomeChunk<T> {
    /// The heap bytes of its quart cells.
    pub fn heap_bytes(&self) -> usize {
        self.sections.capacity() * std::mem::size_of::<[T; 64]>()
    }
    /// A chunk's biome values use the same supported vertical bounds as terrain.
    /// Each section stores a dense 4×4×4 array; palette/network codecs are separate.
    pub fn new(
        position: ChunkPos,
        min_y: i32,
        height: i32,
        default: T,
    ) -> Result<Self, HeightmapError> {
        Heightmap::new(HeightmapType::WorldSurfaceWg, min_y, height)?;
        Ok(Self {
            position,
            min_y,
            height,
            sections: (0..height / 16)
                .map(|_| std::array::from_fn(|_| default.clone()))
                .collect(),
        })
    }
    /// The chunk whose cells these are.
    pub fn position(&self) -> ChunkPos {
        self.position
    }
    /// The bottom block of the lowest section.
    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn section(&self, index: usize) -> Option<&[T; 64]> {
        self.sections.get(index)
    }
    /// Vanilla clamps chunk-relative quart Y (a wrapping subtraction) and wraps X/Z to the local 4×4 grid.
    /// The caller is responsible for selecting the chunk containing X/Z.
    pub fn noise_biome(&self, quart: [i32; 3]) -> &T {
        let y = quart[1]
            .wrapping_sub(self.min_y >> 2)
            .clamp(0, (self.height >> 2) - 1);
        &self.sections[(y >> 2) as usize][index(quart[0], y, quart[2])]
    }
    /// Fill the sections intersecting inclusive generation bounds. Sections are
    /// visited bottom to top; each resolver sees X/Y/Z loop order. A failed
    /// section retains its previous values while earlier sections stay committed.
    /// This does not decorate the resolver with blending or below-zero retrogen.
    pub fn fill<E>(
        &mut self,
        min_y: i32,
        max_y: i32,
        mut resolve: impl FnMut([i32; 3]) -> Result<T, E>,
    ) -> Result<(), BiomeFillError<E>> {
        self.fill_using_chunk(min_y, max_y, |quart, _| resolve(quart))
    }
    /// Decorate candidate sampling with the pinned below-zero biome policy.
    /// `upgrading` is captured once for this fill, as at native resolver creation.
    /// Keys describe holder identity; unkeyed/direct values must return `None`.
    /// Candidates in the `generated_in_below_zero_retrogen` biome tag replace the old biome.
    pub fn fill_with_retrogen<E>(
        &mut self,
        min_y: i32,
        max_y: i32,
        upgrading: bool,
        resolve: impl FnMut([i32; 3]) -> Result<T, E>,
        biome_key: impl Fn(&T) -> Option<&str>,
        generated_in_below_zero_retrogen: impl Fn(&str) -> bool,
    ) -> Result<(), BiomeFillError<E>> {
        let mut resolver = crate::retrogen::RetrogenBiomeResolver::new(upgrading, resolve);
        self.fill_using_chunk(min_y, max_y, |quart, chunk| {
            resolver.sample(
                quart,
                &biome_key,
                &generated_in_below_zero_retrogen,
                |old| Ok(chunk.noise_biome(old).clone()),
            )
        })
    }
    fn fill_using_chunk<E>(
        &mut self,
        min_y: i32,
        max_y: i32,
        mut resolve: impl FnMut([i32; 3], &Self) -> Result<T, E>,
    ) -> Result<(), BiomeFillError<E>> {
        if min_y < self.min_y || max_y >= self.min_y + self.height || min_y > max_y {
            return Err(BiomeFillError::InvalidBounds);
        }
        let x = self.position.x.wrapping_shl(4) >> 2;
        let z = self.position.z.wrapping_shl(4) >> 2;
        for section_y in (min_y >> 4)..=(max_y >> 4) {
            let section = (section_y - (self.min_y >> 4)) as usize;
            let mut values = self.sections[section].clone();
            for dx in 0..4 {
                for dy in 0..4 {
                    for dz in 0..4 {
                        let quart = [
                            x.wrapping_add(dx),
                            section_y.wrapping_shl(2).wrapping_add(dy),
                            z.wrapping_add(dz),
                        ];
                        values[index(dx, dy, dz)] =
                            resolve(quart, self).map_err(BiomeFillError::Resolve)?;
                    }
                }
            }
            self.sections[section] = values;
        }
        Ok(())
    }
}
fn index(x: i32, y: i32, z: i32) -> usize {
    (((y & 3) << 4) | ((z & 3) << 2) | (x & 3)) as usize
}

/// The noise biomes of neighbouring chunks, which their block biomes are upscaled from.
/// The seed is already obfuscated, as for `BiomeZoom` and the client protocol.
pub struct BiomeRegion<T> {
    chunks: BTreeMap<(i32, i32), Arc<BiomeChunk<T>>>, // LOOKUP
    zoom: BiomeZoom,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiomeRegionError {
    InvalidChunks,
    MissingChunk(ChunkPos),
}
impl std::fmt::Display for BiomeRegionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for BiomeRegionError {}
impl<T: Clone> BiomeRegion<T> {
    pub fn new(chunks: Vec<BiomeChunk<T>>, obfuscated_seed: i64) -> Result<Self, BiomeRegionError> {
        let shared = chunks.into_iter().map(Arc::new).collect(); // ORDER-FREE: Vec preserves input order
        Self::from_shared(shared, obfuscated_seed)
    }
    /// Like [`Self::new`], sharing the chunks instead of copying them; a later `chunk_mut` copies only the chunk it writes.
    pub fn from_shared(
        chunks: Vec<Arc<BiomeChunk<T>>>,
        obfuscated_seed: i64,
    ) -> Result<Self, BiomeRegionError> {
        if chunks.is_empty() || chunks.len() > 4096 {
            return Err(BiomeRegionError::InvalidChunks);
        }
        let min = chunks[0].min_y;
        let height = chunks[0].height;
        let mut stored = BTreeMap::new(); // LOOKUP
        // ORDER-FREE: any bad chunk gives the same error
        for chunk in chunks {
            if chunk.min_y != min || chunk.height != height {
                return Err(BiomeRegionError::InvalidChunks);
            }
            if stored
                .insert((chunk.position.x, chunk.position.z), chunk)
                .is_some()
            {
                return Err(BiomeRegionError::InvalidChunks);
            }
        }
        Ok(Self {
            chunks: stored,
            zoom: BiomeZoom::new(obfuscated_seed),
        })
    }
    pub fn chunk(&self, p: ChunkPos) -> Result<&BiomeChunk<T>, BiomeRegionError> {
        self.chunks
            .get(&(p.x, p.z))
            .map(|chunk| &**chunk)
            .ok_or(BiomeRegionError::MissingChunk(p))
    }
    pub fn chunk_mut(&mut self, p: ChunkPos) -> Result<&mut BiomeChunk<T>, BiomeRegionError> {
        self.chunks
            .get_mut(&(p.x, p.z))
            .map(Arc::make_mut)
            .ok_or(BiomeRegionError::MissingChunk(p))
    }
    pub fn noise_biome(&self, quart: [i32; 3]) -> Result<&T, BiomeRegionError> {
        Ok(self
            .chunk(ChunkPos::new(quart[0] >> 2, quart[2] >> 2))?
            .noise_biome(quart))
    }
}

/// The layout of the level's stored biomes, whose global ids are 16 bits wide.
const BLOCK_BIOMES: Strategy = Strategy::biomes(16);

/// The biome of every block of a chunk: 16×16×16 generator `BiomeId`s per section.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockBiomes {
    pub position: ChunkPos,
    pub min_y: i32,
    pub sections: Vec<PalettedContainer>,
}
impl BlockBiomes {
    /// Zooms `center`'s quarts to blocks; `region` must hold the eight chunks around it.
    pub fn upscale(
        center: &BiomeChunk<BiomeId>,
        region: &BiomeRegion<BiomeId>,
    ) -> Result<Self, BiomeRegionError> {
        let mut near = center;
        let mut upscaler = ChunkBiomeUpscaler::new(
            region.zoom,
            center.position,
            center.min_y >> 4,
            center.sections.len(),
            |quart: [i32; 3]| {
                let position = ChunkPos::new(quart[0] >> 2, quart[2] >> 2);
                if near.position != position {
                    near = if position == center.position {
                        center
                    } else {
                        region.chunk(position)?
                    };
                }
                Ok::<_, BiomeRegionError>(near.noise_biome(quart).0)
            },
        )?;
        Ok(Self {
            position: center.position,
            min_y: center.min_y,
            sections: (0..center.sections.len())
                .map(|section| upscaler.section(section, BLOCK_BIOMES))
                .collect(),
        })
    }
    /// The stored biome of a block of this chunk: Y clamps to its range, X/Z wrap to it.
    pub fn biome(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let height = self.sections.len() as i32 * 16;
        let y = y.clamp(self.min_y, self.min_y + height - 1) - self.min_y;
        let entry = ((y & 15) << 8) | ((z & 15) << 4) | (x & 15);
        BiomeId(self.sections[(y >> 4) as usize].get(entry as usize))
    }
    pub fn section(&self, index: usize) -> Option<&PalettedContainer> {
        self.sections.get(index)
    }
    /// Every palette entry, used or not, or each block's biome under a global palette; ids repeat.
    pub fn palette_ids(&self) -> impl Iterator<Item = BiomeId> + '_ {
        self.sections.iter().flat_map(|section| {
            let palette = section.palette();
            let count = match palette {
                Some(palette) => palette.len(),
                None if section.is_global() => section.strategy().entries(),
                None => 1,
            };
            (0..count)
                .map(move |i| BiomeId(palette.map_or_else(|| section.get(i), |palette| palette[i])))
        })
    }
    /// The distinct [`Self::palette_ids`], ascending: the chunk's possible biomes.
    pub fn possible_biomes(&self) -> Vec<BiomeId> {
        let mut ids: Vec<_> = self.palette_ids().collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    /// The heap bytes of its sections.
    pub fn heap_bytes(&self) -> usize {
        self.sections.capacity() * std::mem::size_of::<PalettedContainer>()
            + self
                .sections
                .iter()
                .map(PalettedContainer::heap_bytes)
                .sum::<usize>()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const SEED: i64 = -0x0123_4567_89ab_cdef;

    /// Nine chunks around `center`, the center at index 4, filled from absolute quarts.
    pub(in crate::worldgen) fn noise_chunks(
        center: ChunkPos,
        min_y: i32,
        height: i32,
        biome: impl Fn([i32; 3]) -> u32,
    ) -> Vec<Arc<BiomeChunk<BiomeId>>> {
        (0..9)
            .map(|i| {
                let position = ChunkPos::new(center.x + i % 3 - 1, center.z + i / 3 - 1);
                let mut chunk = BiomeChunk::new(position, min_y, height, BiomeId(0)).unwrap();
                chunk
                    .fill(min_y, min_y + height - 1, |quart| {
                        Ok::<_, ()>(BiomeId(biome(quart)))
                    })
                    .unwrap();
                Arc::new(chunk)
            })
            .collect()
    }
    /// The cached resolver's choice for one block, each corner mixed on its own.
    pub(in crate::worldgen) fn plain_zoom(seed: i64, block: [i32; 3]) -> [i32; 3] {
        let mix = |value: i64, add: i64| {
            value
                .wrapping_mul(
                    value
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407),
                )
                .wrapping_add(add)
        };
        let fiddle = |value: i64| (((value >> 24) & 1023) as f64 / 1024. - 0.5) * 0.9;
        let shifted = block.map(|v| v - 2);
        let mut best = (f64::INFINITY, [0; 3]);
        for corner in 0..8 {
            let offset = [(corner >> 2) & 1, (corner >> 1) & 1, corner & 1];
            let quart: [i32; 3] = std::array::from_fn(|i| (shifted[i] >> 2) + offset[i]);
            let mut mixed = seed;
            for coordinate in quart.into_iter().cycle().take(6) {
                mixed = mix(mixed, i64::from(coordinate));
            }
            let mut distance = 0.;
            for i in 0..3 {
                let delta = f64::from(shifted[i] & 3) / 4. - f64::from(offset[i]) + fiddle(mixed);
                distance += delta * delta;
                mixed = mix(mixed, seed);
            }
            if best.0 > distance {
                best = (distance, quart);
            }
        }
        best.1
    }

    #[test]
    fn block_biomes_match_a_plain_zoom_of_every_block() {
        let (min_y, height) = (-32, 64);
        // Pairs of equal quarts leave both cells of one biome and mixed ones.
        let noise = |[x, y, z]: [i32; 3]| (((x >> 1) * 7) ^ ((y >> 2) * 3) ^ (z >> 1)) as u32 & 3;
        let center = ChunkPos::new(-1, 2);
        let chunks = noise_chunks(center, min_y, height, noise);
        let region = BiomeRegion::from_shared(chunks.clone(), SEED).unwrap();
        let blocks = BlockBiomes::upscale(&chunks[4], &region).unwrap();
        assert_eq!((blocks.position, blocks.min_y), (center, min_y));
        assert_eq!(blocks.sections.len(), 4);
        assert!(blocks.section(3).is_some() && blocks.section(4).is_none());
        let listed: BTreeSet<_> = blocks.palette_ids().collect();
        let mut from_neighbors = 0;
        for x in center.x * 16..center.x * 16 + 16 {
            for z in center.z * 16..center.z * 16 + 16 {
                for y in min_y..min_y + height {
                    let [qx, qy, qz] = plain_zoom(SEED, [x, y, z]);
                    let bottom = min_y >> 2;
                    let expected =
                        BiomeId(noise([qx, qy.clamp(bottom, bottom + height / 4 - 1), qz]));
                    assert_eq!(blocks.biome(x, y, z), expected, "{x} {y} {z}");
                    assert!(listed.contains(&expected));
                    from_neighbors += usize::from((qx >> 2, qz >> 2) != (center.x, center.z));
                }
                assert_eq!(blocks.biome(x, i32::MIN, z), blocks.biome(x, min_y, z));
                assert_eq!(
                    blocks.biome(x, i32::MAX, z),
                    blocks.biome(x, min_y + height - 1, z)
                );
            }
        }
        assert!(from_neighbors > 0);
        assert!(
            blocks
                .sections
                .iter()
                .all(|section| section.heap_bytes() > 0)
        );
        assert!(blocks.heap_bytes() > 4 * 512);
    }

    #[test]
    fn uniform_noise_upscales_to_sections_without_heap() {
        let chunks = noise_chunks(ChunkPos::new(3, -4), -64, 128, |[_, y, _]| {
            u32::from(y >= 0) * 9
        });
        let region = BiomeRegion::from_shared(chunks.clone(), SEED).unwrap();
        let blocks = BlockBiomes::upscale(&chunks[4], &region).unwrap();
        for (index, section) in blocks.sections.iter().enumerate() {
            // Only the two sections at the change of biome are mixed.
            assert_eq!(section.heap_bytes() == 0, ![3, 4].contains(&index));
        }
        for (index, id) in [(0, 0), (1, 0), (2, 0), (5, 9), (6, 9), (7, 9)] {
            assert_eq!(blocks.section(index).unwrap().uniform(), Some(id));
        }

        let uniform = noise_chunks(ChunkPos::new(3, -4), -64, 128, |_| 5);
        let region = BiomeRegion::from_shared(uniform.clone(), SEED).unwrap();
        let blocks = BlockBiomes::upscale(&uniform[4], &region).unwrap();
        assert_eq!(blocks.palette_ids().collect::<Vec<_>>(), [BiomeId(5); 8]);
        assert!(
            blocks
                .sections
                .iter()
                .all(|section| section.heap_bytes() == 0)
        );
    }

    #[test]
    fn block_biomes_list_stale_and_global_palettes() {
        let mut stale = PalettedContainer::new(BLOCK_BIOMES, 7);
        stale.set(0, 8);
        stale.set(0, 7);
        let every: Vec<u32> = (0..4096).map(|i| i % 300).collect();
        let blocks = BlockBiomes {
            position: ChunkPos::new(0, 0),
            min_y: 0,
            sections: vec![stale, PalettedContainer::from_values(BLOCK_BIOMES, &every)],
        };
        assert!(blocks.sections[1].is_global());
        let stale: Vec<_> = blocks.palette_ids().take(2).collect();
        assert_eq!(stale, [BiomeId(7), BiomeId(8)]);
        assert_eq!(
            blocks.possible_biomes(),
            (0..300).map(BiomeId).collect::<Vec<_>>()
        );
        let global: BTreeSet<_> = blocks.palette_ids().skip(2).collect();
        assert_eq!(global, (0..300).map(BiomeId).collect());
    }

    #[test]
    fn upscaling_needs_every_neighbor() {
        let mut chunks = noise_chunks(ChunkPos::new(0, 0), 0, 16, |_| 1);
        let center = chunks[4].clone();
        chunks.remove(8);
        let region = BiomeRegion::from_shared(chunks, SEED).unwrap();
        assert_eq!(
            BlockBiomes::upscale(&center, &region).err(),
            Some(BiomeRegionError::MissingChunk(ChunkPos::new(1, 1)))
        );
    }

    #[test]
    fn noise_biome_y_clamp_matches_vanilla_for_extreme_coordinates() {
        let mut chunk = BiomeChunk::new(ChunkPos::new(0, 0), -64, 16, 0).unwrap();
        chunk.fill(-64, -49, |quart| Ok::<_, ()>(quart[1])).unwrap();

        assert_eq!(*chunk.noise_biome([0, -17, 0]), -16);
        assert_eq!(*chunk.noise_biome([0, -14, 0]), -14);
        assert_eq!(*chunk.noise_biome([0, -12, 0]), -13);
        assert_eq!(*chunk.noise_biome([0, i32::MIN, 0]), -16);
        assert_eq!(*chunk.noise_biome([0, i32::MAX, 0]), -16);
    }

    /// A region built from shared chunks holds those very chunks and answers as one built from copies.
    #[test]
    fn shared_region_shares_its_chunks_and_answers_as_a_copied_one() {
        let chunks: Vec<_> = [(0, 0), (1, 0), (0, -1)]
            .into_iter()
            .map(|(x, z)| {
                let mut chunk = BiomeChunk::new(ChunkPos::new(x, z), -64, 64, 0u32).unwrap();
                chunk
                    .fill(-64, -1, |[qx, qy, qz]| {
                        Ok::<_, ()>(
                            (qx.wrapping_mul(31) ^ qy ^ qz.wrapping_mul(7)).rem_euclid(5) as u32,
                        )
                    })
                    .unwrap();
                Arc::new(chunk)
            })
            .collect();
        let shared = BiomeRegion::from_shared(chunks.clone(), 1234).unwrap();
        let copied =
            BiomeRegion::new(chunks.iter().map(|c| (**c).clone()).collect(), 1234).unwrap();
        for chunk in &chunks {
            let p = chunk.position();
            assert!(std::ptr::eq(shared.chunk(p).unwrap(), &**chunk));
            assert_eq!(
                shared.chunk(p).unwrap().sections,
                copied.chunk(p).unwrap().sections
            );
        }
        for x in -4..12 {
            for y in -20..4 {
                for z in -8..8 {
                    let quart = [x, y, z];
                    assert_eq!(shared.noise_biome(quart), copied.noise_biome(quart));
                }
            }
        }
        let mut written = BiomeRegion::from_shared(chunks.clone(), 1234).unwrap();
        written
            .chunk_mut(ChunkPos::new(1, 0))
            .unwrap()
            .fill(-64, -1, |_| Ok::<_, ()>(9))
            .unwrap();
        let filled = written.chunk(ChunkPos::new(1, 0)).unwrap();
        assert!(filled.sections.iter().flatten().all(|&biome| biome == 9));
        assert_ne!(chunks[1].section(0).unwrap()[0], 9);
        let duplicate = vec![chunks[0].clone(), chunks[0].clone()];
        assert_eq!(
            BiomeRegion::from_shared(duplicate, 0).err(),
            Some(BiomeRegionError::InvalidChunks)
        );
        assert_eq!(
            BiomeRegion::<u32>::from_shared(Vec::new(), 0).err(),
            Some(BiomeRegionError::InvalidChunks)
        );
    }

    #[test]
    fn below_zero_retrogen_biomes_follow_default_and_overridden_tag() {
        use crate::worldgen::{generator::GeneratorData, tags::TagDefinitions};

        const TAG: &str = GeneratorData::GENERATED_IN_BELOW_ZERO_RETROGEN_TAG;

        let valid_biomes = [
            "minecraft:plains",
            "minecraft:lush_caves",
            "minecraft:dripstone_caves",
            "minecraft:deep_dark",
            "minecraft:sulfur_caves",
            "minecraft:ice_caves",
            "minecraft:desert",
        ];
        let is_valid = |id: &str| valid_biomes.contains(&id);

        // Default 26.4 tag: generated_in_below_zero_retrogen -> #minecraft:is_cave (includes sulfur_caves).
        let mut default_defs = TagDefinitions::default();
        default_defs
            .apply_json(
                "minecraft:is_cave",
                "vanilla",
                r#"{"values":["minecraft:lush_caves","minecraft:dripstone_caves","minecraft:deep_dark","minecraft:sulfur_caves","minecraft:ice_caves"]}"#,
            )
            .unwrap();
        default_defs
            .apply_json(TAG, "vanilla", r##"{"values":["#minecraft:is_cave"]}"##)
            .unwrap();
        let default_tags = default_defs
            .bind(|id, _| is_valid(id).then(|| id.to_owned()))
            .tags;
        let default_members = &default_tags[TAG];
        assert!(
            default_members
                .iter()
                .any(|b| b == "minecraft:sulfur_caves")
        );

        let mut legacy =
            BiomeChunk::new(ChunkPos::new(0, 0), -64, 128, "minecraft:plains").unwrap();
        legacy
            .fill_with_retrogen(
                -64,
                -1,
                true,
                |[x, _, _]| {
                    Ok::<_, ()>(match x & 3 {
                        0 => "minecraft:sulfur_caves",
                        1 => "minecraft:desert",
                        _ => "minecraft:lush_caves",
                    })
                },
                |b| Some(*b),
                |name| default_members.iter().any(|m| m == name),
            )
            .unwrap();
        // Sulfur Caves is selected by the default tag; Desert falls back to the legacy column biome (Plains).
        assert_eq!(*legacy.noise_biome([0, -16, 0]), "minecraft:sulfur_caves");
        assert_eq!(*legacy.noise_biome([1, -16, 0]), "minecraft:plains");
        assert_eq!(*legacy.noise_biome([2, -16, 0]), "minecraft:lush_caves");

        // Custom data pack replaces #minecraft:generated_in_below_zero_retrogen with only minecraft:desert.
        let mut custom_defs = default_defs;
        custom_defs
            .apply_json(
                TAG,
                "pack:override",
                r#"{"replace":true,"values":["minecraft:desert"]}"#,
            )
            .unwrap();
        let custom_tags = custom_defs
            .bind(|id, _| is_valid(id).then(|| id.to_owned()))
            .tags;
        let custom_members = &custom_tags[TAG];

        let mut overridden =
            BiomeChunk::new(ChunkPos::new(0, 0), -64, 128, "minecraft:plains").unwrap();
        overridden
            .fill_with_retrogen(
                -64,
                -1,
                true,
                |[x, _, _]| {
                    Ok::<_, ()>(match x & 3 {
                        0 => "minecraft:sulfur_caves",
                        1 => "minecraft:desert",
                        _ => "minecraft:lush_caves",
                    })
                },
                |b| Some(*b),
                |name| custom_members.iter().any(|m| m == name),
            )
            .unwrap();
        // With the custom tag, Desert is now generated below zero while Sulfur Caves falls back to Plains.
        assert_eq!(*overridden.noise_biome([0, -16, 0]), "minecraft:plains");
        assert_eq!(*overridden.noise_biome([1, -16, 0]), "minecraft:desert");
        assert_eq!(*overridden.noise_biome([2, -16, 0]), "minecraft:plains");
    }
}
