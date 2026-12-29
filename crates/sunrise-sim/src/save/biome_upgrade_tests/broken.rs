//! Saved chunks with biomes that have no value: they load, and nothing saves or spreads what
//! stands in for those biomes.
use super::*;
use crate::save::chunk_disk_tests;

/// The section whose container is broken, counted from the bottom.
const BROKEN: usize = 2;

/// An empty palette, and `words` of indices past the end of one, each without a value anywhere.
fn containers(words: usize) -> [Tag; 2] {
    let names = ["test:a", "test:b", "test:c"].map(string).to_vec();
    [
        Tag::compound([("palette", Tag::List(Vec::new()))]),
        Tag::compound([
            ("palette", Tag::List(names)),
            ("data", Tag::LongArray(vec![-1; words])),
        ]),
    ]
}
/// The tables writers share, with the ids of every fixture.
fn tables() -> (&'static BlockRegistry, Arc<Biomes>) {
    let shared = Fixture::new();
    (
        Box::leak(Box::new(shared.registry)),
        Arc::new(shared.biomes),
    )
}
fn break_section(root: &mut NamedTag, container: Tag) {
    put(
        &mut super::super::column_tests::sections(root)[BROKEN],
        "biomes",
        container,
    );
}

/// Vanilla fails every save of such a chunk: whoever asks, the region file keeps its bytes, the
/// failure is reported and an unload goes on.
#[test]
fn no_write_path_replaces_a_record_with_broken_biomes() {
    let run = |listened: bool| {
        let (registry, biomes) = tables();
        for container in containers(128) {
            let at = Fixture::new();
            let save = with_reports(at.open());
            if listened {
                chunk_disk_tests::context(&save);
            }
            let mut root = at.record(0, 0);
            break_section(&mut root, container);
            at.write(&save, 0, 0, root.clone());
            let region = save.root.join("region/r.0.0.mca");
            let bytes = fs::read(&region).unwrap();
            let chunk = save.try_load(0, 0, registry, &biomes).unwrap().unwrap();
            let proto = || SavedProto {
                column: chunk.clone(),
                decorated: true,
                block_entities: Vec::new(),
                entities: Vec::new(),
                noise_biomes: None,
            };
            let chunks = [Arc::new(chunk.clone())];
            let evict = || {
                let refused =
                    save.save_eviction(&chunks, registry, &biomes, Vec::new(), Vec::new());
                assert!(refused.unwrap().is_empty(), "it unloads all the same");
            };
            let writes: [(&str, &dyn Fn()); 4] = [
                ("save", &|| {
                    save.save(&chunks, registry, &biomes).unwrap();
                }),
                ("save_later", &|| {
                    save.save_later(&chunks, registry, &biomes).unwrap();
                }),
                ("save_eviction", &evict),
                ("save_protos", &|| {
                    save.save_protos(vec![proto()], registry, &biomes).unwrap();
                }),
            ];
            for (path, write) in writes {
                let failures = save.record_save_failures();
                write();
                save.flush().unwrap();
                assert_eq!(save.record_save_failures(), failures + 1, "{path}");
                assert_eq!(fs::read(&region).unwrap(), bytes, "{path}");
            }

            let [broken] = chunks;
            let healthy = Arc::new(at.chunk(1, 0));
            save.save_later(&[broken, healthy], registry, &biomes)
                .unwrap();
            save.retire().unwrap();
            let reopened = at.open();
            assert_eq!(reopened.read_record_raw("region", 0, 0), Some(root));
            assert!(reopened.read_record_raw("region", 1, 0).is_some());
        }
    };
    run(false);
    chunk_disk_tests::with_listener(|saves, _| {
        run(true);
        assert!(saves.load(Ordering::Relaxed) > 0);
    });
}

