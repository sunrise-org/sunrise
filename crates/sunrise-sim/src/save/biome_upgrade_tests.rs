use super::biome_upgrade::{HALF, NoiseCells, record_cells};
use super::biomes::{Cells, encode_container};
use super::*;
use crate::chunk::{NOISE_BIOME_STRATEGY, NoiseBiomes};
use sunrise_core::biome::BiomeZoom;

mod broken;

const SEED: i64 = 0x2604_5116;
const OVERWORLD: LevelShape = LevelShape::OVERWORLD;
/// Where the fixture chunks hold a chest, in blocks of the chunk.
const CHEST: (i32, i32, i32) = (3, 5, 9);
type Ids = [u16; 4];

struct Fixture {
    registry: BlockRegistry,
    biomes: Biomes,
    ids: Ids,
    world: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let (registry, biomes) = super::loot_tests::fixture();
        // Names the table lacks get ids of their own, as a removed mod's biomes do.
        let ids = ["a", "b", "c", "d"].map(|name| biomes.saved_id(&format!("test:{name}")));
        Self {
            registry,
            biomes,
            ids,
            world: tempfile::tempdir().unwrap(),
        }
    }
    fn open(&self) -> SaveDir {
        let root = dimension_dir(self.world.path(), "minecraft:overworld");
        SaveDir::new(root, OVERWORLD, Some(Default::default()))
    }
    /// A 26.4 chunk with a chest and, near its bottom and in its highest layer, a biome per block
    /// that no zoom gives.
    fn chunk(&self, x: i32, z: i32) -> Chunk {
        let mut chunk = Chunk::empty(x, z);
        chunk.set(CHEST.0, CHEST.1, CHEST.2, 1);
        chunk.block_entities.push((
            (x * 16 + CHEST.0, CHEST.1, z * 16 + CHEST.2),
            crate::containers::BlockEntity::Chest(vec![None; 27]),
        ));
        for y in (-64..-32).chain([319]) {
            for bz in 0..16 {
                for bx in 0..16 {
                    chunk.set_biome(bx, y, bz, self.ids[((bx >> 2 ^ y ^ bz) & 3) as usize]);
                }
            }
        }
        chunk
    }
    fn record(&self, x: i32, z: i32) -> NamedTag {
        let items = Default::default();
        encode(&self.chunk(x, z), &self.registry, &self.biomes, &items)
    }
    /// The chunk as 26.3 saved it at `status`, light included.
    fn old_record(&self, x: i32, z: i32, status: &str, cells: &NoiseBiomes) -> NamedTag {
        let mut root = self.record(x, z);
        put(&mut root.tag, "DataVersion", Tag::Int(5023));
        put(&mut root.tag, "isLightOn", Tag::Byte(1));
        let Tag::Compound(fields) = &mut root.tag else {
            panic!("a chunk record is a compound")
        };
        fields.remove_str("status");
        fields.insert("Status".into(), string(status));
        let Some(Tag::List(sections)) = fields.get_str_mut("sections") else {
            panic!("a chunk record has sections")
        };
        for section in sections {
            let y = number(section.get("Y")).unwrap() as i32;
            let index = (y - cells.min_section) as usize;
            let biomes = encode_container(&cells.sections[index], &self.biomes).unwrap();
            put(section, "biomes", biomes);
            if y == 0 {
                put(section, "BlockLight", Tag::ByteArray(light(3)));
                put(section, "SkyLight", Tag::ByteArray(light(5)));
            }
        }
        root
    }
    fn write(&self, save: &SaveDir, x: i32, z: i32, record: NamedTag) {
        let records = vec![((x, z), Some(record))];
        save.write_records("region", records, true).unwrap();
    }
    fn load(&self, save: &SaveDir) -> Chunk {
        save.try_load(0, 0, &self.registry, &self.biomes)
            .expect("the record reads")
            .expect("a full chunk loads")
    }
    fn proto(&self, save: &SaveDir) -> Option<SavedProto> {
        save.decode_saved_proto(0, 0, &self.registry, &self.biomes)
    }
    /// Chunk 0 0 at `status` beside an old chunk (1 0), a 26.4 one (0 1) and chunks that are
    /// not saved.
    fn write_neighbourhood(&self, save: &SaveDir, status: &str) {
        let own = self.old_record(0, 0, status, &cells(self.ids, 0, 0, 0));
        self.write(save, 0, 0, own);
        let east = self.old_record(1, 0, "minecraft:full", &cells(self.ids, 1, 0, 0));
        self.write(save, 1, 0, east);
        self.write(save, 0, 1, self.record(0, 1));
        self.set_upgrade(save);
    }
    fn set_upgrade(&self, save: &SaveDir) {
        let ids = self.ids;
        save.set_biome_upgrade(BiomeUpgrade {
            zoom: BiomeZoom::new(SEED),
            generated: Box::new(move |x, z| {
                assert!(![(0, 0), (1, 0), (0, 1)].contains(&(x, z)), "it is saved");
                Some(cells(ids, x, z, 1))
            }),
        });
    }
    /// The noise biome `write_neighbourhood` gives a world quart.
    fn around(&self) -> impl Fn([i32; 3]) -> u16 {
        let (ids, south) = (self.ids, self.chunk(0, 1));
        move |[x, y, z]| match (x >> 2, z >> 2) {
            (0 | 1, 0) => cell(ids, [x, y.clamp(-16, 79), z], 0),
            // No noise biomes: its blocks, whose Y is clamped rather than the quart's.
            (0, 1) => south.biome(x * 4, (y * 4).clamp(-64, 319), z * 4),
            _ => cell(ids, [x, y.clamp(-16, 79), z], 1),
        }
    }
}
/// A biome for a world quart: mixed everywhere, and different for each `salt`.
fn cell(ids: Ids, [x, y, z]: [i32; 3], salt: i32) -> u16 {
    ids[(((x * 31) ^ (y * 13) ^ (z * 7) ^ (x * z + salt)) >> 1 & 3) as usize]
}
fn cells(ids: Ids, x: i32, z: i32, salt: i32) -> NoiseBiomes {
    let min_section = OVERWORLD.min_section();
    let section = |y: i32| {
        let values: Vec<u32> = (0..64)
            .map(|i| [x * 4 + (i & 3), y * 4 + (i >> 4), z * 4 + (i >> 2 & 3)])
            .map(|quart| u32::from(cell(ids, quart, salt)))
            .collect();
        PalettedContainer::from_values(NOISE_BIOME_STRATEGY, &values)
    };
    NoiseBiomes {
        min_section,
        sections: (min_section..min_section + OVERWORLD.section_count() as i32)
            .map(section)
            .collect(),
    }
}
/// The bytes of a saved light layer.
fn light(salt: usize) -> Vec<u8> {
    (0..2048).map(|i| (i * salt % 251) as u8).collect()
}
/// Every block of chunk 0 0 against the block lookup of the zoom over `noise`.
fn assert_zoomed(chunk: &Chunk, seed: i64, noise: impl Fn([i32; 3]) -> u16) {
    let zoom = BiomeZoom::new(seed);
    for y in OVERWORLD.min_y..OVERWORLD.max_y() {
        for z in 0..16 {
            for x in 0..16 {
                let expected = noise(zoom.quart_at_block(BlockPos::new(x, y, z)));
                assert_eq!(chunk.biome(x, y, z), expected, "{x} {y} {z}");
            }
        }
    }
}
fn assert_blocks(chunk: &Chunk) {
    assert_eq!(chunk.get(CHEST.0, CHEST.1, CHEST.2), 1);
    assert_eq!(chunk.get(CHEST.0, CHEST.1 + 1, CHEST.2), 0);
}
fn assert_light(chunk: &Chunk) {
    let section = &chunk.sections[chunk.section_index(0).unwrap()];
    assert_eq!(nibbles(&section.light, false), light(3));
    assert_eq!(nibbles(&section.light, true), light(5));
}

