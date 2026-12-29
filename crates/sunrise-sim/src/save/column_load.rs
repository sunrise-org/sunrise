//! Reads chunk records: what a record holds, the full or unfinished chunk in it, and what a
//! record from before 26.4 still needs.
use super::biomes::{Cells, place, read_blocks, read_containers, read_noise_biomes, section_at};
use super::*;
use crate::chunk::NoiseBiomes;
use sunrise_world::retrogen::RetroGen;

/// What a chunk record holds, told from its `status` and `retrogen` alone.
#[derive(Debug, PartialEq)]
pub(super) enum RecordKind {
    Full,
    /// Generation resumes after this status; an unfinished upgrade is kept for the next save.
    Proto(ChunkStatus, Option<RetroGen>),
    /// Everything but the biomes per block, which are still to be made from the noise biomes. The
    /// chunk then has the status `resume`, with `retrogen` while that is not its target.
    Upgrade {
        resume: ChunkStatus,
        retrogen: Option<RetroGen>,
    },
    /// Nothing that generating the chunk again would not reproduce, or nothing readable.
    Unusable,
}
/// A record's kind, and what to log about it: something of the chunk or its upgrade is lost.
pub(super) fn record_kind(root: &Tag) -> (RecordKind, Option<String>) {
    let Some(name) = text(root.get("status")).filter(|name| !name.is_empty()) else {
        let problem = "its status is missing; it is generated again";
        return (RecordKind::Unusable, Some(problem.into()));
    };
    let Ok(status) = ChunkStatus::parse(&name) else {
        let problem = format!("its unknown status {name:?} reads as minecraft:empty");
        return (RecordKind::Unusable, Some(problem));
    };
    if status == ChunkStatus::Full {
        return (RecordKind::Full, None);
    }
    let resumable = status >= ChunkStatus::Terrain;
    let retrogen = match root.get("retrogen").map(RetroGen::from_nbt) {
        Some(Ok(retrogen)) => retrogen,
        absent => {
            let problem = match absent {
                Some(Err(error)) => Some(format!(
                    "its retrogen is unreadable and ignored at status {name}: {error}"
                )),
                _ => None,
            };
            let kind = if resumable {
                RecordKind::Proto(status, None)
            } else {
                RecordKind::Unusable
            };
            return (kind, problem);
        }
    };
    if resumable {
        let problem = whole_chunk_features(status, &retrogen);
        return (RecordKind::Proto(status, Some(retrogen)), problem);
    }
    let target = retrogen.target_status();
    let rerun = retrogen.statuses_to_rerun();
    if status == ChunkStatus::NoiseBiomes && rerun.contains(&ChunkStatus::Biomes) {
        let resume = retrogen.next_status(ChunkStatus::Biomes);
        if resume >= ChunkStatus::Terrain {
            let problem = whole_chunk_features(resume, &retrogen);
            let retrogen = (resume < target).then_some(retrogen);
            return (RecordKind::Upgrade { resume, retrogen }, problem);
        }
        if resume == target {
            return (RecordKind::Unusable, None);
        }
    }
    let statuses: Vec<&str> = rerun.iter().map(|status| status.name()).collect();
    let problem = format!(
        "its upgrade is not supported, so it is generated again: status {name}, target {}, statuses to rerun [{}]",
        target.name(),
        statuses.join(", ")
    );
    (RecordKind::Unusable, Some(problem))
}
/// What a below-zero upgrade loses when its features step is still to come after `status`.
fn whole_chunk_features(status: ChunkStatus, retrogen: &RetroGen) -> Option<String> {
    (retrogen.has_below_zero_retrogen() && status < ChunkStatus::Features).then(|| {
        format!(
            "its below-zero upgrade to {} gets its features in the whole chunk, not only below 0",
            retrogen.target_status().name()
        )
    })
}
fn report_record(root: &Tag, problem: &str) {
    log::warn!("Sunrise: saved {}: {problem}", place(root));
}

