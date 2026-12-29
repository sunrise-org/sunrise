use super::column_load::{RecordKind, record_kind};
use super::*;
use crate::chunk::{NOISE_BIOME_STRATEGY, NoiseBiomes};
use sunrise_world::retrogen::RetroGen;

const SECTION_YS: std::ops::Range<i32> = -4..20;
/// The chunk of every fixture here.
const AT: (i32, i32) = (3, -2);

struct Fixture {
    registry: BlockRegistry,
    biomes: Biomes,
    tables: SaveTables,
}
impl Fixture {
    /// Air and chests as the only blocks; every biome but plains is a saved name of its own.
    fn new() -> Self {
        let (registry, biomes) = super::loot_tests::fixture();
        let names = ["minecraft:air", "minecraft:chest"].map(str::to_owned);
        let tables = SaveTables {
            block_ids: names.iter().cloned().zip(0u16..).collect(),
            block_names: names.into(),
            default_state: vec![true; 2],
            block_entity: Vec::new(),
            heightmaps: crate::assets::Properties::for_tests(&[
                (true, false, false, false),
                (false, false, true, true),
            ]),
            air: 0,
            poi: vec![None; 2],
        };
        Self {
            registry,
            biomes,
            tables,
        }
    }
    fn classify(&self, root: &NamedTag) -> SavedColumn {
        let shape = LevelShape::OVERWORLD;
        classify_column(
            root,
            AT,
            &self.registry,
            &self.biomes,
            Some(&self.tables),
            shape,
        )
    }
    fn readonly(&self, root: &NamedTag) -> std::result::Result<Option<ReadonlyColumn>, String> {
        let shape = LevelShape::OVERWORLD;
        decode_readonly_full(root, AT, &self.registry, &self.biomes, shape)
    }
    fn decode_with(&self, root: &NamedTag) -> Option<Chunk> {
        let layout = ColumnLayout::VANILLA;
        let tables = Some(&self.tables);
        decode_with(root, &self.registry, &self.biomes, tables, layout)
    }
    fn upgrade(&self, root: &NamedTag) -> ColumnUpgrade {
        match self.classify(root) {
            SavedColumn::Upgrade(upgrade) => upgrade,
            _ => panic!("not an upgrade"),
        }
    }
    fn encode_full(&self, chunk: &Chunk) -> NamedTag {
        let shape = LevelShape::OVERWORLD;
        let tables = Some(&self.tables);
        let items = Default::default();
        encode_with(chunk, &self.registry, &self.biomes, tables, shape, &items)
    }
    fn encode_proto(&self, proto: &SavedProto) -> NamedTag {
        let shape = LevelShape::OVERWORLD;
        let tables = Some(&self.tables);
        let items = Default::default();
        encode_proto(proto, &self.registry, &self.biomes, tables, shape, &items)
    }
    fn name(&self, id: u16) -> String {
        self.biomes.saved_name(id).into_owned()
    }
}