/// A broken 26.3 chunk gives its neighbours the cells that have a value and no stand-in for the
/// others, whichever of the two loads first, and says so once.
#[test]
fn a_broken_old_chunk_gives_its_neighbours_only_the_cells_with_a_value() {
    crate::test_log::install();
    for (container, order) in containers(2)
        .into_iter()
        .flat_map(|container| [[0, 1], [1, 0]].map(|order| (container.clone(), order)))
    {
        let at = Fixture::new();
        let save = at.open();
        let ids = at.ids;
        let mut root = at.old_record(0, 0, "minecraft:full", &cells(ids, 0, 0, 0));
        break_section(&mut root, container);
        at.write(&save, 0, 0, root.clone());
        let east = at.old_record(1, 0, "minecraft:full", &cells(ids, 1, 0, 0));
        at.write(&save, 1, 0, east);
        save.set_biome_upgrade(BiomeUpgrade {
            zoom: BiomeZoom::new(SEED),
            generated: Box::new(move |x, z| Some(cells(ids, x, z, 1))),
        });
        crate::test_log::clear();
        let mut loaded = order.map(|x| {
            let chunk = save.try_load(x, 0, &at.registry, &at.biomes);
            chunk.unwrap().unwrap()
        });
        loaded.sort_by_key(|chunk| chunk.x);
        assert!(save.stored_chunk(0, 0, &at.registry, &at.biomes).is_some());
        let reports = crate::test_log::records()
            .into_iter()
            .filter(|(_, line)| line.contains("saved chunk 0 0: some of its biomes have no value"));
        assert_eq!(reports.count(), 1, "{order:?}");

        let zoom = BiomeZoom::new(SEED);
        let bottom = OVERWORLD.min_section() + BROKEN as i32;
        let mut generated = 0;
        for (chunk, own) in loaded.iter().zip(0..) {
            for y in OVERWORLD.min_y..OVERWORLD.max_y() {
                for (x, z) in (0..16).flat_map(|x| (0..16).map(move |z| (own * 16 + x, z))) {
                    let [qx, qy, qz] = zoom.quart_at_block(BlockPos::new(x, y, z));
                    let at = (qx >> 2, qz >> 2);
                    let broken = at == (0, 0) && qy >> 2 == bottom;
                    let saved = matches!(at, (0 | 1, 0)) && !broken;
                    let biome = cell(ids, [qx, qy.clamp(-16, 79), qz], i32::from(!saved));
                    let missing = broken && own == 0;
                    generated += usize::from(broken && own == 1);
                    let section = &chunk.sections[chunk.section_index(y).unwrap()];
                    assert_eq!(
                        section.biomes.value(crate::chunk::index(x, y, z)),
                        (!missing).then_some(u32::from(biome)),
                        "{x} {y} {z}"
                    );
                }
            }
        }
        assert!(generated > 0, "the healthy chunk reads broken cells");
        for chunk in loaded {
            save.save(&[Arc::new(chunk)], &at.registry, &at.biomes)
                .unwrap();
        }
        assert_eq!(save.read_record_raw("region", 0, 0), Some(root));
        let east = save.read_record_raw("region", 1, 0).unwrap();
        assert_eq!(loaded_status(&east), Some(ChunkStatus::Full));
        assert_eq!(record_kind(&east.tag).0, RecordKind::Full);
    }
}

/// New terrain blends with the blocks of a broken chunk, and with each biome that has a value.
#[test]
fn a_broken_chunk_is_stored_for_blending_with_its_missing_biomes_marked() {
    for container in containers(2) {
        let at = Fixture::new();
        let save = at.open();
        let whole = cells(at.ids, 0, 0, 0);
        let mut root = at.old_record(0, 0, "minecraft:full", &whole);
        break_section(&mut root, container);
        at.write(&save, 0, 0, root);
        let stored = save.stored_chunk(0, 0, &at.registry, &at.biomes);
        let (chunk, noise) = stored.expect("its blocks are readable");
        assert_blocks(&chunk);
        let extras = &chunk.saved.as_deref().unwrap().root;
        assert!(extras.get_str("blending_data").is_some());
        let noise = noise.expect("it keeps its noise biomes");
        for (index, (read, saved)) in noise.sections.iter().zip(&whole.sections).enumerate() {
            for cell in 0..64 {
                let expected = (index != BROKEN).then(|| saved.get(cell));
                assert_eq!(read.value(cell), expected, "{index} {cell}");
            }
        }
    }
}