/// Through the real data fixer: what 26.3 wrote comes back whole, with vanilla's zoomed biomes.
#[test]
fn a_26_3_chunk_keeps_everything_and_gets_a_biome_per_block() {
    let at = Fixture::new();
    let save = at.open();
    at.write_neighbourhood(&save, "minecraft:full");
    let entity = Tag::compound([("id", string("minecraft:pig"))]);
    let entities = NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(5023)),
            ("Position", Tag::IntArray(vec![0, 0])),
            ("Entities", Tag::List(vec![entity])),
        ]),
    };
    save.write_records("entities", vec![((0, 0), Some(entities))], true)
        .unwrap();

    let chunk = at.load(&save);
    assert!(chunk.unsaved && !chunk.fresh && chunk.light_loaded);
    assert_blocks(&chunk);
    assert_light(&chunk);
    assert_eq!(chunk.block_entities.len(), 1);
    assert_eq!(chunk.block_entities[0].0, CHEST);
    let entities = save.load_entities(0, 0).unwrap();
    assert_eq!(text(entities[0].get("id")).unwrap(), "minecraft:pig");
    assert_zoomed(&chunk, SEED, at.around());
    assert!(at.proto(&save).is_none(), "a full chunk is no proto");

    // The read-only reader, which shares nothing with the loads before it.
    let reader = at.open();
    at.set_upgrade(&reader);
    let read = reader
        .read_saved_chunk_readonly(0, 0, &at.registry, &at.biomes)
        .unwrap()
        .expect("the chunk is full");
    assert_blocks(&read);
    assert_light(&read);
    assert!(
        read.sections
            .iter()
            .zip(&chunk.sections)
            .all(|(a, b)| a.biomes == b.biomes)
    );

    // Saved again it is an ordinary 26.4 chunk, and its neighbours read its blocks from then on.
    let before = save.saved_noise_biomes(0, 0, &at.biomes).unwrap();
    assert_eq!(before.noise, cells(at.ids, 0, 0, 0));
    let saved = Arc::new(chunk);
    save.save(std::slice::from_ref(&saved), &at.registry, &at.biomes)
        .unwrap();
    let after = save.saved_noise_biomes(0, 0, &at.biomes).unwrap();
    for quart in [[0, -16, 0], [3, 0, 1], [2, 79, 3]] {
        let [x, y, z] = quart.map(|q| q * 4);
        assert_eq!(after.get(quart), Some(saved.biome(x, y, z)), "{quart:?}");
    }
    assert_ne!(after, before);
    let again = at.load(&save);
    assert!(!again.unsaved);
    assert!(
        again
            .sections
            .iter()
            .zip(&saved.sections)
            .all(|(a, b)| a.biomes == b.biomes)
    );
}