/// `SimpleBitStorage`: values of `bits` bits from the low end of each long, never across two.
fn packed(bits: usize, values: impl Iterator<Item = u64>) -> Tag {
    let values: Vec<u64> = values.collect();
    let word = |chunk: &[u64]| {
        let bits = chunk.iter().enumerate().map(|(i, v)| v << (i * bits));
        bits.fold(0, |word, value| word | value) as i64
    };
    Tag::LongArray(values.chunks(64 / bits).map(word).collect())
}
/// A saved container whose entry `i` is `test:<prefix>_<i % distinct>`, `bits` wide.
fn container(prefix: &str, entries: u64, distinct: u64, bits: usize) -> Tag {
    let names = (0..distinct).map(|i| string(&format!("test:{prefix}_{i}")));
    let mut fields = vec![("palette", Tag::List(names.collect()))];
    if distinct > 1 {
        fields.push(("data", packed(bits, (0..entries).map(|i| i % distinct))));
    }
    Tag::compound(fields)
}
/// Biomes per block, with palettes of 1, 2, 4 and 5 bits above the bottom section.
fn block_biomes(y: i32) -> Tag {
    let (distinct, bits) = match y {
        -3 => (2, 1),
        -2 => (4, 2),
        -1 => (9, 4),
        0 => (17, 5),
        _ => (1, 0),
    };
    container("block", 4096, distinct, bits)
}
/// Biomes per 4x4x4 cell; the last width is past the palettes kept in memory.
fn cell_biomes(y: i32) -> Tag {
    let (distinct, bits) = match y {
        -3 => (2, 1),
        -2 => (4, 2),
        -1 => (5, 3),
        0 => (9, 4),
        _ => (1, 0),
    };
    container("cell", 64, distinct, bits)
}
/// A chunk record: chests in the bottom section, air above. `biomes` gives each section's
/// biome fields.
fn record(status: &str, biomes: impl Fn(i32) -> Vec<(&'static str, Tag)>) -> NamedTag {
    let sections = SECTION_YS
        .map(|y| {
            let block = if y == -4 {
                "minecraft:chest"
            } else {
                "minecraft:air"
            };
            let palette = Tag::List(vec![string(block)]);
            let mut fields = biomes(y);
            fields.push(("Y", Tag::Byte(y as i8)));
            fields.push(("block_states", Tag::compound([("palette", palette)])));
            Tag::compound(fields)
        })
        .collect();
    let tick = |id| {
        Tag::List(vec![Tag::compound([
            ("i", string(id)),
            ("x", Tag::Int(50)),
            ("y", Tag::Int(-60)),
            ("z", Tag::Int(-20)),
            ("t", Tag::Int(5)),
            ("p", Tag::Int(-1)),
        ])])
    };
    let heights = || packed(9, (0..256).map(|_| 16));
    let maps = [
        "WORLD_SURFACE",
        "OCEAN_FLOOR",
        "MOTION_BLOCKING",
        "MOTION_BLOCKING_NO_LEAVES",
    ];
    let empty = || Tag::Compound(Compound::new());
    NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            ("xPos", Tag::Int(AT.0)),
            ("yPos", Tag::Int(-4)),
            ("zPos", Tag::Int(AT.1)),
            ("LastUpdate", Tag::Long(99)),
            ("InhabitedTime", Tag::Long(7)),
            ("status", string(status)),
            ("sections", Tag::List(sections)),
            ("block_entities", Tag::List(Vec::new())),
            ("block_ticks", tick("minecraft:chest")),
            ("fluid_ticks", tick("minecraft:water")),
            (
                "PostProcessing",
                Tag::List(vec![Tag::List(Vec::new()); SECTION_YS.len()]),
            ),
            ("Heightmaps", Tag::compound(maps.map(|m| (m, heights())))),
            (
                "structures",
                Tag::compound([("References", empty()), ("starts", empty())]),
            ),
        ]),
    }
}
fn full_record() -> NamedTag {
    record("minecraft:full", |y| vec![("biomes", block_biomes(y))])
}
/// A record with a cell's biome only, as 26.3 saved it.
fn old_record(status: &str) -> NamedTag {
    let mut root = record(status, |y| vec![("biomes", cell_biomes(y))]);
    put(&mut root.tag, "DataVersion", Tag::Int(5115));
    remove(&mut root.tag, "status");
    put(&mut root.tag, "Status", string(status));
    root
}
/// [`old_record`] through the version upgrade.
fn upgraded_record(status: &str) -> NamedTag {
    let mut root = old_record(status);
    let generator = Some("minecraft:noise");
    sunrise_world::datafix::update_chunk(&mut root.tag, "minecraft:overworld", generator);
    root
}
fn remove(tag: &mut Tag, key: &str) {
    let Tag::Compound(map) = tag else {
        panic!("no compound")
    };
    map.remove_str(key).expect("the key");
}
pub(super) fn sections(root: &mut NamedTag) -> &mut Vec<Tag> {
    match &mut root.tag {
        Tag::Compound(map) => match map.get_str_mut("sections") {
            Some(Tag::List(sections)) => sections,
            _ => panic!("no sections"),
        },
        _ => panic!("no compound"),
    }
}
fn retrogen(target: &str, rerun: &[&str]) -> Tag {
    Tag::compound([
        ("target_status", string(target)),
        (
            "statuses_to_rerun",
            Tag::List(rerun.iter().map(|status| string(status)).collect()),
        ),
    ])
}
/// Every compound key in `tag`.
fn keys(tag: &Tag, found: &mut Vec<String>) {
    match tag {
        Tag::Compound(map) => {
            for (key, value) in map {
                found.push(key.to_string_lossy());
                keys(value, found);
            }
        }
        Tag::List(values) => values.iter().for_each(|value| keys(value, found)),
        _ => {}
    }
}

