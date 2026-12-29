use super::biomes::{encode_container, section_at, unsaveable};
use super::*;
use sunrise_world::retrogen::RetroGen;

/// A record's `free_tickets` from the POI file the chunk had, while the same
/// POI is still there: a bed or job site a villager claimed stays claimed.
pub(super) fn keep_claims(saved: &mut NamedTag, old: &NamedTag) {
    let key = |r: &Tag| match (r.get("pos"), text(r.get("type"))) {
        (Some(Tag::IntArray(pos)), Some(kind)) => Some((pos.clone(), kind)),
        _ => None,
    };
    let mut claims = HashMap::new();
    if let Some(Tag::Compound(sections)) = old.tag.get("Sections") {
        for section in sections.values() {
            if let Some(Tag::List(records)) = section.get("Records") {
                for r in records {
                    if let Some(k) = key(r) {
                        claims.insert(k, number(r.get("free_tickets")).unwrap_or(0) as i32);
                    }
                }
            }
        }
    }
    let Tag::Compound(root) = &mut saved.tag else {
        return;
    };
    let Some(Tag::Compound(sections)) = root.get_str_mut("Sections") else {
        return;
    };
    sections.for_each_mut(|_, section| {
        let Tag::Compound(section) = section else {
            return;
        };
        let Some(Tag::List(records)) = section.get_str_mut("Records") else {
            return;
        };
        for r in records {
            let Some(&tickets) = key(r).and_then(|k| claims.get(&k)) else {
                continue;
            };
            if let Tag::Compound(r) = r {
                if tickets == 0 {
                    r.remove_str("free_tickets");
                } else {
                    r.insert("free_tickets".into(), Tag::Int(tickets));
                }
            }
        }
    });
}
pub(super) fn poi_root(sections: Compound) -> NamedTag {
    NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            ("Sections", Tag::Compound(sections)),
        ]),
    }
}

/// A column's sections as `Heightmap.primeHeightmaps` reads them.
struct HeightmapView<'a> {
    sections: &'a [Arc<Section>],
    /// The minimum Y of `sections[0]`.
    column_min_y: i32,
    tables: &'a SaveTables,
    min_y: i32,
    height: i32,
}
impl HeightmapChunk for HeightmapView<'_> {
    type State = crate::assets::StateFacts;
    fn min_y(&self) -> i32 {
        self.min_y
    }
    fn height(&self) -> i32 {
        self.height
    }
    fn highest_section_y(&self) -> i32 {
        let top = self
            .sections
            .iter()
            .rposition(|s| !s.is_uniform(self.tables.air))
            .unwrap_or(0);
        self.column_min_y + top as i32 * 16
    }
    fn block_state(&self, x: i32, y: i32, z: i32) -> Self::State {
        // Chunk.get: no block outside the sections.
        let state = usize::try_from((y - self.column_min_y) >> 4)
            .ok()
            .and_then(|s| self.sections.get(s))
            .map_or(0, |s| s.get(crate::chunk::index(x, y, z)));
        self.tables.heightmaps.heightmap_state(BlockStateId(state))
    }
}
/// Heightmaps kept after world generation (`ChunkStatus.FULL.heightmapsAfter`).
fn heightmaps(chunk: &Chunk, tables: &SaveTables, shape: LevelShape) -> Tag {
    let kinds = [
        HeightmapType::WorldSurface,
        HeightmapType::OceanFloor,
        HeightmapType::MotionBlocking,
        HeightmapType::MotionBlockingNoLeaves,
    ];
    let mut maps: Vec<Heightmap> = kinds
        .iter()
        .filter_map(|k| Heightmap::new(*k, shape.min_y, shape.height).ok())
        .collect();
    let view = HeightmapView {
        sections: &chunk.sections,
        column_min_y: chunk.min_y(),
        tables,
        min_y: shape.min_y,
        height: shape.height,
    };
    let mut refs: Vec<&mut Heightmap> = maps.iter_mut().collect();
    if Heightmap::prime(&view, &mut refs).is_err() {
        return Tag::Compound(Compound::new());
    }
    Tag::compound(maps.iter().map(|m| {
        (
            m.kind().name(),
            Tag::LongArray(m.raw_data().iter().map(|&w| w as i64).collect()),
        )
    }))
}
/// The client heightmaps of a column's sections (from `column_min_y`), in a
/// level from `min_y`, `height` blocks high.
pub fn client_heightmaps_in(
    sections: &[Arc<Section>],
    column_min_y: i32,
    tables: &SaveTables,
    min_y: i32,
    height: i32,
) -> Vec<(i32, Vec<i64>)> {
    let kinds = [
        (1, HeightmapType::WorldSurface),
        (4, HeightmapType::MotionBlocking),
        (5, HeightmapType::MotionBlockingNoLeaves),
    ];
    let mut maps: Vec<(i32, Heightmap)> = kinds
        .iter()
        .filter_map(|(id, k)| Heightmap::new(*k, min_y, height).ok().map(|m| (*id, m)))
        .collect();
    let view = HeightmapView {
        sections,
        column_min_y,
        tables,
        min_y,
        height,
    };
    let mut refs: Vec<&mut Heightmap> = maps.iter_mut().map(|(_, m)| m).collect();
    if Heightmap::prime(&view, &mut refs).is_err() {
        return Vec::new();
    }
    maps.iter()
        .map(|(id, m)| (*id, m.raw_data().iter().map(|&w| w as i64).collect()))
        .collect()
}
/// Vanilla light layer (nibbles, index y<<8|z<<4|x, low nibble first).
pub(super) fn nibbles(light: &Light, sky: bool) -> Vec<u8> {
    let mut out = vec![0u8; 2048];
    for (i, byte) in out.iter_mut().enumerate() {
        let value = |j: usize| {
            let v = light.get(j);
            if sky { v >> 4 } else { v & 15 }
        };
        *byte = value(2 * i) | value(2 * i + 1) << 4;
    }
    out
}