#[test]
fn a_26_3_proto_resumes_with_its_blocks_and_keeps_its_cells_until_features() {
    for (status, decorated) in [("minecraft:terrain", false), ("minecraft:features", true)] {
        let at = Fixture::new();
        let save = at.open();
        at.write_neighbourhood(&save, status);
        let full = save.try_load(0, 0, &at.registry, &at.biomes);
        assert!(full.unwrap().is_none(), "{status} is not full");
        let proto = at.proto(&save).expect("the proto resumes");
        assert!(proto.column.unsaved);
        assert_eq!(proto.decorated, decorated);
        assert_blocks(&proto.column);
        assert_eq!(proto.block_entities.len(), 1);
        assert_zoomed(&proto.column, SEED, at.around());
        let kept = (!decorated).then(|| cells(at.ids, 0, 0, 0));
        assert_eq!(proto.noise_biomes, kept, "{status}");
    }
}

#[test]
fn a_chunk_without_an_upgrade_context_or_neighbours_is_kept_with_its_edge_biomes() {
    for context in [false, true] {
        let at = Fixture::new();
        let save = at.open();
        let own = at.old_record(0, 0, "minecraft:full", &cells(at.ids, 0, 0, 0));
        at.write(&save, 0, 0, own);
        let seed = if context { SEED } else { 0 };
        if context {
            save.set_biome_upgrade(BiomeUpgrade {
                zoom: BiomeZoom::new(seed),
                generated: Box::new(|_, _| None),
            });
        }
        let chunk = at.load(&save);
        assert_blocks(&chunk);
        assert_light(&chunk);
        let ids = at.ids;
        assert_zoomed(&chunk, seed, |[x, y, z]| {
            cell(ids, [x.clamp(0, 3), y.clamp(-16, 79), z.clamp(0, 3)], 0)
        });
    }
}