#[test]
fn a_full_26_4_record_is_written_back_tag_exact() {
    let f = Fixture::new();
    let root = full_record();
    let SavedColumn::Full(chunk) = f.classify(&root) else {
        panic!("not a full chunk")
    };
    // Entry 18 of the section at 0: x 2, z 1.
    assert_eq!(f.name(chunk.biome(2, 0, 1)), "test:block_1");
    assert_eq!(f.name(chunk.biome(1, -48, 0)), "test:block_1");
    assert_eq!(f.encode_full(&chunk), root);
}

#[test]
fn a_terrain_proto_is_written_back_tag_exact() {
    let f = Fixture::new();
    let mut root = record("minecraft:terrain", |y| {
        vec![
            ("biomes", block_biomes(y)),
            ("noise_biomes", cell_biomes(y)),
        ]
    });
    let mut upgrade = retrogen(
        "minecraft:spawn",
        &[
            "minecraft:biomes",
            "minecraft:terrain",
            "minecraft:features",
        ],
    );
    put(&mut upgrade, "has_below_zero_retrogen", Tag::Byte(1));
    put(&mut upgrade, "missing_bedrock", Tag::LongArray(vec![0, 6]));
    put(&mut root.tag, "retrogen", upgrade);
    let entity = Tag::compound([("id", string("minecraft:elder_guardian"))]);
    put(&mut root.tag, "entities", Tag::List(vec![entity]));
    let mut marks = vec![Tag::List(Vec::new()); SECTION_YS.len()];
    marks[2] = Tag::List(vec![Tag::Short(0x123)]);
    put(&mut root.tag, "PostProcessing", Tag::List(marks));
    let SavedColumn::Proto(mut proto) = f.classify(&root) else {
        panic!("not a proto chunk")
    };
    assert_eq!(loaded_status(&root), Some(ChunkStatus::Terrain));
    assert!(!proto.decorated);
    assert_eq!(f.encode_proto(&proto), root);
    // Its features step drops the noise biomes, and reaching the target ends the upgrade.
    proto.decorated = true;
    let decorated = f.encode_proto(&proto).tag;
    let mut written = Vec::new();
    keys(&decorated, &mut written);
    assert!(!written.contains(&"noise_biomes".to_owned()));
    assert!(decorated.get("retrogen").is_some());
    let extras = Arc::make_mut(proto.column.saved.as_mut().unwrap());
    let reached = retrogen("minecraft:features", &["minecraft:terrain"]);
    extras.root.insert("retrogen".into(), reached);
    assert!(f.encode_proto(&proto).tag.get("retrogen").is_none());
}

#[test]
fn old_status_keys_are_not_written() {
    let f = Fixture::new();
    let mut chunk = Chunk::empty(AT.0, AT.1);
    let mut extras = ChunkExtras::default();
    for key in ["Status", "below_zero_retrogen", "retrogen", "status"] {
        extras.root.insert(key.into(), string("minecraft:light"));
    }
    chunk.saved = Some(Arc::new(extras));
    let root = f.encode_full(&chunk);
    let mut written = Vec::new();
    keys(&root.tag, &mut written);
    for key in ["Status", "below_zero_retrogen", "retrogen", "noise_biomes"] {
        assert!(!written.contains(&key.to_owned()), "{key}");
    }
    assert_eq!(root.tag.get("status"), Some(&string("minecraft:full")));
}

#[test]
fn a_record_without_a_status_is_not_readable() {
    let f = Fixture::new();
    for status in [None, Some(Tag::Int(10)), Some(string(""))] {
        let mut root = full_record();
        remove(&mut root.tag, "status");
        if let Some(status) = status {
            put(&mut root.tag, "status", status);
        }
        // The old key says nothing any more.
        put(&mut root.tag, "Status", string("minecraft:full"));
        assert!(matches!(
            record_kind(&root.tag),
            (RecordKind::Unusable, Some(_))
        ));
        assert!(matches!(f.classify(&root), SavedColumn::Unusable(None)));
        assert!(f.decode_with(&root).is_none());
        assert!(f.readonly(&root).is_err());
        assert_eq!(loaded_status(&root), None);
    }
}