/// The status a record's chunk has once it is loaded and upgraded, or `None` when it is
/// `Unusable` by its status alone. Reports nothing: [`classify_column`] does.
pub(super) fn loaded_status(root: &NamedTag) -> Option<ChunkStatus> {
    match record_kind(&root.tag).0 {
        RecordKind::Full => Some(ChunkStatus::Full),
        RecordKind::Proto(status, _) => Some(status),
        RecordKind::Upgrade { resume, .. } => Some(resume),
        RecordKind::Unusable => None,
    }
}

/// A chunk record as the game can use it.
pub(super) enum SavedColumn {
    Full(Chunk),
    Proto(SavedProto),
    Upgrade(ColumnUpgrade),
    /// The chunk is generated again. A record that could not be read says why: vanilla reports
    /// that as a failed chunk load, which is left to the caller.
    Unusable(Option<String>),
}
/// A chunk from before 26.4: its biomes per block are to be made from `cells` and the
/// neighbours' noise biomes, and it is then as far as it was before.
pub(super) struct ColumnUpgrade {
    record: UpgradedRecord,
    pub(super) cells: Cells,
}
enum UpgradedRecord {
    Full(Chunk),
    Proto(SavedProto),
}
impl ColumnUpgrade {
    /// The column whose sections get their biomes.
    pub(super) fn column_mut(&mut self) -> &mut Chunk {
        match &mut self.record {
            UpgradedRecord::Full(chunk) => chunk,
            UpgradedRecord::Proto(proto) => &mut proto.column,
        }
    }
    /// The noise biomes the record itself holds.
    pub(super) fn saved_noise(&self) -> Option<&NoiseBiomes> {
        self.cells.kept.then_some(&self.cells.noise)
    }
    /// The upgraded chunk, once its sections have their biomes: `Full` or `Proto`. A chunk whose
    /// features step is still to come keeps its noise biomes.
    pub(super) fn finish(self) -> SavedColumn {
        match self.record {
            UpgradedRecord::Full(chunk) => SavedColumn::Full(chunk),
            UpgradedRecord::Proto(mut proto) => {
                proto.noise_biomes =
                    (self.cells.kept && !proto.decorated).then_some(self.cells.noise);
                SavedColumn::Proto(proto)
            }
        }
    }
}

/// The position a record says it is at.
fn stored_position(root: &Tag) -> (i32, i32) {
    let coordinate = |key| number(root.get(key)).unwrap_or(0) as i32;
    (coordinate("xPos"), coordinate("zPos"))
}

/// Reads the record found at chunk `at` of a level of `shape`, which is where its chunk goes
/// whatever position it holds. What a readable record loses is logged here.
pub(super) fn classify_column(
    root: &NamedTag,
    at: (i32, i32),
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
) -> SavedColumn {
    let (kind, problem) = record_kind(&root.tag);
    if let Some(problem) = problem {
        report_record(&root.tag, &problem);
    }
    if kind == RecordKind::Unusable {
        return SavedColumn::Unusable(None);
    }
    let stored = stored_position(&root.tag);
    if stored != at {
        log::error!(
            "Sunrise: the chunk saved at {} {} says it is chunk {} {}; it is loaded where it was found",
            at.0,
            at.1,
            stored.0,
            stored.1
        );
    }
    read_column(kind, root, at, registry, biomes, tables, shape)
        .unwrap_or_else(|problem| SavedColumn::Unusable(Some(problem)))
}
fn read_column(
    kind: RecordKind,
    root: &NamedTag,
    at: (i32, i32),
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
) -> std::result::Result<SavedColumn, String> {
    let level = (shape.min_section(), shape.section_count());
    let column = || decode_column(root, at, registry, biomes, tables, shape.column(), level);
    Ok(match kind {
        RecordKind::Unusable => SavedColumn::Unusable(None),
        RecordKind::Full => SavedColumn::Full(column()?),
        RecordKind::Proto(status, retrogen) => {
            let mut proto = decode_proto(&root.tag, column()?, status, retrogen);
            if !proto.decorated {
                let (min_section, count) = (shape.min_section(), shape.section_count());
                proto.noise_biomes = read_noise_biomes(&root.tag, min_section, count, biomes)?;
            }
            SavedColumn::Proto(proto)
        }
        RecordKind::Upgrade { resume, retrogen } => {
            let chunk = column()?;
            let cells = upgrade_cells(&root.tag, &chunk, biomes, shape)?;
            let record = if resume == ChunkStatus::Full {
                UpgradedRecord::Full(chunk)
            } else {
                UpgradedRecord::Proto(decode_proto(&root.tag, chunk, resume, retrogen))
            };
            SavedColumn::Upgrade(ColumnUpgrade { record, cells })
        }
    })
}
/// The noise biomes an upgraded record runs its biomes step from. A record without any gives the
/// stored biome of each cell's first block, as vanilla's step reads.
fn upgrade_cells(
    root: &Tag,
    chunk: &Chunk,
    biomes: &Biomes,
    shape: LevelShape,
) -> std::result::Result<Cells, String> {
    let (min_section, count) = (shape.min_section(), shape.section_count());
    if let Some(noise) = read_noise_biomes(root, min_section, count, biomes)? {
        return Ok(Cells::of_noise(noise));
    }
    report_record(
        root,
        "it has no noise biomes; its biomes step takes the biomes it holds per block, or plains",
    );
    let first = (min_section - (chunk.min_y() >> 4)) as usize;
    let sections = chunk.sections[first..first + count].iter();
    let blocks = sections.map(|section| &section.biomes);
    Ok(Cells::of_blocks(min_section, blocks))
}