/// The generator reads old chunks through this while it makes noise cells, so it must not be
/// asked for any.
#[test]
fn a_stored_chunk_is_read_without_the_generator() {
    let at = Fixture::new();
    let save = at.open();
    let own = at.old_record(0, 0, "minecraft:full", &cells(at.ids, 0, 0, 0));
    at.write(&save, 0, 0, own);
    at.write(&save, 0, 1, at.record(0, 1));
    save.set_biome_upgrade(BiomeUpgrade {
        zoom: BiomeZoom::new(SEED),
        generated: Box::new(|x, z| panic!("asked for {x} {z}")),
    });
    let stored = |x, z| save.stored_chunk(x, z, &at.registry, &at.biomes);
    let (chunk, noise) = stored(0, 0).expect("the chunk is saved");
    assert_blocks(&chunk);
    assert!(!chunk.unsaved);
    assert_eq!(noise, Some(cells(at.ids, 0, 0, 0)));
    let blending = &chunk.saved.as_deref().unwrap().root;
    assert!(blending.get_str("blending_data").is_some());
    let (current, noise) = stored(0, 1).expect("the chunk is saved");
    assert_eq!(current.biome(5, -50, 6), at.chunk(0, 1).biome(5, -50, 6));
    assert_eq!(noise, None);
    assert!(stored(5, 5).is_none());
}

#[test]
fn a_record_gives_its_neighbours_cells_once_it_has_biomes() {
    let at = Fixture::new();
    let retrogen = |target: &str| {
        Tag::compound([
            ("target_status", string(target)),
            ("statuses_to_rerun", Tag::List(vec![string("biomes")])),
        ])
    };
    let blocks = at.chunk(0, 0);
    let read = |status: &str, target: Option<&str>, noise: bool| {
        let mut root = at.record(0, 0).tag;
        put(&mut root, "status", string(status));
        if let Some(target) = target {
            put(&mut root, "retrogen", retrogen(target));
        }
        if noise {
            let kept = cells(at.ids, 0, 0, 0);
            let Tag::Compound(fields) = &mut root else {
                panic!("a chunk record is a compound")
            };
            let Some(Tag::List(sections)) = fields.get_str_mut("sections") else {
                panic!("a chunk record has sections")
            };
            for (section, container) in sections.iter_mut().zip(&kept.sections) {
                put(
                    section,
                    "noise_biomes",
                    encode_container(container, &at.biomes).unwrap(),
                );
            }
        }
        record_cells(&root, OVERWORLD, &at.biomes).unwrap()
    };
    assert_eq!(read("minecraft:structure_starts", None, true), None);
    assert_eq!(read("minecraft:empty", Some("minecraft:spawn"), true), None);
    assert_eq!(read("minecraft:noise_biomes", None, false), None);
    let kept = Some(Cells::of_noise(cells(at.ids, 0, 0, 0)));
    assert_eq!(read("minecraft:noise_biomes", None, true), kept);
    assert_eq!(read("minecraft:terrain", None, true), kept);
    for (status, target) in [
        ("minecraft:full", None),
        ("minecraft:noise_biomes", Some("minecraft:full")),
    ] {
        let origins = read(status, target, false).expect("its blocks have biomes");
        for quart in [[0, -16, 0], [3, -13, 2], [1, -9, 3], [2, 40, 2]] {
            let [x, y, z] = quart.map(|q| q * 4);
            assert_eq!(origins.get(quart), Some(blocks.biome(x, y, z)), "{quart:?}");
        }
    }
}

/// `save` with reports of its own: those of a folder made alone are the process's.
fn with_reports(mut save: SaveDir) -> SaveDir {
    let root = save.root.clone();
    save.set_save_reporting(root, "minecraft:overworld", Arc::default(), Arc::default());
    save
}
fn failure(save: &SaveDir) -> Option<(i32, i32)> {
    save.chunk_reports().take().load_failure
}