/// [`encode_with`] of an Overworld chunk.
pub fn encode(
    chunk: &Chunk,
    registry: &BlockRegistry,
    biomes: &Biomes,
    items: &crate::items::Items,
) -> NamedTag {
    encode_with(chunk, registry, biomes, None, LevelShape::OVERWORLD, items)
}
/// A save's lookup of an old chunk's calculated blending data.
pub type BlendingLookup = Box<dyn Fn(i32, i32) -> Option<Arc<BlendingData>> + Send + Sync>;
/// [`encode_with`] for a save of `SaveDir`: an old chunk whose blending data
/// the generation calculated saves it (`BlendingData.pack`), when the record
/// it was loaded from has the same section range; otherwise `blending_data`
/// stays as it was loaded.
pub(super) fn encode_saved(
    chunk: &Chunk,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
    blending: Option<&BlendingData>,
    items: &crate::items::Items,
    encode_context: sunrise_mod_runtime::attachments::CodecContext<'_>,
) -> std::io::Result<NamedTag> {
    let chunk_attachments = chunk.saved.as_deref().map(|extras| {
        extras
            .attachments
            .to_nbt_for_save(encode_context, |owner, namespace, name, error| {
                mod_api::__private::report_attachment_save_error(
                    sunrise_mod_runtime::attachments::Holder::Chunk([chunk.x, chunk.z]),
                    owner,
                    namespace,
                    name,
                    error,
                );
            })
    });
    let block_entity_attachments =
        chunk_disk::preencode_block_entity_attachments(chunk, encode_context);
    let mut root = encode_full(
        chunk,
        registry,
        biomes,
        tables,
        shape,
        items,
        ChunkEncodingEdits {
            block_entities: true,
            attachments: chunk_attachments.as_ref(),
            block_entity_attachments: block_entity_attachments.as_deref(),
        },
    )?;
    if let Some(data) = blending {
        put_calculated_blending(&mut root, data);
    }
    Ok(root)
}
pub(super) fn put_calculated_blending(root: &mut NamedTag, data: &BlendingData) {
    let Tag::Compound(map) = &mut root.tag else {
        return;
    };
    let Some(saved) = map.get_str("blending_data") else {
        return;
    };
    let (min_section, max_section, heights) = data.pack();
    if saved.get("min_section") != Some(&Tag::Int(min_section))
        || saved.get("max_section") != Some(&Tag::Int(max_section))
    {
        return;
    }
    let mut fields = vec![
        ("min_section", Tag::Int(min_section)),
        ("max_section", Tag::Int(max_section)),
    ];
    if let Some(heights) = heights {
        fields.push((
            "heights",
            Tag::List(heights.iter().map(|h| Tag::Float(h.to_bits())).collect()),
        ));
    }
    map.insert("blending_data".into(), Tag::compound(fields));
}
/// The chunk NBT vanilla's `SerializableChunkData.write` produces for a full
/// chunk in a level of `shape`, for tests and tools.
///
/// # Panics
/// When a biome of the chunk has no value; a [`SaveDir`] reports that and keeps the old record.
pub fn encode_with(
    chunk: &Chunk,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
    items: &crate::items::Items,
) -> NamedTag {
    encode_full(
        chunk,
        registry,
        biomes,
        tables,
        shape,
        items,
        ChunkEncodingEdits::default(),
    )
    .expect("every biome has a value")
}