/// A Nether column is wider than its level, and a record's sections past the level are ignored.
#[test]
fn a_broken_section_outside_the_level_does_not_stop_a_save() {
    let (registry, biomes) = tables();
    for container in containers(128) {
        let world = tempfile::tempdir().unwrap();
        let root = dimension_dir(world.path(), "minecraft:the_nether");
        let save = with_reports(SaveDir::new(
            root,
            LevelShape::NETHER,
            Some(Default::default()),
        ));
        let mut record = Fixture::new().record(0, 0);
        let sections = super::super::column_tests::sections(&mut record);
        let at = |sections: &[Tag], y| {
            let found = |section: &Tag| number(section.get("Y")) == Some(y);
            sections.iter().position(found).expect("a saved section")
        };
        let outside = at(sections, -2);
        put(&mut sections[outside], "biomes", container.clone());
        let inside = at(sections, 1);
        let mut broken = record.clone();
        save.write_records("region", vec![((0, 0), Some(record))], true)
            .unwrap();

        let mut chunk = save.try_load(0, 0, registry, &biomes).unwrap().unwrap();
        chunk.set(1, 70, 1, 1);
        let failures = save.record_save_failures();
        save.save(&[Arc::new(chunk)], registry, &biomes).unwrap();
        save.flush().unwrap();
        assert_eq!(save.record_save_failures(), failures);
        let again = save.try_load(0, 0, registry, &biomes).unwrap().unwrap();
        assert_eq!(again.get(1, 70, 1), 1, "the edit is saved");

        // Inside the level the same container still refuses the save.
        let sections = super::super::column_tests::sections(&mut broken);
        put(&mut sections[inside], "biomes", container);
        save.write_records("region", vec![((0, 0), Some(broken.clone()))], true)
            .unwrap();
        let chunk = save.try_load(0, 0, registry, &biomes).unwrap().unwrap();
        save.save(&[Arc::new(chunk)], registry, &biomes).unwrap();
        save.flush().unwrap();
        assert_eq!(save.record_save_failures(), failures + 1);
        assert_eq!(save.read_record_raw("region", 0, 0), Some(broken));
    }
}

/// Noise biomes are saved until a chunk's `features` step, so only until then do they refuse it.
#[test]
fn a_proto_with_broken_noise_biomes_is_saved_once_it_is_decorated() {
    let (registry, biomes) = tables();
    let at = Fixture::new();
    let save = with_reports(at.open());
    let mut noise = cells(at.ids, 0, 0, 0);
    noise.sections[BROKEN].unset(5, u32::from(at.ids[0]));
    let write = |decorated| {
        let proto = SavedProto {
            column: at.chunk(0, 0),
            decorated,
            block_entities: Vec::new(),
            entities: Vec::new(),
            noise_biomes: Some(noise.clone()),
        };
        let failures = save.record_save_failures();
        save.save_protos(vec![proto], registry, &biomes).unwrap();
        save.flush().unwrap();
        save.record_save_failures() - failures
    };
    assert_eq!(write(false), 1);
    assert_eq!(save.read_record_raw("region", 0, 0), None);
    assert_eq!(write(true), 0);
    let saved = save.read_record_raw("region", 0, 0).expect("it is saved");
    assert_eq!(loaded_status(&saved), Some(ChunkStatus::Features));
}

/// The same loaded chunk is saved again once its last biome without a value is replaced.
#[test]
fn a_repaired_chunk_is_saved_and_gives_its_cells_again() {
    for container in containers(128) {
        let at = Fixture::new();
        let save = at.open();
        let mut root = at.record(0, 0);
        break_section(&mut root, container);
        at.write(&save, 0, 0, root.clone());
        let mut chunk = at.load(&save);
        let cells = || save.saved_noise_biomes(0, 0, &at.biomes);
        assert!(cells().is_none());
        let bottom = OVERWORLD.min_y + BROKEN as i32 * 16;
        let blocks = || (0..4096).map(|i| (i & 15, bottom + (i >> 8), i >> 4 & 15));
        let last = blocks().next_back().unwrap();
        for (x, y, z) in blocks().filter(|&block| block != last) {
            chunk.set_biome(x, y, z, at.ids[1]);
        }
        let write = |chunk: &Chunk| {
            save.save(&[Arc::new(chunk.clone())], &at.registry, &at.biomes)
                .unwrap();
        };
        write(&chunk);
        assert_eq!(save.read_record_raw("region", 0, 0), Some(root));

        // Even the biome it read as is a biome once it is set.
        let (x, y, z) = last;
        chunk.set_biome(x, y, z, chunk.biome(x, y, z));
        write(&chunk);
        let again = at.load(&save);
        assert!(
            again
                .sections
                .iter()
                .zip(&chunk.sections)
                .all(|(a, b)| a.biomes == b.biomes)
        );
        assert!(!again.sections[BROKEN].biomes.has_missing());
        assert_eq!(cells().unwrap().get([0, bottom >> 2, 0]), Some(at.ids[1]));
    }
}