#[test]
fn a_chunk_that_cannot_be_read_is_reported_once_and_generated_again() {
    let at = Fixture::new();
    let broken = || Tag::compound([("palette", string("minecraft:plains"))]);
    for (status, full) in [("minecraft:full", true), ("minecraft:terrain", false)] {
        let save = with_reports(at.open());
        let mut root = at.record(0, 0);
        put(&mut root.tag, "status", string(status));
        put(
            &mut super::column_tests::sections(&mut root)[2],
            "biomes",
            broken(),
        );
        at.write(&save, 0, 0, root);
        let loaded = save.try_load(0, 0, &at.registry, &at.biomes);
        assert!(loaded.unwrap().is_none(), "{status}");
        assert_eq!(failure(&save), full.then_some((0, 0)), "{status}");
        assert!(at.proto(&save).is_none(), "{status}");
        assert_eq!(failure(&save), (!full).then_some((0, 0)), "{status}");
    }
    // A record without a status or with an unknown one reads: there is no chunk in it.
    for status in ["", "test:unknown"] {
        let save = with_reports(at.open());
        let mut root = at.record(0, 0);
        put(&mut root.tag, "status", string(status));
        at.write(&save, 0, 0, root);
        let loaded = save.try_load(0, 0, &at.registry, &at.biomes);
        assert!(loaded.unwrap().is_none(), "{status:?}");
        assert!(at.proto(&save).is_none(), "{status:?}");
        assert_eq!(failure(&save), None, "{status:?}");
    }
}

#[test]
fn a_failed_neighbour_read_is_reported_once() {
    let at = Fixture::new();
    at.write(&at.open(), 1, 0, at.record(1, 0));
    let save = with_reports(at.open());
    let region = save.root.join("region/r.0.0.mca");
    let mut bytes = fs::read(&region).unwrap();
    let sector = u32::from_be_bytes([0, bytes[4], bytes[5], bytes[6]]) as usize;
    // Its compression ID.
    bytes[sector * 4096 + 4] = 0;
    fs::write(&region, &bytes).unwrap();
    assert!(save.saved_noise_biomes(1, 0, &at.biomes).is_none());
    assert_eq!(failure(&save), Some((1, 0)));
    assert!(save.saved_noise_biomes(1, 0, &at.biomes).is_none());
    assert_eq!(failure(&save), None);
    // Written again it is read again.
    at.write(&save, 1, 0, at.record(1, 0));
    assert!(save.saved_noise_biomes(1, 0, &at.biomes).is_some());
}

/// Vanilla takes biomes it cannot look up as the chunk loads, and then fails to save the chunk.
#[test]
fn a_chunk_with_broken_biomes_loads_and_its_record_is_never_written_over() {
    let at = Fixture::new();
    let empty = Tag::compound([("palette", Tag::List(Vec::new()))]);
    let names = ["test:a", "test:b", "test:c"].map(string).to_vec();
    let past_the_end = Tag::compound([
        ("palette", Tag::List(names)),
        ("data", Tag::LongArray(vec![-1; 128])),
    ]);
    // A writer's own tables, with the same ids.
    let shared = Fixture::new();
    let encoding = Arc::new(Encoding {
        items: Default::default(),
        registry: Box::leak(Box::new(shared.registry)),
        biomes: Arc::new(shared.biomes),
        tables: None,
        shape: OVERWORLD,
    });
    for (status, key) in [
        ("minecraft:full", "biomes"),
        ("minecraft:terrain", "biomes"),
        ("minecraft:terrain", "noise_biomes"),
    ] {
        for broken in [&empty, &past_the_end] {
            let mut broken = broken.clone();
            if key == "noise_biomes" && broken.get("data").is_some() {
                put(&mut broken, "data", Tag::LongArray(vec![-1; 2]));
            }
            let mut root = at.record(0, 0);
            put(&mut root.tag, "status", string(status));
            let section = &mut super::column_tests::sections(&mut root)[2];
            let bottom = number(section.get("Y")).unwrap() as i32 * 16;
            put(section, key, broken);
            let save = with_reports(at.open());
            at.write(&save, 0, 0, root.clone());
            let (proto, full) = if status == "minecraft:full" {
                let chunk = at.load(&save);
                assert_blocks(&chunk);
                let plains = at.biomes.id("minecraft:plains");
                assert_eq!(chunk.biome(0, bottom, 0), plains);
                (None, chunk)
            } else {
                let proto = at.proto(&save).expect("the proto resumes");
                assert_blocks(&proto.column);
                let full = proto.column.clone();
                (Some(proto), full)
            };
            assert_eq!(failure(&save), None);
            if let Some(proto) = proto {
                let record = Record::Proto(Arc::new(proto), encoding.clone());
                save.queue(Folder::Region, vec![((0, 0), record)], true)
                    .unwrap();
                let kept = save.read_record_raw("region", 0, 0).unwrap();
                assert_eq!(kept, root, "{status} {key}");
            }
            let record = Record::Chunk(Arc::new(full), encoding.clone(), None);
            save.queue(Folder::Region, vec![((0, 0), record)], true)
                .unwrap();
            let kept = save.read_record_raw("region", 0, 0).unwrap();
            // Past its features the chunk no longer has the noise biomes.
            assert_eq!(kept == root, key == "biomes", "{status} {key}");
        }
    }
}