/// A full chunk read for inspection only.
pub(super) enum ReadonlyColumn {
    Full(Chunk),
    /// `finish` gives a `SavedColumn::Full`.
    Upgrade(ColumnUpgrade),
}
/// Decode a full chunk for read-only inspection (`SavedChunkReader`):
/// - `Ok(None)` for a chunk that is not full, `Err` for a record that is not readable (no
///   `status`, an upgrade that is not supported, an unreadable block or biome container).
/// - Rejects records whose `xPos`/`zPos` (0 when missing) do not match `expected_pos` (returns
///   `Err`).
/// - Skips block-entity and scheduled-tick decoding (read-only snapshots only expose blocks,
///   biomes, heightmaps, and light).
pub(super) fn decode_readonly_full(
    root: &NamedTag,
    expected_pos: (i32, i32),
    registry: &BlockRegistry,
    biomes: &Biomes,
    shape: LevelShape,
) -> std::result::Result<Option<ReadonlyColumn>, String> {
    let tag = &root.tag;
    let upgraded = match record_kind(tag) {
        (RecordKind::Full, _) => false,
        (
            RecordKind::Upgrade {
                resume: ChunkStatus::Full,
                ..
            },
            _,
        ) => true,
        (RecordKind::Unusable, Some(problem)) => return Err(problem),
        _ => return Ok(None),
    };
    let (x, z) = stored_position(tag);
    if (x, z) != expected_pos {
        return Err(format!(
            "saved chunk coordinates ({x}, {z}) do not match requested ({}, {})",
            expected_pos.0, expected_pos.1
        ));
    }
    let (min_section, count) = (shape.min_section(), shape.section_count());
    let mut chunk = Chunk::with_layout(x, z, shape.column());
    read_sections(&mut chunk, tag, min_section, count, registry, biomes)?;
    if !upgraded {
        return Ok(Some(ReadonlyColumn::Full(chunk)));
    }
    let cells = upgrade_cells(tag, &chunk, biomes, shape)?;
    Ok(Some(ReadonlyColumn::Upgrade(ColumnUpgrade {
        record: UpgradedRecord::Full(chunk),
        cells,
    })))
}

pub fn decode(root: &NamedTag, registry: &BlockRegistry, biomes: &Biomes) -> Option<Chunk> {
    decode_with(root, registry, biomes, None, ColumnLayout::VANILLA)
}
/// Only full 26.4 chunks load here; the game reads its records through `SaveDir`, which also
/// resumes unfinished chunks and finishes upgraded ones.
pub fn decode_with(
    root: &NamedTag,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    layout: ColumnLayout,
) -> Option<Chunk> {
    let problem = match record_kind(&root.tag) {
        (RecordKind::Full, _) => {
            let at = stored_position(&root.tag);
            // The caller knows no level, only the column: every section it holds is read.
            let whole = (layout.min_y() >> 4, layout.sections());
            match decode_column(root, at, registry, biomes, tables, layout, whole) {
                Ok(chunk) => return Some(chunk),
                Err(problem) => problem,
            }
        }
        (_, problem) => problem?,
    };
    report_record(&root.tag, &problem);
    None
}