pub(super) struct ChunkEncodingEdits<'a> {
    pub(super) block_entities: bool,
    pub(super) attachments: Option<&'a Compound>,
    pub(super) block_entity_attachments: Option<&'a [((i32, i32, i32), Compound)]>,
}

impl Default for ChunkEncodingEdits<'_> {
    fn default() -> Self {
        Self {
            block_entities: true,
            attachments: None,
            block_entity_attachments: None,
        }
    }
}

pub(super) fn encode_full(
    chunk: &Chunk,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
    items: &crate::items::Items,
    edits: ChunkEncodingEdits<'_>,
) -> std::io::Result<NamedTag> {
    let sky_light = shape.sky_light;
    let mut sections = Vec::new();
    // Sky layers below the highest section with light other than 15 are
    // written (even all-zero ones): vanilla derives missing layers from the
    // layer above them.
    let top_sky = chunk
        .sections
        .iter()
        .rposition(|s| s.light.any_not(0xF0, 0xF0));
    // `SerializableChunkData.copyOf` checks the engine's whole light range, not just
    // sections with block data. A dimension can be narrower than the chunk's allocation.
    let light_y = shape.min_section() - 1..=(shape.max_y() >> 4);
    let first = (chunk.min_y() >> 4) - 1;
    for y in light_y {
        let b = (y - first) as usize;
        let section = match b {
            0 => chunk.pad_below.as_ref(),
            _ if b == chunk.sections.len() + 1 => chunk.pad_above.as_ref(),
            _ => chunk.sections.get(b - 1),
        };
        let Some(section) = section else { continue };
        let layers = if chunk.lit {
            if let Some(stored) = chunk.stored_light() {
                let [sky, block] = stored.presence(b);
                if let Some([sky_array, block_array]) = stored.saved_arrays(b) {
                    // `SerializableChunkData.copyOf`: omit empty layers restored from
                    // section status, but keep materialized arrays, including zero arrays.
                    [
                        sky && (sky_array || section.light.any(0xF0)),
                        block && (block_array || section.light.any(15)),
                    ]
                } else {
                    [sky, block]
                }
            } else if shape.has_section(y) {
                [
                    top_sky.is_some_and(|top| b <= top + 2),
                    section.light.any(15),
                ]
            } else {
                [false; 2]
            }
        } else {
            [false; 2]
        };
        let mut entries = vec![("Y", Tag::Byte(y as i8))];
        if layers[1] {
            entries.push(("BlockLight", Tag::ByteArray(nibbles(&section.light, false))));
        }
        if sky_light && layers[0] {
            entries.push(("SkyLight", Tag::ByteArray(nibbles(&section.light, true))));
        }
        if !shape.has_section(y) {
            if entries.len() > 1 {
                sections.push(Tag::compound(entries));
            }
            continue;
        }
        // PalettedContainer.pack: distinct states in index order, indices at
        // the saved width.
        let packed = section.blocks.pack();
        let packed = packed.map_err(|error| unsaveable(y, "block_states", error))?;
        let mut states = vec![(
            "palette",
            Tag::List(
                packed
                    .palette
                    .iter()
                    .map(|&id| {
                        let state = registry.state(BlockStateId(id));
                        match state {
                            // BlockState.CODEC: the block name for default states.
                            Some(s)
                                if tables.is_some_and(|t| {
                                    t.default_state.get(id as usize) == Some(&true)
                                }) =>
                            {
                                string(&s.name)
                            }
                            Some(s) => s.to_nbt(),
                            None => string("minecraft:air"),
                        }
                    })
                    .collect(),
            ),
        )];
        if let Some(data) = &packed.data {
            states.push((
                "data",
                Tag::LongArray(data.iter().map(|&w| w as i64).collect()),
            ));
        }
        let packed_biomes = encode_container(&section.biomes, biomes)
            .map_err(|error| unsaveable(y, "biomes", error))?;
        entries.extend([
            ("block_states", Tag::compound(states)),
            ("biomes", packed_biomes),
        ]);
        sections.push(Tag::compound(entries));
    }
    let extras = chunk.saved.as_deref();
    let block_name = |p: &(i32, i32, i32)| -> String {
        registry
            .state(chunk.block(p.0 & 15, p.1, p.2 & 15))
            .map_or_else(String::new, |s| s.name.clone())
    };
    let mut block_entities: Vec<Tag> = chunk
        .block_entities
        .iter()
        .map(|(p, e)| {
            let block = block_name(p);
            let stored = extras
                .and_then(|x| x.block_entity_sources.iter().find(|(q, _)| q == p))
                .map(|(_, tag)| tag);
            let source = stored.filter(|tag| {
                crate::block_entity_nbt::id(tag).as_deref() == Some(block_entity_id(e, &block))
            });
            let pending = extras.and_then(|x| x.pending_loot.get(p));
            let lock = source.and_then(|tag| tag.get("lock"));
            let hopper_cooldown = (block == "minecraft:hopper").then(|| {
                source
                    .and_then(|tag| number(tag.get("TransferCooldown")))
                    .unwrap_or(-1) as i32
            });
            let current = block_entity_encode::encode_with(
                *p,
                e,
                &block,
                block_entity_encode::DataFields {
                    lock,
                    custom_name: chunk
                        .block_names
                        .iter()
                        .find(|(q, _)| q == p)
                        .map(|(_, name)| name),
                    pending,
                    hopper_cooldown,
                },
                items,
                |_| {
                    if edits.block_entities {
                        extras?.block_entity_save_edits.as_ref()?.get(p).cloned()
                    } else {
                        None
                    }
                },
            );
            let mut saved = match source {
                Some(original) => overlay_block_entity_source(original, e, &block, &current, items),
                None => current,
            };
            // A consumed loot table must not be restored from an opaque source.
            let chest = matches!(e, crate::containers::BlockEntity::Chest(_));
            if chest
                && pending.is_none()
                && let Tag::Compound(map) = &mut saved
            {
                map.remove_str("LootTable");
                map.remove_str("LootTableSeed");
            }
            // The overlay may restore an unchanged stack's original patch. Apply
            // catalog validation without rebuilding the Java table when replacing or
            // dropping fields. If normalization supplies missing defaults, use its
            // fresh field order, including the common metadata tail.
            let live_items = (chest && pending.is_some() && e.slots().iter().any(Option::is_some))
                .then(|| encode_items(e.slots(), items));
            admit_saved_fields(&mut saved, items, live_items);
            if let Some(limit) = stored.and_then(|tag| tag.get("sunrise:stack_limit"))
                && let Tag::Compound(map) = &mut saved
            {
                map.insert("sunrise:stack_limit".into(), limit.clone());
            }
            let preencoded = edits.block_entity_attachments.and_then(|list| {
                list.iter()
                    .find(|(pos, _)| pos == p)
                    .map(|(_, data)| data.clone())
            });
            if let Some(data) = preencoded.or_else(|| {
                let (_, attachments) =
                    extras.and_then(|e| e.block_entity_attachments.iter().find(|(pos, _)| pos == p))?;
                debug_assert!(
                    !attachments.has_live_persistence()
                        || std::thread::current().name() != Some("sunrise-region-writer"),
                    "block-entity persistence codecs must run on the server thread before region writer handoff"
                );
                Some(attachments.to_nbt_for_save(
                    sunrise_mod_runtime::attachments::CodecContext::empty(),
                    |owner, namespace, name, error| {
                        mod_api::__private::report_attachment_save_error(
                            sunrise_mod_runtime::attachments::Holder::BlockEntity([p.0, p.1, p.2]),
                            owner,
                            namespace,
                            name,
                            error,
                        );
                    },
                ))
            }) && let Tag::Compound(map) = &mut saved
                && attachment_compound(map.get(&ATTACHMENTS_KEY.into())).is_ok()
            {
                if data.is_empty() {
                    map.remove(&ATTACHMENTS_KEY.into());
                } else {
                    map.insert(ATTACHMENTS_KEY.into(), Tag::Compound(data));
                }
            }
            saved
        })
        .collect();
    if let Some(extras) = extras {
        for raw in &extras.block_entities {
            let pos = (
                number(raw.get("x")).unwrap_or(0) as i32,
                number(raw.get("y")).unwrap_or(0) as i32,
                number(raw.get("z")).unwrap_or(0) as i32,
            );
            let state = chunk.get(pos.0 & 15, pos.1, pos.2 & 15) as usize;
            let still_there =
                tables.is_none_or(|t| t.block_entity.get(state).copied().unwrap_or(true));
            if still_there && !chunk.block_entities.iter().any(|(p, _)| *p == pos) {
                block_entities
                    .push(crate::block_entity_nbt::canonical(raw).unwrap_or_else(|| raw.clone()));
            }
        }
    }
    let mut kept = extras.map(|e| e.root.clone()).unwrap_or_default();
    for key in STATUS_KEYS {
        kept.remove_str(key);
    }
    let mut root = Tag::Compound(kept);
    for (key, value) in [
        ("DataVersion", Tag::Int(DATA_VERSION)),
        ("xPos", Tag::Int(chunk.x)),
        ("zPos", Tag::Int(chunk.z)),
        ("yPos", Tag::Int(shape.min_section())),
        ("status", string("minecraft:full")),
        ("LastUpdate", Tag::Long(extras.map_or(0, |e| e.last_update))),
        ("sections", Tag::List(sections)),
        ("block_entities", Tag::List(block_entities)),
    ] {
        put(&mut root, key, value);
    }
    if chunk.lit {
        put(&mut root, "isLightOn", Tag::Byte(1));
    }
    if let Some(Tag::Compound(map)) = Some(&mut root) {
        let attachments = if let Some(attachments) = edits.attachments {
            Some(attachments.clone())
        } else if let Some(extras) = extras
            && attachment_compound(map.get(&ATTACHMENTS_KEY.into())).is_ok()
        {
            debug_assert!(
                !extras.attachments.has_live_persistence()
                    || std::thread::current().name() != Some("sunrise-region-writer"),
                "chunk persistence codecs must run on the server thread before region writer handoff"
            );
            Some(extras.attachments.to_nbt_for_save(
                sunrise_mod_runtime::attachments::CodecContext::empty(),
                |owner, namespace, name, error| {
                    mod_api::__private::report_attachment_save_error(
                        sunrise_mod_runtime::attachments::Holder::Chunk([chunk.x, chunk.z]),
                        owner,
                        namespace,
                        name,
                        error,
                    );
                },
            ))
        } else {
            None
        };
        if let Some(attachments) = attachments {
            if attachments.is_empty() {
                map.remove(&ATTACHMENTS_KEY.into());
            } else {
                map.insert(ATTACHMENTS_KEY.into(), Tag::Compound(attachments));
            }
        }
        map.entry("InhabitedTime".into()).or_insert(Tag::Long(0));
        map.entry("structures".into()).or_insert_with(|| {
            Tag::compound([
                ("References", Tag::Compound(Compound::new())),
                ("starts", Tag::Compound(Compound::new())),
            ])
        });
        if !chunk.structure_refs.is_empty()
            && let Some(Tag::Compound(s)) = map.get_str_mut("structures")
        {
            let mut refs: std::collections::BTreeMap<&str, Vec<i64>> = Default::default();
            for (id, (x, z)) in &chunk.structure_refs {
                refs.entry(id)
                    .or_default()
                    .push(i64::from(*x as u32) | i64::from(*z) << 32);
            }
            let refs: Compound = refs
                .into_iter()
                .map(|(id, v)| (id.into(), Tag::LongArray(v)))
                .collect();
            s.insert("References".into(), Tag::Compound(refs));
        }
        let starts: Compound = chunk
            .structure_starts
            .iter()
            .filter_map(|start| match start.save() {
                Some(tag) => Some((start.name.as_str().into(), tag)),
                None => {
                    log::warn!(
                        "Sunrise: structure start {} not saved: one of its pieces cannot be",
                        start.name
                    );
                    None
                }
            })
            .collect();
        if !starts.is_empty()
            && let Some(Tag::Compound(s)) = map.get_str_mut("structures")
        {
            s.insert("starts".into(), Tag::Compound(starts));
        }
        map.entry("PostProcessing".into())
            .or_insert_with(|| Tag::List(vec![Tag::List(Vec::new()); shape.section_count()]));
    }
    if let Some(t) = tables {
        put(&mut root, "Heightmaps", heightmaps(chunk, t, shape));
        let names = |k: u32| t.block_names.get(k as usize).cloned();
        let (blocks, fluids) = extras.map_or((&[][..], &[][..]), |e| {
            (&e.block_ticks[..], &e.fluid_ticks[..])
        });
        put(&mut root, "block_ticks", tick_list(blocks, names));
        put(&mut root, "fluid_ticks", tick_list(fluids, fluid_name));
    }
    Ok(NamedTag {
        name: "".into(),
        tag: root,
    })
}
/// Root keys `encode_with` regenerates; everything else is kept as loaded.
pub(super) const GENERATED_KEYS: [&str; 13] = [
    "DataVersion",
    "xPos",
    "zPos",
    "yPos",
    "LastUpdate",
    "isLightOn",
    "sections",
    "block_entities",
    "Heightmaps",
    "block_ticks",
    "fluid_ticks",
    "entities",
    "CarvingMask",
];
/// Root keys that say how far a chunk is generated, with their names before 26.4: written from
/// the chunk itself, never as loaded.
pub(super) const STATUS_KEYS: [&str; 4] = ["status", "retrogen", "Status", "below_zero_retrogen"];