/// `SerializableChunkData.parse` reads a missing position as 0 0, and `read` puts the chunk where
/// its record was found.
#[test]
fn a_chunk_goes_where_its_record_is_found() {
    let at = Fixture::new();
    let save = at.open();
    let mut lost = at.record(0, 0);
    let Tag::Compound(fields) = &mut lost.tag else {
        panic!("a chunk record is a compound")
    };
    fields.remove_str("xPos");
    fields.remove_str("zPos");
    at.write(&save, 0, 0, lost.clone());
    at.write(&save, 2, 0, lost);
    at.write(&save, 3, 0, at.record(7, 7));
    for x in [0, 2, 3] {
        let chunk = save
            .try_load(x, 0, &at.registry, &at.biomes)
            .unwrap()
            .expect("the chunk loads");
        assert_eq!((chunk.x, chunk.z), (x, 0));
        assert_blocks(&chunk);
        let entity = chunk.block_entities[0].0;
        assert_eq!((entity.0 >> 4, entity.2 >> 4), (x, 0));
    }
}

/// 26.3 saved the chunks around its terrain with their biomes alone. Generation goes on from
/// those, and not from the biomes 26.4 would give the chunk.
#[test]
fn a_26_3_chunk_at_its_biomes_step_keeps_its_cells() {
    let at = Fixture::new();
    let save = at.open();
    let own = cells(at.ids, 0, 0, 0);
    let record = at.old_record(0, 0, "minecraft:biomes", &own);
    at.write(&save, 0, 0, record);
    at.write(&save, 1, 0, at.record(1, 0));
    let full = save.try_load(0, 0, &at.registry, &at.biomes);
    assert!(full.unwrap().is_none());
    assert!(at.proto(&save).is_none());
    let kept = |x| save.kept_noise_biomes(x, 0, &at.biomes);
    assert_eq!(kept(0), Some(own));
    assert_eq!(kept(1), None, "a full chunk has none");
    assert_eq!(kept(2), None, "it is not saved");
}

/// The path of a level can hold any name, that of the folder of all levels included.
#[test]
fn an_old_chunk_of_a_level_with_dimensions_in_its_path_is_upgraded() {
    let at = Fixture::new();
    let world = at.world.path();
    let ownership = ownership_log::WorldOwnership::open(world).unwrap().shared();
    let handle = root::RootHandle::bound(world.to_path_buf(), ownership);
    for id in ["mod:dimensions/x", "mod:a/dimensions/b/c"] {
        let key = sunrise_core::level_key::LevelKey::parse(id).unwrap();
        let storage = handle.level_storage(key).unwrap();
        let context = DatafixContext::of_level(storage.dir(), key.id()).unwrap();
        assert_eq!(context.dimension, id);
        let save = SaveDir::new_bound(&storage, OVERWORLD, Some(Default::default()));
        let own = cells(at.ids, 0, 0, 0);
        let mut record = at.old_record(0, 0, "minecraft:full", &own);
        save.upgrade_record(Folder::Region, &mut record).unwrap();
        assert_eq!(loaded_status(&record), Some(ChunkStatus::Full), "{id}");
    }
}