/// Reads the blocks and biomes of the `count` sections from `min_section` up into `chunk`,
/// whose column holds them all; the others stay air and get plains.
fn read_sections(
    chunk: &mut Chunk,
    root: &Tag,
    min_section: i32,
    count: usize,
    registry: &BlockRegistry,
    biomes: &Biomes,
) -> std::result::Result<(), String> {
    let air = registry
        .default_state("minecraft:air")
        .ok_or("missing minecraft:air in block registry")?
        .0;
    let first = (min_section - (chunk.min_y() >> 4)) as usize;
    if let Some(containers) = read_blocks(root, min_section, count, registry, air)? {
        for (section, container) in chunk.sections[first..].iter_mut().zip(containers) {
            if section.blocks != container {
                Arc::make_mut(section).blocks = container;
            }
        }
    }
    let read = read_containers(root, "biomes", BIOME_STRATEGY, min_section, count, biomes)?;
    // `PalettedContainerFactory.createForBiomes`: plains.
    let plains = u32::from(biomes.id("minecraft:plains"));
    let plains = PalettedContainer::new(BIOME_STRATEGY, plains);
    let read = read.unwrap_or_else(|| vec![plains.clone(); count]);
    let below = std::iter::repeat_n(plains.clone(), first);
    let read = below.chain(read).chain(std::iter::repeat(plains));
    for (section, container) in chunk.sections.iter_mut().zip(read) {
        if section.biomes != container {
            Arc::make_mut(section).biomes = container;
        }
    }
    Ok(())
}

impl SaveDir {
    /// [`classify_column`] of a record of this level, whose blocks outside it are reported.
    pub(super) fn classify(
        &self,
        root: &NamedTag,
        at: (i32, i32),
        registry: &BlockRegistry,
        biomes: &Biomes,
        tables: Option<&SaveTables>,
    ) -> SavedColumn {
        let column = classify_column(root, at, registry, biomes, tables, self.shape);
        if !matches!(column, SavedColumn::Unusable(_)) {
            self.report_ignored_blocks(&root.tag, registry);
        }
        column
    }
    /// Tells of blocks in the sections of a record that the level does not have, as the next save
    /// of the chunk drops them: a warning for the level's first such chunk, then debug lines.
    fn report_ignored_blocks(&self, root: &Tag, registry: &BlockRegistry) {
        let warned = &self.ignored_blocks_warned;
        if warned.load(Ordering::Relaxed) && !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let ignored = ignored_blocks(root, self.shape, registry);
        if ignored.is_empty() {
            return;
        }
        if !warned.swap(true, Ordering::Relaxed) {
            log::warn!(
                "Sunrise: level {}: saved chunks hold blocks outside its height, y {} to {}: they are ignored, and the next save of such a chunk drops them",
                self.root.display(),
                self.shape.min_y,
                self.shape.max_y() - 1
            );
        }
        log::debug!(
            "Sunrise: saved {}: its sections {ignored:?} are outside the level, so their blocks are ignored and its next save drops them",
            place(root)
        );
    }
}
/// The Ys of a record's sections that hold blocks outside a level of `shape`.
fn ignored_blocks(root: &Tag, shape: LevelShape, registry: &BlockRegistry) -> Vec<i64> {
    let (min_section, count) = (shape.min_section(), shape.section_count());
    let Some(Tag::List(sections)) = root.get("sections") else {
        return Vec::new();
    };
    let air = registry.default_state("minecraft:air");
    let is_air = |blocks: &Tag| match blocks.get("palette") {
        Some(Tag::List(names)) => {
            !names.is_empty()
                && names
                    .iter()
                    .all(|name| registry.saved_state_id(name) == air)
        }
        _ => false,
    };
    sections
        .iter()
        .filter(|section| section_at(section, min_section, count).is_none())
        .filter(|section| section.get("block_states").is_some_and(|b| !is_air(b)))
        .filter_map(|section| number(section.get("Y")))
        .collect()
}

