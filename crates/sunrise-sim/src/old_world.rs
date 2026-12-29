//! The chunks an older version saved, as `Blender.of` reads them: which saved
//! chunks are old (`IOWorker.isOldChunkAround`), their `blending_data`, border
//! columns (`BlendingData.calculateData`) and the biomes they keep.
use crate::{
    biome::Biomes,
    chunk::{Chunk, NoiseBiomes},
    fast_hash::{FxHashMap, FxHashSet},
    save::SaveDir,
};
use std::sync::{Arc, Mutex, OnceLock};
use sunrise_core::position::ChunkPos;
use {
    sunrise_core::nbt::Tag,
    sunrise_world::{
        registry::BlockStateId,
        worldgen::{
            biome::BiomeId,
            biome_chunk::BiomeChunk,
            blending::{BlendingData, Direction8, OldChunk, OldWorld, Sides},
            generator::GeneratorData,
        },
    },
};

/// A level's saved chunks that an older version generated.
pub struct SavedOldWorld {
    save: Arc<SaveDir>,
    assets: Arc<crate::assets::Assets>,
    biomes: Arc<Biomes>,
    data: Arc<GeneratorData>,
    /// The old chunks of each region file (`SaveDir::old_chunk_bits`).
    regions: Mutex<FxHashMap<(i32, i32), Arc<OnceLock<[u64; 16]>>>>, // LOOKUP
    /// Chunks asked about one at a time in regions not scanned ([`OldWorld::is_old_chunk`]):
    /// per region, the chunks read and the old ones among them.
    single: Mutex<FxHashMap<(i32, i32), ([u64; 16], [u64; 16])>>, // LOOKUP
    /// Each old chunk's blending data, its border columns calculated.
    blending: Mutex<FxHashMap<(i32, i32), Option<Arc<BlendingData>>>>, // LOOKUP
    kept_biomes: Mutex<FxHashMap<(i32, i32), Option<Arc<BiomeChunk<BiomeId>>>>>, // LOOKUP
    /// The world's biomes the generator lacks that were reported.
    unknown: Mutex<FxHashSet<u16>>, // LOOKUP
}
impl SavedOldWorld {
    pub fn new(
        save: Arc<SaveDir>,
        assets: Arc<crate::assets::Assets>,
        biomes: Arc<Biomes>,
        data: Arc<GeneratorData>,
    ) -> Self {
        Self {
            save,
            assets,
            biomes,
            data,
            regions: Default::default(),
            single: Default::default(),
            blending: Default::default(),
            kept_biomes: Default::default(),
            unknown: Default::default(),
        }
    }
    /// One scan per region: the workers that ask while it runs wait for it
    /// (outside the map's lock) instead of each decoding the region's chunks.
    fn region_bits(&self, rx: i32, rz: i32) -> Arc<OnceLock<[u64; 16]>> {
        let cell = self
            .regions
            .lock()
            .unwrap()
            .entry((rx, rz))
            .or_default()
            .clone();
        cell.get_or_init(|| self.save.old_chunk_bits(rx, rz));
        cell
    }
    fn is_old(&self, x: i32, z: i32) -> bool {
        let bits = self.region_bits(x >> 5, z >> 5);
        let bits = bits.get().expect("scanned");
        let index = ((x & 31) + (z & 31) * 32) as usize;
        bits[index / 64] & (1 << (index % 64)) != 0
    }
    /// The saved chunk as its record holds it, with the noise biomes it still keeps, if it is
    /// old and has its terrain. It is not upgraded: that can ask the generator, which asks here.
    fn old_chunk(&self, x: i32, z: i32) -> Option<(Chunk, Option<NoiseBiomes>)> {
        if !self.is_old(x, z) {
            return None;
        }
        self.save
            .stored_chunk(x, z, self.assets.registry, &self.biomes)
    }
    fn client_to_generator_biome(&self, id: u16) -> BiomeId {
        let name = self.biomes.name(id);
        let (biome, known) = generator_biome(name, |name| self.data.biome_id(name));
        if !known && self.unknown.lock().unwrap().insert(id) {
            log::warn!(
                "Sunrise: old chunks hold the biome {name}, which this level does not generate: new terrain beside them blends with {}",
                self.data.biome_name(biome)
            );
        }
        biome
    }
    /// The data `blending` already calculated for an old chunk, from the cache
    /// alone: it never calculates (the save writes what the generation made).
    pub fn calculated(&self, x: i32, z: i32) -> Option<Arc<BlendingData>> {
        self.blending
            .lock()
            .unwrap()
            .get(&(x, z))
            .cloned()
            .flatten()
    }
    /// The packed `blending_data` of a saved chunk.
    fn packed(chunk: &Chunk) -> Option<BlendingData> {
        let tag = chunk.saved.as_deref()?.root.get_str("blending_data")?;
        let int = |key: &str| match tag.get(key) {
            Some(Tag::Int(v)) => Some(*v),
            _ => None,
        };
        let heights = match tag.get("heights") {
            Some(Tag::List(list)) => Some(
                list.iter()
                    .map(|v| match v {
                        Tag::Float(bits) => f32::from_bits(*bits),
                        Tag::Double(bits) => f64::from_bits(*bits) as f32,
                        _ => f32::MAX,
                    })
                    .collect::<Vec<f32>>(),
            ),
            _ => None,
        };
        BlendingData::unpack(int("min_section")?, int("max_section")?, heights.as_deref())
    }
}
/// The generator's biome `name` and whether it has it: without it plains, else its first.
fn generator_biome(name: &str, find: impl Fn(&str) -> Option<BiomeId>) -> (BiomeId, bool) {
    match find(name) {
        Some(biome) => (biome, true),
        None => (find("minecraft:plains").unwrap_or(BiomeId(0)), false),
    }
}
struct View<'a> {
    chunk: &'a Chunk,
    noise: Option<&'a NoiseBiomes>,
    data: &'a GeneratorData,
    old: &'a SavedOldWorld,
}
impl OldChunk for View<'_> {
    fn has_surface_heightmap(&self) -> bool {
        // A saved full chunk keeps the four final heightmaps only.
        false
    }
    fn surface_height(&self, _: i32, _: i32) -> i32 {
        unreachable!("a saved chunk has no worldgen heightmap")
    }
    fn is_surface_block(&self, x: i32, y: i32, z: i32) -> bool {
        self.data
            .is_old_chunk_surface(BlockStateId(self.chunk.get(x, y, z)))
    }
    fn is_ground(&self, x: i32, y: i32, z: i32) -> bool {
        self.data
            .is_old_chunk_ground(BlockStateId(self.chunk.get(x, y, z)))
    }
    fn biome_column_at(&self, x: i32, quart_y: i32, z: i32) -> Option<BiomeId> {
        column_biome(self.chunk, self.noise, x, quart_y, z)
            .map(|id| self.old.client_to_generator_biome(id))
    }
}
/// The biome of a border column, its Y clamped to the chunk; `None` for one saved without a value.
fn column_biome(
    chunk: &Chunk,
    noise: Option<&NoiseBiomes>,
    x: i32,
    quart_y: i32,
    z: i32,
) -> Option<u16> {
    let biome = match noise {
        Some(cells) => {
            let bottom = cells.min_section * 4;
            let row = (quart_y - bottom).clamp(0, cells.sections.len() as i32 * 4 - 1);
            let cell = (row & 3) << 4 | (z >> 2 & 3) << 2 | (x >> 2 & 3);
            cells.sections[(row >> 2) as usize].value(cell as usize)
        }
        None => {
            let y = (quart_y * 4 + 2).clamp(chunk.min_y(), chunk.max_y() - 1);
            let section = &chunk.sections[((y - chunk.min_y()) >> 4) as usize];
            // From an outside column (15) two blocks further wraps to block 1 of the same chunk.
            section.biomes.value(crate::chunk::index(x + 2, y, z + 2))
        }
    };
    biome.map(|biome| biome as u16)
}
impl OldWorld for SavedOldWorld {
    fn is_old_chunk_around(&self, center: ChunkPos, range: i32) -> bool {
        for rx in (center.x - range) >> 5..=(center.x + range) >> 5 {
            for rz in (center.z - range) >> 5..=(center.z + range) >> 5 {
                let bits = self.region_bits(rx, rz);
                let bits = bits.get().expect("scanned");
                if bits.iter().all(|word| *word == 0) {
                    continue;
                }
                for x in (center.x - range).max(rx << 5)..=(center.x + range).min((rx << 5) + 31) {
                    for z in
                        (center.z - range).max(rz << 5)..=(center.z + range).min((rz << 5) + 31)
                    {
                        let index = ((x & 31) + (z & 31) * 32) as usize;
                        if bits[index / 64] & (1 << (index % 64)) != 0 {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
    fn is_old_chunk(&self, x: i32, z: i32) -> bool {
        let key = (x >> 5, z >> 5);
        let index = ((x & 31) + (z & 31) * 32) as usize;
        let (word, bit) = (index / 64, 1u64 << (index % 64));
        let scanned = (self.regions.lock().unwrap().get(&key)).and_then(|cell| cell.get().copied());
        if let Some(bits) = scanned {
            return bits[word] & bit != 0;
        }
        if let Some((read, old)) = self.single.lock().unwrap().get(&key)
            && read[word] & bit != 0
        {
            return old[word] & bit != 0;
        }
        let old = self.save.is_old_chunk(x, z);
        let mut single = self.single.lock().unwrap();
        let (read, olds) = single.entry(key).or_default();
        read[word] |= bit;
        if old {
            olds[word] |= bit;
        }
        old
    }
    fn saved_starts(&self, x: i32, z: i32) -> Vec<sunrise_world::worldgen::blending::SavedStart> {
        self.save
            .raw_chunk(x, z)
            .map(|root| starts_of(&root.tag))
            .unwrap_or_default()
    }
    fn blending(&self, x: i32, z: i32) -> Option<Arc<BlendingData>> {
        if !self.is_old(x, z) {
            return None;
        }
        if let Some(found) = self.blending.lock().unwrap().get(&(x, z)) {
            return found.clone();
        }
        let made = (|| {
            let (chunk, noise) = self.old_chunk(x, z)?;
            let packed = Self::packed(&chunk)?;
            let mut sides = Sides::default();
            for side in Direction8::ALL {
                let (dx, dz) = side.step();
                if !self.is_old(x + dx, z + dz) {
                    sides.insert(side);
                }
            }
            let view = View {
                chunk: &chunk,
                noise: noise.as_ref(),
                data: &self.data,
                old: self,
            };
            Some(Arc::new(packed.calculated(&view, sides)))
        })();
        self.blending.lock().unwrap().insert((x, z), made.clone());
        made
    }
    fn old_biomes(&self, x: i32, z: i32) -> Option<Arc<BiomeChunk<BiomeId>>> {
        if !self.is_old(x, z) {
            return None;
        }
        if let Some(found) = self.kept_biomes.lock().unwrap().get(&(x, z)) {
            return found.clone();
        }
        let made = (|| {
            let saved = self.save.saved_noise_biomes(x, z, &self.biomes)?;
            let cells = &saved.noise;
            let (min, height) = (cells.min_section * 16, cells.sections.len() as i32 * 16);
            let mut biomes = BiomeChunk::new(ChunkPos::new(x, z), min, height, BiomeId(0)).ok()?;
            biomes
                .fill(min, min + height - 1, |quart| {
                    Ok::<_, ()>(self.client_to_generator_biome(cells.get(quart)))
                })
                .ok()?;
            Some(Arc::new(biomes))
        })();
        let mut cache = self.kept_biomes.lock().unwrap();
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert((x, z), made.clone());
        made
    }
}

/// The `structures.starts` of a saved chunk: each valid start's name and the
/// union of its pieces' `BB`.
fn starts_of(chunk: &Tag) -> Vec<sunrise_world::worldgen::blending::SavedStart> {
    let Some(Tag::Compound(starts)) = chunk.get("structures").and_then(|s| s.get("starts")) else {
        return Vec::new();
    };
    starts
        .iter()
        .filter(|(_, start)| {
            !matches!(start.get("id"), Some(Tag::String(id)) if id.to_string_lossy() == "INVALID")
        })
        .map(|(name, start)| {
            let mut bounds: Option<[i32; 6]> = None;
            if let Some(Tag::List(children)) = start.get("Children") {
                for child in children {
                    if let Some(Tag::IntArray(bb)) = child.get("BB")
                        && let [a, b, c, d, e, f] = bb[..]
                    {
                        bounds = Some(match bounds {
                            None => [a, b, c, d, e, f],
                            Some([x0, y0, z0, x1, y1, z1]) => [
                                x0.min(a),
                                y0.min(b),
                                z0.min(c),
                                x1.max(d),
                                y1.max(e),
                                z1.max(f),
                            ],
                        });
                    }
                }
            }
            let pieces = match start.get("Children") {
                Some(Tag::List(children)) => children.clone(),
                _ => Vec::new(),
            };
            sunrise_world::worldgen::blending::SavedStart {
                name: name.to_string_lossy(),
                bounds,
                pieces,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::NOISE_BIOME_STRATEGY;
    use sunrise_core::paletted::PalettedContainer;

    #[test]
    fn a_biome_the_generator_lacks_blends_as_plains() {
        let names = ["minecraft:desert", "minecraft:plains"];
        let find = |name: &str| {
            let id = names.iter().position(|known| *known == name);
            id.map(|id| BiomeId(id as u32))
        };
        let desert = generator_biome("minecraft:desert", find);
        assert_eq!(desert, (BiomeId(0), true));
        assert_eq!(generator_biome("test:gone", find), (BiomeId(1), false));
        assert_eq!(generator_biome("test:gone", |_| None), (BiomeId(0), false));
    }

    #[test]
    fn a_border_column_reads_noise_cells_or_the_block_two_further_in_its_chunk() {
        let mut chunk = Chunk::empty(3, -2);
        for (x, z, biome) in [(1, 6, 1), (14, 6, 2), (2, 2, 3), (6, 1, 4), (6, 14, 5)] {
            chunk.set_biome(x, 10, z, biome);
        }
        let stored = |x, z| column_biome(&chunk, None, x, 2, z).unwrap();
        assert_eq!([stored(15, 4), stored(12, 4)], [1, 2]);
        assert_eq!([stored(4, 15), stored(4, 12)], [4, 5]);
        assert_eq!(stored(0, 0), 3);
        assert_eq!(column_biome(&chunk, None, 0, 3, 0), Some(0));
        let cells: Vec<u32> = (0..64).collect();
        let mut noise = NoiseBiomes {
            min_section: 0,
            sections: vec![PalettedContainer::from_values(NOISE_BIOME_STRATEGY, &cells)],
        };
        let kept = |noise: &NoiseBiomes, x, z| column_biome(&chunk, Some(noise), x, 2, z);
        assert_eq!(kept(&noise, 15, 4), Some(32 + 4 + 3));
        assert_eq!(kept(&noise, 0, 15), Some(32 + 12));

        // Only the cell or block that was saved without a biome has none.
        noise.sections[0].unset(32 + 12, 0);
        assert_eq!(kept(&noise, 0, 15), None);
        assert_eq!(kept(&noise, 15, 4), Some(32 + 4 + 3));
        let section = chunk.section_index(10).unwrap();
        let block = crate::chunk::index(1, 10, 6);
        let biomes = &mut Arc::make_mut(&mut chunk.sections[section]).biomes;
        biomes.unset(block, 0);
        assert_eq!(column_biome(&chunk, None, 15, 2, 4), None);
        assert_eq!(column_biome(&chunk, None, 12, 2, 4), Some(2));
    }

    #[test]
    fn saved_starts_are_the_valid_ones_with_their_pieces_union() {
        let piece = |bb: [i32; 6]| Tag::compound([("BB", Tag::IntArray(bb.to_vec()))]);
        let chunk = Tag::compound([(
            "structures",
            Tag::compound([(
                "starts",
                Tag::compound([
                    (
                        "minecraft:village_plains",
                        Tag::compound([
                            ("id", Tag::String("minecraft:village_plains".into())),
                            (
                                "Children",
                                Tag::List(vec![
                                    piece([0, 60, 0, 10, 70, 8]),
                                    piece([-4, 62, 3, 6, 72, 20]),
                                ]),
                            ),
                        ]),
                    ),
                    (
                        "minecraft:mineshaft",
                        Tag::compound([("id", Tag::String("INVALID".into()))]),
                    ),
                ]),
            )]),
        )]);
        let starts = starts_of(&chunk);
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].name, "minecraft:village_plains");
        assert_eq!(starts[0].bounds, Some([-4, 60, 0, 10, 72, 20]));
        assert_eq!(starts[0].pieces.len(), 2, "the Children come with it");
        assert!(starts_of(&Tag::compound([("DataVersion", Tag::Int(1))])).is_empty());
    }
}