/// A folder opened without its level's key names two levels when its path has a `dimensions` of its
/// own: only the world's `level.dat` tells which, and without one the chunk is refused.
#[test]
fn a_folder_that_could_be_two_levels_needs_its_worlds_level_dat() {
    let dir = tempfile::tempdir().unwrap();
    let id = |dimension: &str| {
        let root = dimension_dir(dir.path(), dimension);
        DatafixContext::of_folder(&root).map(|context| context.dimension)
    };
    assert_eq!(id("mod:a/b").as_deref(), Some("mod:a/b"));
    assert_eq!(id("mod:dimensions/a/b"), None);
    fs::write(dir.path().join("level.dat"), b"").unwrap();
    for dimension in ["mod:a/b", "mod:dimensions/a/b", "minecraft:the_end"] {
        assert_eq!(id(dimension).as_deref(), Some(dimension));
    }
}

/// The world's table has a data pack's biomes, under ids the game's own table gives to others.
#[test]
fn each_biome_table_gets_the_cells_in_its_own_ids() {
    let at = Fixture::new();
    let null = serde_json::Value::Null;
    let world = at.biomes.with_packs([("test:d", &null)]).unwrap();
    let packed = world.id("test:d");
    assert_ne!(packed, at.ids[3]);
    let save = at.open();
    let own = at.old_record(0, 0, "minecraft:full", &cells(at.ids, 0, 0, 0));
    at.write(&save, 0, 0, own);
    let game = save.saved_noise_biomes(0, 0, &at.biomes).unwrap();
    let level = save.saved_noise_biomes(0, 0, &world).unwrap();
    let mut found = 0;
    for y in -16..80 {
        for i in 0..16 {
            let quart = [i & 3, y, i >> 2];
            let id = level.get(quart).unwrap();
            assert_eq!(
                at.biomes.saved_name(game.get(quart).unwrap()),
                world.saved_name(id),
                "{quart:?}"
            );
            found += usize::from(id == packed);
        }
    }
    assert!(found > 0);
    assert_eq!(world.name(packed), "test:d");
}

/// A search for portals needs blocks alone.
#[test]
fn portal_blocks_of_an_old_chunk_are_found_without_its_upgrade() {
    let at = Fixture::new();
    let save = at.open();
    let own = at.old_record(0, 0, "minecraft:full", &cells(at.ids, 0, 0, 0));
    at.write(&save, 0, 0, own);
    save.set_biome_upgrade(BiomeUpgrade {
        zoom: BiomeZoom::new(SEED),
        generated: Box::new(|x, z| panic!("asked for {x} {z}")),
    });
    let chest = |state: BlockStateId| state == BlockStateId(1);
    let found = save.saved_portal_blocks(0, 0, &at.registry, &at.biomes, chest);
    assert_eq!(*found, [BlockPos::new(CHEST.0, CHEST.1, CHEST.2)]);
}

#[test]
fn kept_cells_are_bounded_and_never_from_before_a_write() {
    let cache = NoiseCells::default();
    let (_, biomes) = super::loot_tests::fixture();
    let cells = Some(Arc::new(Cells::of_noise(NoiseBiomes {
        min_section: 0,
        sections: vec![PalettedContainer::new(NOISE_BIOME_STRATEGY, 1)],
    })));
    let writes = cache.writes();
    for x in 0..3000 {
        cache.keep((x, 0), &biomes, cells.clone(), writes);
    }
    let found = (0..3000)
        .filter(|&x| cache.get((x, 0), &biomes).is_some())
        .count();
    assert!((HALF..=2 * HALF).contains(&found), "{found}");
    assert!(cache.get((2999, 0), &biomes).is_some());
    cache.written(Folder::Entities, [(2999, 0)].into_iter());
    assert!(cache.get((2999, 0), &biomes).is_some());
    cache.written(Folder::Region, [(2999, 0)].into_iter());
    assert!(cache.get((2999, 0), &biomes).is_none());
    // Read before that write: it may be the record the write replaced.
    cache.keep((2999, 0), &biomes, cells.clone(), writes);
    assert!(cache.get((2999, 0), &biomes).is_none());
    cache.keep((2999, 0), &biomes, cells.clone(), cache.writes());
    assert!(cache.get((2999, 0), &biomes).is_some());
}