/// A record's whole column whatever its status, into the chunk at `at` of `layout`. Of its
/// sections only those of `level`, the section count from a lowest one up, are read
/// (`SerializableChunkData.parse`): the column can be wider.
fn decode_column(
    root: &NamedTag,
    (x, z): (i32, i32),
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    layout: ColumnLayout,
    level: (i32, usize),
) -> std::result::Result<Chunk, String> {
    let tag = &root.tag;
    let mut chunk = Chunk::with_layout(x, z, layout);
    // structures.References: structure id -> packed start chunk positions.
    if let Some(Tag::Compound(refs)) = tag.get("structures").and_then(|s| s.get("References")) {
        for (id, v) in refs {
            if let Tag::LongArray(starts) = v {
                let id: Arc<str> = Arc::from(id.to_string_lossy());
                for &p in starts {
                    chunk
                        .structure_refs
                        .push((id.clone(), (p as i32, (p >> 32) as i32)));
                }
            }
        }
    }
    let (min_section, count) = level;
    read_sections(&mut chunk, tag, min_section, count, registry, biomes)?;
    let in_level = |y: i64| (0..count as i64).contains(&((y >> 4) - i64::from(min_section)));
    let mut extras = ChunkExtras {
        last_update: number(tag.get("LastUpdate")).unwrap_or(0),
        ..ChunkExtras::default()
    };
    if let Some(Tag::List(entities)) = tag.get("block_entities") {
        for e in entities {
            // `BlockEntity.loadStatic` fails for the air there is outside the level.
            if number(e.get("y")).is_some_and(|y| !in_level(y)) {
                continue;
            }
            if let Some(at) = block_entity_order::saved_at(e, [x, z]) {
                extras.block_entity_order.push(at);
            }
            let int = |k: &str| number(e.get(k)).map(|v| v as i32);
            let decoded = if let (Some(x), Some(y), Some(z)) = (int("x"), int("y"), int("z")) {
                let state = chunk.block(x & 15, y, z & 15);
                registry
                    .state(state)
                    .and_then(|block| decode_block_entity_for_block(e, &block.name))
                    .map(|(_, be)| (block_entity_pos((x, y, z), [chunk.x, chunk.z]), be))
            } else {
                None
            };
            match decoded {
                Some(be) => {
                    if let Ok(Some(data)) = attachment_compound(e.get(ATTACHMENTS_KEY)) {
                        extras.block_entity_attachments.push((
                            be.0,
                            sunrise_mod_runtime::attachments::Attachments::from_nbt(data.clone()),
                        ));
                    }
                    let name = if matches!(
                        be.1,
                        crate::containers::BlockEntity::Banner(_)
                            | crate::containers::BlockEntity::Sign(_)
                    ) {
                        text(e.get("CustomName")).map(|name| string(&name))
                    } else {
                        e.get("CustomName")
                            .and_then(crate::block_entity_nbt::component)
                    };
                    if let Some(name) = name {
                        chunk.block_names.push((be.0, name));
                    }
                    let block = registry
                        .state(chunk.block(be.0.0 & 15, be.0.1, be.0.2 & 15))
                        .map_or("", |state| state.name.as_str());
                    let randomizable = randomizable_container(&be.1, block);
                    if randomizable && let Some(pending) = PendingContainerLoot::from_tag(e) {
                        extras.pending_loot.insert(be.0, pending);
                    }
                    let mut source = e.clone();
                    if let Tag::Compound(map) = &mut source {
                        if randomizable {
                            map.remove_str("LootTable");
                            map.remove_str("LootTableSeed");
                        }
                        if matches!(be.1, crate::containers::BlockEntity::Sign(_))
                            && !block.starts_with("minecraft:")
                            && crate::block_entity_types::sign_text(block).is_some()
                        {
                            for key in ["front_text", "back_text"] {
                                if map.get_str(key).is_some_and(|side| {
                                    !crate::block_entity_nbt::sign_side_readable(Some(side))
                                }) {
                                    map.remove_str(key);
                                }
                            }
                        }
                    }
                    extras.block_entity_sources.push((be.0, source));
                    chunk.block_entities.push(be);
                }
                None => extras.block_entities.push(e.clone()),
            }
        }
    }
    if let Tag::Compound(map) = tag {
        if let Ok(Some(data)) = attachment_compound(map.get(&ATTACHMENTS_KEY.into())) {
            extras.attachments =
                sunrise_mod_runtime::attachments::Attachments::from_nbt(data.clone());
        }
        extras.root = map
            .iter()
            .filter(|(k, _)| {
                let key = k.to_string_lossy();
                !GENERATED_KEYS.contains(&key.as_str()) && !STATUS_KEYS.contains(&key.as_str())
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    }
    if let Some(t) = tables {
        // `SavedTick.filterTickListForChunk` goes by the position in the record.
        let stored = stored_position(tag);
        extras.block_ticks = read_ticks(tag.get("block_ticks"), stored, "block", |n| {
            t.block_ids.get(n).map(|&i| u32::from(i))
        });
        extras.fluid_ticks = read_ticks(tag.get("fluid_ticks"), stored, "fluid", fluid_id);
    }
    chunk.saved = Some(Arc::new(extras));
    Ok(chunk)
}

/// A proto chunk generation can resume: `terrain` (written to by a
/// neighbour's decoration) up to `spawn`. Earlier statuses hold nothing that
/// generating the chunk again doesn't reproduce. `retrogen` is kept for the next save.
fn decode_proto(
    root: &Tag,
    mut column: Chunk,
    status: ChunkStatus,
    retrogen: Option<RetroGen>,
) -> SavedProto {
    column.block_entities.clear();
    if let (Some(retrogen), Some(extras)) = (retrogen, &mut column.saved) {
        let extras = Arc::make_mut(extras);
        extras.root.insert("retrogen".into(), retrogen.to_nbt());
    }
    let base = number(root.get("yPos")).map_or(column.min_y(), |y| y as i32 * 16);
    if let Some(Tag::List(sections)) = root.get("PostProcessing") {
        for (si, marks) in sections.iter().enumerate() {
            let Tag::List(marks) = marks else {
                continue;
            };
            for mark in marks {
                if let Tag::Short(p) = mark {
                    let p = i32::from(*p);
                    column.postprocess.push([
                        column.x * 16 + (p & 15),
                        base + si as i32 * 16 + ((p >> 4) & 15),
                        column.z * 16 + ((p >> 8) & 15),
                    ]);
                }
            }
        }
    }
    let list = |key: &str| match root.get(key) {
        Some(Tag::List(list)) => list.clone(),
        _ => Vec::new(),
    };
    SavedProto {
        column,
        decorated: status >= ChunkStatus::Features,
        block_entities: list("block_entities"),
        entities: list("entities"),
        noise_biomes: None,
    }
}

/// Read the `SkyLight`/`BlockLight` byte arrays of a chunk saved with
/// `isLightOn` (`SerializableChunkData.read`, which queues the arrays via
/// `ThreadedLevelLightEngine.queueSectionData`). The render cache inherits missing
/// sky light from the bottom row of the next stored layer above, or gets full
/// sky above all stored layers. Empty layers omitted by NBT are restored from
/// published section status when the chunk's light is initialized.
pub fn load_light(tag: &Tag, chunk: &mut Chunk, sky_light: bool) {
    if tag.get("isLightOn") != Some(&Tag::Byte(1)) {
        return;
    }
    let Some(Tag::List(sections)) = tag.get("sections") else {
        return;
    };
    let mut layers = vec![(None, None); chunk.sections.len() + 2];
    let first = (chunk.min_y() >> 4) - 1;
    for section in sections {
        let Some(y) = number(section.get("Y")) else {
            continue;
        };
        let Some(slot) = y
            .checked_sub(i64::from(first))
            .and_then(|b| usize::try_from(b).ok())
            .and_then(|b: usize| layers.get_mut(b))
        else {
            continue;
        };
        let layer = |name: &str| match section.get(name) {
            Some(Tag::ByteArray(a)) if a.len() == 2048 => Some(&a[..]),
            _ => None,
        };
        *slot = (layer("SkyLight"), layer("BlockLight"));
    }
    crate::light::light_from_saved_layers(chunk, &layers, sky_light);
}