/// [`encode_with`] of a proto chunk, and panics when it does.
pub fn encode_proto(
    proto: &SavedProto,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
    items: &crate::items::Items,
) -> NamedTag {
    encode_proto_with_attachments(proto, registry, biomes, tables, shape, items, None)
        .expect("every biome has a value")
}

pub(super) fn encode_proto_with_attachments(
    proto: &SavedProto,
    registry: &BlockRegistry,
    biomes: &Biomes,
    tables: Option<&SaveTables>,
    shape: LevelShape,
    items: &crate::items::Items,
    attachments: Option<&Compound>,
) -> std::io::Result<NamedTag> {
    let mut root = encode_full(
        &proto.column,
        registry,
        biomes,
        tables,
        shape,
        items,
        ChunkEncodingEdits {
            block_entities: true,
            attachments,
            block_entity_attachments: None,
        },
    )?;
    let status = if proto.decorated {
        ChunkStatus::Features
    } else {
        ChunkStatus::Terrain
    };
    // ProtoChunk.postProcessing: one list per section, packed section offsets.
    let mut marks = vec![Vec::new(); shape.section_count()];
    for &[x, y, z] in &proto.column.postprocess {
        let section = usize::try_from((y - shape.min_y) >> 4).ok();
        if let Some(list) = section.and_then(|s| marks.get_mut(s)) {
            list.push(Tag::Short(
                ((x & 15) | (y & 15) << 4 | (z & 15) << 8) as i16,
            ));
        }
    }
    if let Some(noise) = proto.noise_biomes.as_ref().filter(|_| !proto.decorated)
        && let Tag::Compound(map) = &mut root.tag
        && let Some(Tag::List(sections)) = map.get_str_mut("sections")
    {
        for section in sections {
            if let Some((y, index)) = section_at(section, noise.min_section, noise.sections.len()) {
                let cells = encode_container(&noise.sections[index], biomes)
                    .map_err(|error| unsaveable(y as i32, "noise_biomes", error))?;
                put(section, "noise_biomes", cells);
            }
        }
    }
    // The light steps come after every status written here.
    if let Tag::Compound(map) = &mut root.tag {
        map.remove_str("isLightOn");
    }
    // An unfinished upgrade ends when its target is reached.
    let kept = proto.column.saved.as_deref().map(|extras| &extras.root);
    if let Some(tag) = kept.and_then(|root| root.get_str("retrogen"))
        && RetroGen::from_nbt(tag).is_ok_and(|retrogen| status < retrogen.target_status())
    {
        put(&mut root.tag, "retrogen", tag.clone());
    }
    for (key, value) in [
        ("status", string(status.name())),
        ("block_entities", Tag::List(proto.block_entities.clone())),
        ("entities", Tag::List(proto.entities.clone())),
        (
            "PostProcessing",
            Tag::List(marks.into_iter().map(Tag::List).collect()),
        ),
    ] {
        put(&mut root.tag, key, value);
    }
    Ok(root)
}
