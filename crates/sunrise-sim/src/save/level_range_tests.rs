//! A chunk's record holds what its level has: sections past the level's own height are ignored.
use super::*;

const CHEST: u32 = 1;

fn chest(y: i32) -> Tag {
    Tag::compound([
        ("id", string("minecraft:chest")),
        ("x", Tag::Int(3)),
        ("y", Tag::Int(y)),
        ("z", Tag::Int(9)),
        ("Items", Tag::List(Vec::new())),
    ])
}
fn list<'a>(root: &'a mut NamedTag, key: &str) -> &'a mut Vec<Tag> {
    let Tag::Compound(fields) = &mut root.tag else {
        panic!("a chunk record is a compound")
    };
    match fields.get_str_mut(key) {
        Some(Tag::List(list)) => list,
        _ => panic!("no {key}"),
    }
}

/// `SerializableChunkData.parse`, for the Nether and for a dimension type's own height: whatever a
/// section outside the level holds, the chunk loads, keeps its blocks and is saved without it.
#[test]
fn sections_outside_the_level_are_ignored_and_those_inside_must_be_readable() {
    let (registry, biomes) = super::loot_tests::fixture();
    let registry: &'static BlockRegistry = Box::leak(Box::new(registry));
    let biomes = Arc::new(biomes);
    crate::test_log::install();
    let unreadable = || Tag::compound([("palette", string("minecraft:plains"))]);
    let chests = registry.state(BlockStateId(CHEST)).unwrap().to_nbt();
    let readable = Tag::compound([("palette", Tag::List(vec![chests]))]);
    let custom = LevelShape::new(-128, 256, 256, true, false).unwrap();
    for (shape, outside) in [
        (LevelShape::NETHER, -2),
        (LevelShape::NETHER, 17),
        (custom, 10),
    ] {
        let bottom = shape.min_y;
        let top = shape.max_y() - 1;
        let mut chunk = Chunk::with_layout(0, 0, shape.column());
        assert!(chunk.section_index(outside * 16).is_some());
        for y in [bottom, top] {
            chunk.set(3, y, 9, CHEST);
        }
        let mut record = encode_with(&chunk, registry, &biomes, None, shape, &Default::default());
        *list(&mut record, "block_entities") = [bottom, top, outside * 16].map(chest).to_vec();
        for blocks in [unreadable(), readable.clone()] {
            let world = tempfile::tempdir().unwrap();
            let save = SaveDir::new(
                dimension_dir(world.path(), "test:level"),
                shape,
                Some(Default::default()),
            );
            let with_section = |y: i32| {
                let mut record = record.clone();
                let sections = list(&mut record, "sections");
                sections.retain(|section| number(section.get("Y")) != Some(i64::from(y)));
                sections.push(Tag::compound([
                    ("Y", Tag::Byte(y as i8)),
                    ("block_states", blocks.clone()),
                    ("biomes", unreadable()),
                ]));
                save.write_records("region", vec![((0, 0), Some(record))], true)
                    .unwrap();
            };
            let load = || save.try_load(0, 0, registry, &biomes).unwrap();
            let check = |chunk: &Chunk| {
                for y in [bottom, top] {
                    assert_eq!(chunk.get(3, y, 9), CHEST, "{y}");
                }
                assert_eq!(chunk.get(3, outside * 16, 9), 0);
                let found: Vec<_> = chunk.block_entities.iter().map(|(at, _)| at.1).collect();
                assert_eq!(found, [bottom, top]);
                assert!(chunk.saved.as_deref().unwrap().block_entities.is_empty());
            };

            let warnings = || {
                let level = save.root.display().to_string();
                let lines = crate::test_log::records().into_iter();
                lines
                    .filter(|(at, line)| *at == log::Level::Warn && line.contains(&level))
                    .filter(|(_, line)| line.contains(&format!("y {bottom} to {top}:")))
                    .count()
            };

            with_section(bottom >> 4);
            assert!(load().is_none(), "a section of the level is unreadable");
            assert_eq!(warnings(), 0, "it has none outside the level");
            with_section(outside);
            load().expect("a second load reports nothing new");
            let chunk = load().expect("the level's own sections are readable");
            check(&chunk);
            save.save(&[Arc::new(chunk)], registry, &biomes).unwrap();
            save.flush().unwrap();
            let mut saved = save.read_record_raw("region", 0, 0).unwrap();
            assert_eq!(list(&mut saved, "sections").len(), shape.section_count());
            assert_eq!(list(&mut saved, "block_entities").len(), 2);
            check(&load().expect("the saved chunk"));
            assert_eq!(warnings(), 1, "one for the level");
        }
    }
}