#[test]
fn a_full_26_3_record_waits_for_its_biomes_step() {
    let f = Fixture::new();
    let root = upgraded_record("minecraft:full");
    assert_eq!(loaded_status(&root), Some(ChunkStatus::Full));
    assert!(f.decode_with(&root).is_none(), "it has no biomes yet");
    let Ok(Some(ReadonlyColumn::Upgrade(readonly))) = f.readonly(&root) else {
        panic!("not an upgrade")
    };
    let mut upgrade = f.upgrade(&root);
    assert_eq!(readonly.cells, upgrade.cells);
    // Cells 1 and 6 of the section at -1, whose entries repeat after five.
    let cell = |quart| f.name(upgrade.cells.get(quart).expect("the cell has a biome"));
    assert_eq!(cell([13, -4, -8]), "test:cell_1");
    assert_eq!(cell([14, -4, -7]), "test:cell_1");
    assert_eq!(cell([14, -4, -8]), "test:cell_2");
    assert_eq!(upgrade.column_mut().get(0, -64, 0), 1);
    upgrade.column_mut().set_biome(5, 70, 5, 0);
    let SavedColumn::Full(chunk) = upgrade.finish() else {
        panic!("not a full chunk")
    };
    assert_eq!((chunk.get(15, -49, 15), chunk.get(0, -48, 0)), (1, 0));
    assert_eq!(chunk.saved.as_ref().unwrap().block_ticks.len(), 1);
    let saved = f.encode_full(&chunk).tag;
    assert_eq!(saved.get("status"), Some(&string("minecraft:full")));
    assert!(saved.get("retrogen").is_none());
}

/// Outside `dimensions/` nothing says which dimension's fixes an older chunk needs.
#[test]
fn an_older_chunk_outside_a_dimension_folder_is_refused_not_generated_again() {
    let f = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let old = old_record("minecraft:full");
    let shape = LevelShape::OVERWORLD;
    let elsewhere = SaveDir::new(dir.path().join("elsewhere"), shape, None);
    let level = SaveDir::new(
        dimension_dir(dir.path(), "minecraft:overworld"),
        shape,
        None,
    );
    for save in [&elsewhere, &level] {
        save.write_records("region", vec![(AT, Some(old.clone()))], true)
            .unwrap();
    }
    let error = elsewhere
        .region_record(AT, true, Record::tag)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&elsewhere.root.display().to_string()),
        "{error}"
    );
    let load = |save: &SaveDir| save.try_load(AT.0, AT.1, &f.registry, &f.biomes);
    assert!(load(&elsewhere).is_err());
    assert!(load(&level).unwrap().is_some());
}

#[test]
fn an_unfinished_26_3_record_keeps_its_noise_biomes_until_features() {
    let f = Fixture::new();
    for (status, kept) in [("minecraft:terrain", true), ("minecraft:features", false)] {
        let root = upgraded_record(status);
        let upgrade = f.upgrade(&root);
        let noise = upgrade.cells.noise.clone();
        let SavedColumn::Proto(proto) = upgrade.finish() else {
            panic!("not a proto chunk")
        };
        assert_eq!(proto.decorated, !kept, "{status}");
        assert_eq!(proto.noise_biomes, kept.then_some(noise), "{status}");
        assert!(matches!(f.readonly(&root), Ok(None)), "{status}");
    }
}

/// Without a noise chunk the biomes step reads the chunk's own biomes, or plains.
#[test]
fn an_upgraded_record_without_noise_biomes_keeps_its_chunk() {
    let f = Fixture::new();
    let mut root = record("minecraft:noise_biomes", |_| Vec::new());
    put(
        &mut root.tag,
        "retrogen",
        retrogen("minecraft:full", &["minecraft:biomes"]),
    );
    let mut upgrade = f.upgrade(&root);
    assert_eq!(upgrade.column_mut().get(0, -64, 0), 1);
    let plains = PalettedContainer::new(NOISE_BIOME_STRATEGY, 0);
    let all_plains = NoiseBiomes {
        min_section: -4,
        sections: vec![plains; SECTION_YS.len()],
    };
    assert_eq!(upgrade.cells.noise, all_plains);
    assert!(!upgrade.cells.kept, "the record holds no noise biomes");
    assert!(matches!(upgrade.finish(), SavedColumn::Full(_)));

    for (section, y) in sections(&mut root).iter_mut().zip(SECTION_YS) {
        put(section, "biomes", block_biomes(y));
    }
    let upgrade = f.upgrade(&root);
    // The cell from block (4, 4, 0) of the section at 0: entry 1028, of 17 biomes.
    assert_eq!(
        f.name(upgrade.cells.get([13, 1, -8]).unwrap()),
        "test:block_8"
    );

    put(
        &mut root.tag,
        "retrogen",
        retrogen("minecraft:terrain", &["minecraft:biomes"]),
    );
    let SavedColumn::Proto(proto) = f.upgrade(&root).finish() else {
        panic!("not a proto chunk")
    };
    assert_eq!(proto.noise_biomes, None, "it holds no noise chunk to keep");

    sections(&mut root).clear();
    assert_eq!(f.upgrade(&root).cells.noise, all_plains);
}

/// Every below-zero upgrade 26.3 can have saved, through `MoveNoiseBiomesFix`.
#[test]
fn an_upgrade_resumes_where_its_chunk_was_unless_its_terrain_is_to_come() {
    const STATUSES: [&str; 10] = [
        "minecraft:empty",
        "minecraft:structure_starts",
        "minecraft:structure_references",
        "minecraft:biomes",
        "minecraft:terrain",
        "minecraft:features",
        "minecraft:initialize_light",
        "minecraft:light",
        "minecraft:spawn",
        "minecraft:full",
    ];
    const TERRAIN: usize = 4;
    let upgraded = |status: &str, target: Option<&str>| {
        let mut root = old_record(status);
        if let Some(target) = target {
            let saved = Tag::compound([("target_status", string(target))]);
            put(&mut root.tag, "below_zero_retrogen", saved);
        }
        let generator = Some("minecraft:noise");
        sunrise_world::datafix::update_chunk(&mut root.tag, "minecraft:overworld", generator);
        root.tag
    };
    for (at, status) in STATUSES.into_iter().enumerate() {
        let resume = |index: usize| ChunkStatus::parse(STATUSES[index]).unwrap();
        let kind = record_kind(&upgraded(status, None)).0;
        let expected = if at >= TERRAIN {
            let (resume, retrogen) = (resume(at), None);
            RecordKind::Upgrade { resume, retrogen }
        } else {
            RecordKind::Unusable
        };
        assert_eq!(kind, expected, "{status}");
        for (goal, target) in STATUSES.into_iter().enumerate() {
            let kind = record_kind(&upgraded(status, Some(target))).0;
            if at < TERRAIN || goal < TERRAIN {
                assert_eq!(kind, RecordKind::Unusable, "{status} to {target}");
                continue;
            }
            let (at_status, retrogen) = match kind {
                RecordKind::Upgrade { resume, retrogen } => (resume, retrogen),
                other => panic!("{status} to {target}: {other:?}"),
            };
            assert_eq!(at_status, resume(at.min(goal)), "{status} to {target}");
            assert_eq!(
                retrogen.map(|kept| kept.target_status()),
                (at < goal).then(|| resume(goal)),
                "{status} to {target}"
            );
        }
    }
}

/// Its blocks were lost when only a rerun of `biomes` alone was supported.
#[test]
fn a_below_zero_chunk_past_its_features_keeps_its_blocks_and_its_upgrade() {
    let f = Fixture::new();
    let mut root = old_record("minecraft:features");
    let saved = Tag::compound([("target_status", string("minecraft:spawn"))]);
    put(&mut root.tag, "below_zero_retrogen", saved);
    let generator = Some("minecraft:noise");
    sunrise_world::datafix::update_chunk(&mut root.tag, "minecraft:overworld", generator);
    assert_eq!(loaded_status(&root), Some(ChunkStatus::Features));
    let kept = root.tag.get("retrogen").cloned();
    let SavedColumn::Proto(proto) = f.upgrade(&root).finish() else {
        panic!("not a proto chunk")
    };
    assert!(proto.decorated);
    assert_eq!(proto.column.get(0, -64, 0), 1);
    let saved = f.encode_proto(&proto);
    assert_eq!(saved.tag.get("status"), Some(&string("minecraft:features")));
    assert_eq!(saved.tag.get("retrogen"), kept.as_ref());
    let again = f.classify(&saved);
    assert!(matches!(again, SavedColumn::Proto(proto) if proto.decorated));
}

#[test]
fn what_an_upgrade_loses_is_told() {
    let f = Fixture::new();
    let mut root = record("minecraft:noise_biomes", |y| {
        vec![("noise_biomes", cell_biomes(y))]
    });
    let rerun = ["minecraft:biomes", "minecraft:terrain"];
    put(
        &mut root.tag,
        "retrogen",
        retrogen("minecraft:spawn", &rerun),
    );
    let (kind, problem) = record_kind(&root.tag);
    assert_eq!(kind, RecordKind::Unusable);
    let problem = problem.expect("a problem");
    for part in [
        "status minecraft:noise_biomes",
        "target minecraft:spawn",
        "[minecraft:biomes, minecraft:terrain]",
    ] {
        assert!(problem.contains(part), "{problem}");
    }
    assert!(matches!(f.classify(&root), SavedColumn::Unusable(None)));
    assert!(f.readonly(&root).is_err());
    // A chunk past its terrain resumes, and its upgrade stays with it.
    let rerun = ["minecraft:biomes", "minecraft:features"];
    let mut below_zero = retrogen("minecraft:features", &rerun);
    put(&mut below_zero, "has_below_zero_retrogen", Tag::Byte(1));
    put(&mut root.tag, "retrogen", below_zero.clone());
    put(&mut root.tag, "status", string("minecraft:terrain"));
    let kept = RetroGen::from_nbt(&below_zero).unwrap();
    let (kind, problem) = record_kind(&root.tag);
    assert_eq!(kind, RecordKind::Proto(ChunkStatus::Terrain, Some(kept)));
    assert!(problem.is_some());
    // Unreadable upgrade data counts as absent.
    let no_list = Tag::compound([("target_status", string("minecraft:full"))]);
    put(&mut root.tag, "retrogen", no_list);
    let (kind, problem) = record_kind(&root.tag);
    assert_eq!(kind, RecordKind::Proto(ChunkStatus::Terrain, None));
    assert!(problem.is_some());
    // An ordinary early chunk is no problem.
    put(&mut root.tag, "status", string("minecraft:noise_biomes"));
    remove(&mut root.tag, "retrogen");
    assert_eq!(record_kind(&root.tag), (RecordKind::Unusable, None));
}

#[test]
fn an_unreadable_biome_container_refuses_the_chunk() {
    let f = Fixture::new();
    let short = || {
        Tag::compound([
            ("palette", Tag::List(vec![string("a:a"), string("a:b")])),
            ("data", Tag::LongArray(vec![0; 3])),
        ])
    };
    let mut root = full_record();
    put(&mut sections(&mut root)[1], "biomes", short());
    assert!(matches!(f.classify(&root), SavedColumn::Unusable(Some(_))));
    assert!(f.decode_with(&root).is_none());
    let error = f.readonly(&root).err().expect("an error");
    assert!(error.contains("section -3 biomes"), "{error}");

    let mut root = upgraded_record("minecraft:full");
    put(&mut sections(&mut root)[0], "noise_biomes", short());
    assert!(matches!(f.classify(&root), SavedColumn::Unusable(Some(_))));
    let error = f.readonly(&root).err().expect("an error");
    assert!(error.contains("section -4 noise_biomes"), "{error}");
}

/// Air would let the next save lose the section's blocks without a word.
#[test]
fn an_unreadable_block_container_refuses_the_chunk() {
    let f = Fixture::new();
    let chest = || string("minecraft:chest");
    let short = [
        ("palette", Tag::List(vec![chest(), string("minecraft:air")])),
        ("data", Tag::LongArray(vec![0; 3])),
    ];
    let no_palette = [("data", Tag::LongArray(Vec::new()))];
    // The block counts look every entry up, where those of biomes are left alone.
    let empty = [("palette", Tag::List(Vec::new()))];
    let past_the_end = [
        ("palette", Tag::List(vec![chest(), string("minecraft:air")])),
        ("data", packed(4, (0..4096).map(|i| i % 3))),
    ];
    for broken in [
        Tag::compound(short),
        Tag::compound(no_palette),
        Tag::compound(empty),
        Tag::compound(past_the_end),
    ] {
        let mut root = full_record();
        put(&mut sections(&mut root)[1], "block_states", broken);
        assert!(matches!(f.classify(&root), SavedColumn::Unusable(Some(_))));
        assert!(f.decode_with(&root).is_none());
        let error = f.readonly(&root).err().expect("an error");
        assert!(error.contains("section -3 block_states"), "{error}");
    }
    // No container is air; an unknown block is air beside the known ones.
    let mut root = full_record();
    remove(&mut sections(&mut root)[0], "block_states");
    let palette = Tag::List(vec![string("gone_mod:ore"), chest()]);
    let data = packed(4, (0..4096).map(|i| i % 2));
    let mixed = Tag::compound([("palette", palette), ("data", data)]);
    put(&mut sections(&mut root)[1], "block_states", mixed);
    let chunk = f.decode_with(&root).expect("a chunk");
    assert_eq!(chunk.get(0, -64, 0), 0);
    assert_eq!((chunk.get(0, -48, 0), chunk.get(1, -48, 0)), (0, 1));
}

#[test]
fn the_light_flag_is_written_only_for_a_lit_chunk() {
    let f = Fixture::new();
    let load = |root: &NamedTag| {
        let mut chunk = f.decode_with(root).expect("a chunk");
        load_light(&root.tag, &mut chunk, true);
        chunk
    };
    let mut root = full_record();
    let unlit = load(&root);
    assert!(!unlit.lit && !unlit.light_loaded);
    assert!(f.encode_full(&unlit).tag.get("isLightOn").is_none());

    put(&mut root.tag, "isLightOn", Tag::Byte(1));
    let layer = Tag::ByteArray(vec![0x21; 2048]);
    put(&mut sections(&mut root)[0], "BlockLight", layer.clone());
    let lit = load(&root);
    assert!(lit.lit && lit.light_loaded);
    let mut saved = f.encode_full(&lit);
    assert_eq!(saved.tag.get("isLightOn"), Some(&Tag::Byte(1)));
    assert_eq!(sections(&mut saved)[0].get("BlockLight"), Some(&layer));
    assert!(load(&saved).lit);
}

#[test]
fn a_palette_entry_that_is_no_name_reads_as_plains() {
    let f = Fixture::new();
    let mut root = full_record();
    let mut mixed = container("block", 4096, 2, 1);
    let palette = Tag::List(vec![string("test:block_0"), Tag::Int(4)]);
    put(&mut mixed, "palette", palette);
    put(&mut sections(&mut root)[1], "biomes", mixed);
    let chunk = f.decode_with(&root).expect("a chunk");
    assert_eq!(f.name(chunk.biome(0, -48, 0)), "test:block_0");
    assert_eq!(f.name(chunk.biome(1, -48, 0)), "minecraft:plains");
}

#[test]
fn ticks_of_unknown_ids_are_dropped_and_named_once() {
    let tick = |id: &str, x| {
        Tag::compound([
            ("i", string(id)),
            ("x", Tag::Int(x)),
            ("y", Tag::Int(0)),
            ("z", Tag::Int(0)),
        ])
    };
    let list = Tag::List(vec![
        tick("gone:lamp", 1),
        tick("minecraft:water", 2),
        tick("gone:lamp", 3),
        tick("gone:oil", 4),
        // Another chunk's tick is left out without a word.
        tick("gone:elsewhere", 16),
    ]);
    let (ticks, unknown) = parse_ticks(Some(&list), (0, 0), fluid_id);
    assert_eq!(ticks.iter().map(|t| t.pos.x).collect::<Vec<_>>(), [2]);
    assert_eq!(unknown, ["gone:lamp", "gone:oil"]);
}
