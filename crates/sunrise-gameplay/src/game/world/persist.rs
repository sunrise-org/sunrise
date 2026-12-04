//! Saving and loading the game state that lives outside chunk blocks:
//! entities (`entities/*.mca`, per chunk like vanilla's `EntityStorage`) and
//! scheduled block/fluid ticks (chunk `block_ticks`/`fluid_ticks`).
use crate::game::server_side::lan_entities::{
    advance_entity_id_counter, candidate_entity_id, commit_decoded_entity_id, commit_next_entity_id,
};
use sunrise_gameplay_common::game::GameGameExt3;
#[path = "persist/display.rs"]
pub mod display;
#[path = "persist/loaded_pass.rs"]
mod loaded_pass;
pub(in crate::game) use loaded_pass::{FreshTree, StagedEntityTree};
#[path = "persist/object_memory.rs"]
mod object_memory;
#[path = "persist/spawn_tree.rs"]
mod spawn_tree;
pub(in crate::game) use spawn_tree::SpawnTree;
#[path = "persist/hurt_by_refs.rs"]
mod hurt_by_refs;
#[path = "persist/unload_sweep.rs"]
mod unload_sweep;

use super::FallingBlock;
use {
    sunrise_gameplay_common::game::end_state::SummonedEye,
    sunrise_gameplay_common::game::entity_memory::EntityMemory,
    sunrise_gameplay_common::game::entity_memory::OffLevel,
    sunrise_gameplay_common::game::interactions_common::InteractionState,
    sunrise_gameplay_common::game::interactions_common::is_interaction,
    sunrise_gameplay_common::game::piston_nbt::block_entity_pos,
    sunrise_gameplay_common::game::potions_common::area_effect_cloud_to_nbt,
};

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use sunrise_core::{
    geometry::{Direction, Vec3},
    position::{BlockPos, ChunkPos},
    random::RandomSource,
    ticks::ChunkTicks,
};
use sunrise_game_data::{Result, scoreboard::Scoreboard};
use sunrise_level::{chunk::Chunk, random_source};
use sunrise_mod_runtime::attachments::{ATTACHMENTS_KEY, attachment_compound};
pub use sunrise_sim::entity_nbt::add_passengers;
use sunrise_sim::{
    entity_nbt,
    mobs::{Mob, Who},
    save::{ChunkExtras, random_uuid, text, uuid_from_text, uuid_text},
};
use {
    sunrise_core::nbt::Tag,
    sunrise_world::{level::MovingPiston, registry::BlockStateId},
};

/// The UUID an entity loads with: the saved one, else the one its constructor made.
/// `Entity.<init>` always draws it from the entity's own random, so the draw is taken
/// whether or not the tag has a UUID (as `load_item_transferred` and `load_mob` do).
fn with_constructor_uuid(saved: Option<[i32; 4]>) -> Option<[i32; 4]> {
    let made = sunrise_sim::save::insecure_uuid(&mut random_source::entity());
    Some(saved.unwrap_or(made))
}
/// `Entity.saveWithoutId`: materialize the mandatory fields of an entity
/// whose simulation state is still represented by its loaded compound.
pub(in crate::game::server_side) fn write_static_entity_fields(tag: &mut Tag) {
    use sunrise_game_data::nbt_path::int_value;
    use sunrise_sim::save::float;

    let int = |key, default| tag.get(key).and_then(int_value).unwrap_or(default);
    let motion = entity_nbt::loaded_motion(tag);
    let fall_distance = float(tag.get("fall_distance")).unwrap_or(0.0);
    let values = [
        (
            "Motion",
            sunrise_sim::save::doubles(&[motion.x, motion.y, motion.z]),
        ),
        (
            "fall_distance",
            Tag::Double(if fall_distance == 0.0 {
                0
            } else {
                fall_distance.to_bits()
            }),
        ),
        ("Fire", Tag::Short(int("Fire", 0) as i16)),
        ("Air", Tag::Short(int("Air", 300) as i16)),
        (
            "OnGround",
            Tag::Byte(i8::from(entity_nbt::flag(tag, "OnGround"))),
        ),
        (
            "Invulnerable",
            Tag::Byte(i8::from(entity_nbt::flag(tag, "Invulnerable"))),
        ),
        ("PortalCooldown", Tag::Int(int("PortalCooldown", 0))),
    ];
    if let Tag::Compound(fields) = tag {
        for (key, value) in values {
            fields.insert(key.into(), value);
        }
    }
}

/// Why the engine is collecting entity tags. Structure capture is not a world save.
#[derive(Clone, Copy)]
pub enum EntitySnapshot {
    Save,
    Unload,
    Structure,
}

/// Runtime ownership paired with the serialized tree out of band. UUIDs are
/// admission identities, not keys for matching these distinct object states.
#[derive(Debug)]
pub struct TransferredVehicleTree {
    source_id: u32,
    kind: VehicleTreeKind,
    pub name: String,
    state: super::entity_initialization::TransferredEntityState,
    passengers: Vec<TransferredVehicleTree>,
}

impl TransferredVehicleTree {
    pub(in crate::game::server_side) fn is_transient(&self) -> bool {
        self.state.transient
    }
}

pub struct RestoredVehicleTree {
    pub root: u32,
    pub by_source: HashMap<u32, u32>,
}

#[derive(Clone, Copy, Debug)]
enum VehicleTreeKind {
    Mob,
    Boat,
    Cart,
    General,
    Stand,
    Other,
}

/// The boundary has paired each modeled NBT node with exactly one captured
/// object state before any destination object or attachment map is installed.
pub struct PreparedVehicleTransfer {
    source_id: u32,
    tag: Tag,
    kind: VehicleTreeKind,
    name: String,
    state: super::entity_initialization::TransferredEntityState,
    passengers: Vec<PreparedVehicleTransfer>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobObject {
    Resident(usize),
    OffLevel(u32),
}

/// The key that marks a compound queued with the chunk loads as a fresh add
/// (`PersistentEntitySectionManager.addNewEntity`: `/summon`, a portal
/// arrival), not an entity loaded from disk. Taken off before the compound
/// is kept or saved.
const FRESH_ADD: &str = "sunrise:fresh_add";

/// The kinds `load_unlisted` loads, before `load_listed` sees them.
const UNLISTED_KINDS: &[&str] = &[
    "minecraft:area_effect_cloud",
    "minecraft:evoker_fangs",
    "minecraft:ominous_item_spawner",
    "minecraft:ender_dragon",
    "minecraft:end_crystal",
    "minecraft:item_frame",
    "minecraft:glow_item_frame",
    "minecraft:cushion",
    "minecraft:painting",
    "minecraft:lightning_bolt",
];

/// Queue `tag` with the chunk loads as a fresh add.
pub fn mark_fresh(tag: &mut Tag) {
    if let Tag::Compound(c) = tag {
        c.insert(FRESH_ADD.into(), Tag::Byte(1));
    }
}

/// The key that marks a compound queued with the chunk loads as an entity
/// moving within its level (an End gateway: `Entity.teleport` takes
/// `teleportSameDimension`, which moves the entity without removing it), so
/// it doesn't join the level again. Taken off like [`FRESH_ADD`].
const SAME_LEVEL_MOVE: &str = "sunrise:same_level_move";

/// `PrimedTnt.readAdditionalSaveData`: `getShortOr("fuse", 80)` accepts any
/// numeric tag; floating values floor to int before the short narrowing.
pub(in crate::game::server_side) fn tnt_fuse(tag: &Tag) -> i32 {
    i32::from(match tag.get("fuse") {
        Some(Tag::Float(v)) => f32::from_bits(*v).floor() as i32 as i16,
        Some(Tag::Double(v)) => f64::from_bits(*v).floor() as i32 as i16,
        other => sunrise_sim::save::number(other).unwrap_or(80) as i16,
    })
}

/// Whether `tag` was queued as a move within its level; the mark comes off.
fn take_moved(tag: &mut Tag) -> bool {
    match tag {
        Tag::Compound(c) => c.remove(&SAME_LEVEL_MOVE.into()).is_some(),
        _ => false,
    }
}

/// Whether `tag` was queued as a fresh add; the mark comes off.
pub fn take_fresh(tag: &mut Tag) -> bool {
    match tag {
        Tag::Compound(c) => c.remove(&FRESH_ADD.into()).is_some(),
        _ => false,
    }
}

fn anon_key(kind: &str, p: Vec3) -> (String, [u64; 3]) {
    (
        kind.to_owned(),
        [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()],
    )
}
/// The loaded compound underneath the fields Sunrise models: what the entity was
/// loaded with, with every key of `modelled` replacing its loaded value.
pub(in crate::game::server_side) fn with_raw(modelled: Tag, raw: Option<&Tag>) -> Tag {
    with_raw_over(modelled, raw, &[])
}
/// The orb saves ticked Fire and stored (not ticked) Air over the loaded compound.
pub const ORB_LIVE: &[&str] = &["Fire", "Air"];
/// [`with_raw`] for a writer that simulates some of the fields Sunrise
/// otherwise invents: the keys in `live` keep the writer's value.
pub fn with_raw_over(mut modelled: Tag, raw: Option<&Tag>, live: &[&str]) -> Tag {
    if let (Some(Tag::Compound(raw)), Tag::Compound(fields)) = (raw, &modelled) {
        let mut out = raw.clone();
        for (key, value) in fields {
            // Defaults Sunrise invents for fields it does not simulate give way to the save.
            let key_text = key.to_string_lossy();
            let invented = matches!(
                key_text.as_ref(),
                "Fire" | "Air" | "Invulnerable" | "PortalCooldown" | "HasBeenShot"
            ) && !live.contains(&key_text.as_ref());
            if !(invented && out.contains_key(key)) {
                out.insert(key.clone(), value.clone());
            }
        }
        modelled = Tag::Compound(out);
    }
    // The overlay may restore raw bytes for fields whose false value the
    // live writer omitted. Entity.saveWithoutId always writes booleans.
    let on_ground = entity_nbt::flag(&modelled, "OnGround");
    let no_gravity = entity_nbt::flag(&modelled, "NoGravity");
    entity_nbt::write_saved_flags(&mut modelled, on_ground, no_gravity);
    modelled
}

pub fn read_attachments(
    tag: &Tag,
    id: u32,
    maps: &mut HashMap<
        u32,
        sunrise_mod_runtime::attachments::Attachments,
        impl std::hash::BuildHasher,
    >,
    live: bool,
) {
    if let Ok(Some(data)) = attachment_compound(tag.get(ATTACHMENTS_KEY)) {
        match maps.get_mut(&id) {
            // Made by `entity_constructing` listeners just now: saved values win.
            Some(map) if !live => map.read_saved_over(data.clone()),
            Some(_) => {}
            None => {
                maps.insert(
                    id,
                    sunrise_mod_runtime::attachments::Attachments::from_nbt(data.clone()),
                );
            }
        }
    }
}

/// Overlay one modeled object's contents. Raw passengers retain their own payload.
pub fn write_attachments(
    tag: &mut Tag,
    id: u32,
    maps: &sunrise_gameplay_common::game::native_collider_state::EntityMaps,
    encode_context: sunrise_mod_runtime::attachments::CodecContext<'_>,
) {
    if let Tag::Compound(root) = tag {
        maps.write_collider(root, id);
        if let Some(map) = maps.get(&id)
            && attachment_compound(root.get(&ATTACHMENTS_KEY.into())).is_ok()
        {
            let holder = sunrise_mod_runtime::attachments::Holder::Entity(id);
            let data = map.to_nbt_for_save(encode_context, |owner, namespace, name, error| {
                mod_api::__private::report_attachment_save_error(
                    holder, owner, namespace, name, error,
                );
            });
            if data.is_empty() {
                root.remove(&ATTACHMENTS_KEY.into());
            } else {
                root.insert(ATTACHMENTS_KEY.into(), Tag::Compound(data));
            }
        }
    }
}

fn painting_center(p: &sunrise_sim::entities::Painting) -> Vec3 {
    let (lo, hi) = p.bounds();
    Vec3::new(
        (lo[0] + hi[0]) / 2.0,
        (lo[1] + hi[1]) / 2.0,
        (lo[2] + hi[2]) / 2.0,
    )
}
/// `EntitySectionStorage.getExistingSectionsInChunk`: a chunk's sections in
/// packed `SectionPos` order, whose low 20 bits are the section Y: section 0
/// upward, then the negative sections. A record without a position goes last.
fn section_order(tag: &Tag) -> u32 {
    entity_nbt::position(tag).map_or(u32::MAX, |at| {
        ((at.y.floor() as i32 >> 4) as u32) & 0xF_FFFF
    })
}

#[inline(always)]
fn sort_structure_entity_columns(chunks: &mut [(ChunkKey, Vec<Tag>)]) {
    // `EntitySectionStorage.forEachAccessibleNonEmptySection` walks signed X, then packed Z and Y.
    chunks.sort_unstable_by_key(|&((x, z), _)| (x, (z as u32) & 0x3F_FFFF, z));
}

#[cfg(test)]
mod structure_entity_order_tests {
    use super::*;

    #[test]
    fn section_order_sorts_fixed_columns_with_packed_z_aliases() {
        let columns = [(1, 0), (0, -1), (0, 1 << 22), (0, 1), (0, 0), (-1, 0)];
        let mut chunks = columns.map(|key| (key, Vec::new()));
        sort_structure_entity_columns(&mut chunks);
        assert_eq!(
            chunks.map(|(key, _)| key),
            [(-1, 0), (0, 0), (0, 1 << 22), (0, 1), (0, -1), (1, 0)]
        );
    }
}

fn chunk_of(p: Vec3) -> (i32, i32) {
    ((p.x.floor() as i32) >> 4, (p.z.floor() as i32) >> 4)
}

/// Forgets what `level` kept of entity `id`, which left it.
pub(in crate::game) fn forget_entity_in_level(
    level: &mut sunrise_gameplay_common::game::CommonLevel,
    id: u32,
) {
    let persist = &mut level.persist;
    persist.transient.remove(&id);
    persist.uuids.remove(&id);
    persist.score_destroyed.remove(&id);
    persist.raw.remove(&id);
    persist.no_physics.remove(&id);
    persist.piston_movement.remove(&id);
}

impl crate::game::ServerGame<'_> {
    /// Saved ticks and the save time for a chunk about to be written.
    pub fn attach_save_data(&self, lp: &crate::game::server_side::ServerTurn, chunk: &mut Chunk) {
        let pos = ChunkPos::new(chunk.x, chunk.z);
        let time = self.level_data.game_time;
        let mut extras: ChunkExtras = chunk.saved.as_deref().cloned().unwrap_or_default();
        extras.block_entity_attachments = lp
            .common
            .lv
            .world
            .block_entities
            .chunk_attachments(chunk.x, chunk.z);
        // ComparatorBlockEntity.saveAdditional: the output belongs to the
        // circuit, not the inventory map. Overlay only that field on the raw
        // compound so components and other saved data survive.
        for (p, output) in &lp.common.lv.block_ticks.comparator_outputs {
            if (p.x >> 4, p.z >> 4) != (chunk.x, chunk.z)
                || self
                    .common
                    .res
                    .facts()
                    .get(chunk.block(p.x & 15, p.y, p.z & 15))
                    .name
                    .as_ref()
                    != "minecraft:comparator"
            {
                continue;
            }
            let at = [p.x, p.y, p.z];
            let index = extras
                .block_entities
                .iter()
                .position(|t| block_entity_pos(t) == at);
            let tag = match index {
                Some(i) => &mut extras.block_entities[i],
                None => {
                    extras.block_entities.push(Tag::compound([
                        ("id", Tag::String("minecraft:comparator".into())),
                        ("x", Tag::Int(p.x)),
                        ("y", Tag::Int(p.y)),
                        ("z", Tag::Int(p.z)),
                    ]));
                    extras.block_entities.last_mut().unwrap()
                }
            };
            if text(tag.get("id")).as_deref() != Some("minecraft:comparator") {
                *tag = Tag::compound([
                    ("id", Tag::String("minecraft:comparator".into())),
                    ("x", Tag::Int(p.x)),
                    ("y", Tag::Int(p.y)),
                    ("z", Tag::Int(p.z)),
                ]);
            }
            if let Tag::Compound(c) = tag {
                c.insert("OutputSignal".into(), Tag::Int(*output));
            }
        }
        // HopperBlockEntity.saveAdditional: its inventory is modelled, but its
        // transfer phase lives in Game. The snapshot's source overlay preserves
        // the remaining NBT without changing the live source compound.
        for (p, state) in &lp.lv.hoppers {
            if (p.0 >> 4, p.2 >> 4) != (chunk.x, chunk.z)
                || self
                    .common
                    .res
                    .facts()
                    .get(chunk.block(p.0 & 15, p.1, p.2 & 15))
                    .name
                    .as_ref()
                    != "minecraft:hopper"
            {
                continue;
            }
            let index = extras.block_entity_sources.iter().position(|(q, _)| q == p);
            let tag = match index {
                Some(i) => &mut extras.block_entity_sources[i].1,
                None => {
                    extras.block_entity_sources.push((
                        *p,
                        Tag::compound([
                            ("id", Tag::String("minecraft:hopper".into())),
                            ("x", Tag::Int(p.0)),
                            ("y", Tag::Int(p.1)),
                            ("z", Tag::Int(p.2)),
                        ]),
                    ));
                    &mut extras.block_entity_sources.last_mut().unwrap().1
                }
            };
            if text(tag.get("id")).as_deref() != Some("minecraft:hopper") {
                *tag = Tag::compound([
                    ("id", Tag::String("minecraft:hopper".into())),
                    ("x", Tag::Int(p.0)),
                    ("y", Tag::Int(p.1)),
                    ("z", Tag::Int(p.2)),
                ]);
            }
            if let Tag::Compound(c) = tag {
                c.insert("TransferCooldown".into(), Tag::Int(state.cooldown));
            }
        }
        // A chunk the scheduler hasn't registered yet (one loaded and
        // unloaded again before the next tick) still holds its saved ticks:
        // `register_chunk_ticks` empties that list once it takes them.
        if let Some(t) = lp.common.lv.block_ticks.blocks.chunk(pos) {
            extras.block_ticks = t.pack(time);
        }
        if let Some(t) = lp.common.lv.block_ticks.fluids.chunk(pos) {
            extras.fluid_ticks = t.pack(time);
        }
        extras.last_update = time;
        // PistonMovingBlockEntity.saveAdditional: a block caught mid-move is
        // saved with its chunk (#3310).
        let encode_context = self.attachment_codec_context(lp);
        for (p, piston) in &lp.common.lv.block_ticks.moving_pistons {
            if (p.x >> 4, p.z >> 4) != (chunk.x, chunk.z) {
                continue;
            }
            extras
                .block_entities
                .retain(|tag| block_entity_pos(tag) != [p.x, p.y, p.z]);
            extras.block_entities.push(self.common.saved_moving_piston(
                &lp.common,
                *p,
                piston,
                encode_context.as_ref(),
            ));
        }
        // TheEndGatewayBlockEntity saves its Age (the server copy's).
        for tag in &mut extras.block_entities {
            let pos = [tag.get("x"), tag.get("y"), tag.get("z")]
                .map(|v| sunrise_sim::save::number(v).unwrap_or(0) as i32);
            if let Some(g) = lp.lv.anims.gateway_servers.get(&pos)
                && let Some(age) = tag.get_mut("Age")
            {
                *age = sunrise_core::nbt::Tag::Long(g.age);
            }
        }
        if let Some(t) = lp.common.lv.world.inhabited.get(&(chunk.x, chunk.z)) {
            extras
                .root
                .insert("InhabitedTime".into(), sunrise_core::nbt::Tag::Long(*t));
        }
        chunk.saved = Some(Arc::new(extras));
    }
    /// Register a newly resident chunk with the tick scheduler, with the
    /// block and fluid ticks it was saved with (`LevelChunk.registerTickContainerInLevel`
    /// at FULL). They are unpacked when the chunk starts ticking
    /// (`start_ticking_chunks`).
    pub fn register_chunk_ticks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: (i32, i32),
    ) {
        let pos = ChunkPos::new(key.0, key.1);
        let saved = lp
            .common
            .lv
            .world
            .chunks
            .get(&key)
            .and_then(|c| c.saved.clone());
        // Load before the first block-entity tick, including while ticks are
        // frozen. The scheduler's maps are authoritative from this point on.
        if let Some(saved) = saved.as_deref() {
            for tag in &saved.block_entities {
                let p = block_entity_pos(tag);
                if text(tag.get("id")).as_deref() == Some("minecraft:comparator")
                    && self.common.data_block_name(&lp.common, p) == "minecraft:comparator"
                    && let Some(tag) = sunrise_game_data::block_entity_nbt::canonical(tag)
                    && let Some(Tag::Int(output)) = tag.get("OutputSignal")
                {
                    lp.common
                        .lv
                        .block_ticks
                        .comparator_outputs
                        .insert(BlockPos::new(p[0], p[1], p[2]), *output);
                }
            }
            for (p, tag) in &saved.block_entity_sources {
                if text(tag.get("id")).as_deref() == Some("minecraft:hopper")
                    && self.common.data_block_name(&lp.common, [p.0, p.1, p.2])
                        == "minecraft:hopper"
                {
                    lp.lv
                        .hoppers
                        .insert(*p, super::machines::HopperState::load(tag));
                }
            }
        }
        // ChunkAccess.inhabitedTime as saved.
        if let Some(Tag::Long(t)) = saved
            .as_deref()
            .and_then(|s| s.root.get(&"InhabitedTime".into()))
        {
            lp.common.lv.world.inhabited.insert(key, *t);
        }
        let (blocks, fluids) = saved.as_deref().map_or((Vec::new(), Vec::new()), |s| {
            (s.block_ticks.clone(), s.fluid_ticks.clone())
        });
        let loaded = !blocks.is_empty() || !fluids.is_empty();
        if lp
            .common
            .lv
            .block_ticks
            .add_chunk(
                pos,
                ChunkTicks::from_saved(blocks),
                ChunkTicks::from_saved(fluids),
            )
            .is_ok()
            && loaded
        {
            lp.lv.tick_chunks.wait(key);
        }
        // The saved list is consumed: later saves take the scheduler's ticks.
        if loaded && let Some(c) = lp.common.lv.world.chunks.get_mut(&key) {
            let c = Arc::make_mut(c);
            if let Some(s) = c.saved.as_mut() {
                let s = Arc::make_mut(s);
                s.block_ticks.clear();
                s.fluid_ticks.clear();
            }
        }
        // PistonMovingBlockEntity.loadAdditional: blocks saved mid-move carry
        // on moving; later saves take them from the level (#3310).
        let pistons: Vec<_> = saved.as_deref().map_or_else(Vec::new, |s| {
            s.block_entities
                .iter()
                .filter_map(|tag| self.moving_piston_from_nbt(lp, tag))
                .collect()
        });
        if pistons.is_empty() {
            return;
        }
        for &(pos, piston) in &pistons {
            self.common
                .restore_moving_piston(&mut lp.common, pos, piston, saved.as_deref());
        }
        if let Some(c) = lp.common.lv.world.chunks.get_mut(&key) {
            let c = Arc::make_mut(c);
            if let Some(s) = c.saved.as_mut() {
                Arc::make_mut(s).block_entities.retain(|tag| {
                    let at = block_entity_pos(tag);
                    !pistons.iter().any(|(p, _)| [p.x, p.y, p.z] == at)
                });
            }
        }
    }
    /// `PistonMovingBlockEntity.loadAdditional`, for a `minecraft:piston`
    /// entity whose block is still a moving piston.
    fn moving_piston_from_nbt(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        tag: &Tag,
    ) -> Option<(BlockPos, MovingPiston)> {
        use sunrise_sim::save::{float, number, text};
        if text(tag.get("id")).as_deref() != Some("minecraft:piston") {
            return None;
        }
        let [x, y, z] = block_entity_pos(tag);
        let here = lp.common.lv.world.block(x, y, z);
        if &*self.common.res.facts().get(here).name != "minecraft:moving_piston" {
            return None;
        }
        let moved_state = tag
            .get("blockState")
            .and_then(|t| self.state_from_nbt(t))
            .or_else(|| {
                self.common
                    .pack
                    .assets
                    .registry
                    .default_state("minecraft:air")
            })?;
        let direction = usize::try_from(number(tag.get("facing")).unwrap_or(0))
            .ok()
            .and_then(|i| Direction::ALL.get(i).copied())
            .unwrap_or(Direction::Down);
        let progress = float(tag.get("progress")).unwrap_or(0.0) as f32;
        let flag = |k: &str| number(tag.get(k)).unwrap_or(0) != 0;
        Some((
            BlockPos::new(x, y, z),
            MovingPiston {
                moved_state,
                direction,
                extending: flag("extending"),
                source: flag("source"),
                progress,
                progress_o: progress,
                last_ticked: 0,
                death_ticks: 0,
                id: 0,
            },
        ))
    }
    /// The kinds `entity_lists!` does not hold: `Err` hands the compound back
    /// when `kind` is not one of them.
    pub fn load_unlisted(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        kind: &str,
        uuid: Option<[i32; 4]>,
        tag: Tag,
    ) -> std::result::Result<(), Tag> {
        self.load_unlisted_transferred(lp, key, kind, uuid, tag, &mut None)
    }
    pub(in crate::game::server_side) fn load_unlisted_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        kind: &str,
        uuid: Option<[i32; 4]>,
        tag: Tag,
        transferred: &mut Option<super::entity_initialization::TransferredEntityState>,
    ) -> std::result::Result<(), Tag> {
        if !UNLISTED_KINDS.contains(&kind) {
            return Err(tag);
        }
        match kind {
            "minecraft:area_effect_cloud" => {
                let id = if let Some(state) = transferred.take() {
                    self.load_potion_cloud_transferred(lp, &tag, Some(state))
                } else {
                    self.load_potion_cloud(lp, &tag)
                };
                if let Some(id) = id {
                    let uuid = with_constructor_uuid(uuid);
                    self.remember(lp, id, uuid, tag);
                }
            }
            "minecraft:evoker_fangs" => {
                if let Some(at) = entity_nbt::position(&tag) {
                    let id = commit_next_entity_id(&mut self.server.next_entity);
                    let delay = sunrise_sim::save::number(tag.get("Warmup")).unwrap_or(0) as i32;
                    let owner = self.loaded_fangs_owner(lp, &tag);
                    if let Some(state) = transferred.take() {
                        self.adopt_transferred_entity_state(lp, id, state);
                    }
                    self.common.insert_fangs(
                        &mut lp.common,
                        id,
                        [at.x, at.y, at.z],
                        entity_nbt::loaded_rotation(&tag)[0],
                        delay,
                        owner,
                    );
                    self.restore_installed_fangs(lp, id, uuid, tag);
                }
            }
            "minecraft:ominous_item_spawner" => {
                if let Some(state) = transferred.take() {
                    self.load_ominous_item_spawner_transferred(lp, tag, Some(state));
                } else {
                    self.load_ominous_item_spawner(lp, tag);
                }
            }
            "minecraft:ender_dragon" => {
                if let Some(state) = transferred.take() {
                    self.load_dragon_transferred(lp, tag, uuid, Some(state), false);
                } else {
                    self.load_dragon(lp, tag, uuid);
                }
            }
            "minecraft:end_crystal" => {
                if let Some(state) = transferred.take() {
                    self.load_crystal_transferred(lp, tag, uuid, Some(state));
                } else {
                    self.load_crystal(lp, tag, uuid);
                }
            }
            "minecraft:item_frame" | "minecraft:glow_item_frame" => {
                if let Some(state) = transferred.take() {
                    self.load_item_frame_transferred(lp, tag, uuid, Some(state));
                } else {
                    self.load_item_frame(lp, tag, uuid);
                }
            }
            "minecraft:cushion" => {
                if let Some(state) = transferred.take() {
                    self.load_cushion_transferred(lp, tag, uuid, Some(state));
                } else {
                    self.load_cushion(lp, tag, uuid);
                }
            }
            "minecraft:painting" => {
                if let Some(state) = transferred.take() {
                    self.load_painting_transferred(lp, tag, uuid, key, Some(state));
                } else {
                    self.load_painting(lp, tag, uuid, key);
                }
            }
            "minecraft:lightning_bolt" => {
                let _ = self.load_bolt(lp, tag, None, false);
            }
            _ => return Err(tag),
        }
        Ok(())
    }

    #[inline(always)]
    fn restore_installed_fangs(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: Option<[i32; 4]>,
        tag: Tag,
    ) {
        let last = lp.common.lv.entities.fangs.list.len() - 1;
        let motion = entity_nbt::loaded_motion(&tag);
        let fire = entity_nbt::fire_ticks_from_nbt(&tag);
        let has_visual_fire = entity_nbt::flag(&tag, "HasVisualFire");
        lp.common.lv.entities.fangs.list.update(last, |f| {
            f.motion = motion;
            f.fire_ticks = fire;
            f.has_visual_fire = has_visual_fire;
        });
        let uuid = with_constructor_uuid(uuid);
        self.remember(lp, id, uuid, tag);
    }

    /// A saved dropped item.
    pub fn load_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_item_transferred(lp, tag, uuid, None);
    }

    /// A saved experience orb (or the orbs it stands for).
    pub fn load_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_orb_transferred(lp, tag, uuid, None);
    }

    /// A saved arrow or spectral arrow.
    pub fn load_arrow(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        player_uuid: Option<[i32; 4]>,
    ) {
        self.load_arrow_transferred(lp, tag, uuid, player_uuid, None);
    }

    /// A saved llama spit or shulker bullet.
    pub(in crate::game::server_side) fn load_spit_or_bullet(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        player_uuid: Option<[i32; 4]>,
    ) {
        self.load_spit_or_bullet_transferred(lp, tag, uuid, player_uuid, None);
    }

    /// `ShulkerBullet.readAdditionalSaveData`'s `Target`, resolved over the UUID
    /// bridge: the `Who` of the loaded player or mob that UUID names, or `None`
    /// for one that is not here. Vanilla keeps the UUID and re-resolves it every
    /// tick; a `Who` can only name an entity in the level, so a target that is
    /// away leaves the bullet with none and it falls (`ShulkerBullet.tick`).
    fn bullet_target(&self, lp: &crate::game::server_side::ServerTurn, tag: &Tag) -> Option<Who> {
        self.who_by_uuid(lp, entity_nbt::bullet_target(tag)?)
    }
    /// A saved fireball or wind charge.
    pub fn load_fireball(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        player_uuid: Option<[i32; 4]>,
    ) {
        self.load_fireball_transferred(lp, tag, uuid, player_uuid, None);
    }

    /// A saved thrown item.
    pub fn load_throwable(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        player_uuid: Option<[i32; 4]>,
    ) {
        self.load_throwable_transferred(lp, tag, uuid, player_uuid, None);
    }

    /// A saved falling block.
    pub(in crate::game::server_side) fn load_falling(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_falling_transferred(lp, tag, uuid, None);
    }

    /// A saved thrown trident.
    pub fn load_trident(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_trident_transferred(lp, tag, uuid, None);
    }

    /// A saved firework rocket.
    pub(in crate::game::server_side) fn load_rocket(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        player_uuid: Option<[i32; 4]>,
    ) {
        self.load_rocket_transferred(lp, tag, uuid, player_uuid, None);
    }

    /// `PrimedTnt.readAdditionalSaveData`: its numeric short fuse (80 when absent) and motion.
    // Its Passengers ride it (EntityType.loadEntityRecursive forces them on).
    pub fn load_tnt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_tnt_transferred(lp, tag, uuid, None);
    }

    /// A saved boat.
    pub fn load_boat(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        k: &str,
    ) {
        self.load_boat_transferred(lp, tag, uuid, k, None);
    }

    /// A saved minecart.
    pub fn load_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        k: &str,
    ) {
        self.load_cart_transferred(lp, tag, uuid, k, None);
    }

    /// A saved armor stand.
    pub fn load_armor_stand(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_armor_stand_transferred(lp, tag, uuid, None)
    }
    pub(in crate::game::server_side) fn load_armor_stand_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) {
        advance_entity_id_counter(&mut self.server.next_entity);
        if let Some(mut a) = entity_nbt::armor_stand_from_nbt(&tag, self.server.next_entity) {
            let mut tag = tag;
            let riders = self.take_passengers(lp, &mut tag);
            a.live
                .retain_supplier(self.common.motion.attributes(), "minecraft:armor_stand");
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, a.core.id, state);
            }
            // Entity.<init>: its own random's first draws, saved UUID or not.
            let uuid = with_constructor_uuid(uuid);
            let id = a.core.id;
            self.remember_loaded_entity_before_bound_install(
                lp,
                id,
                uuid,
                tag,
                &mut a.attachment_lifetime,
            );
            lp.common.lv.entities.armor_stands.push(a);
            self.load_passengers(lp, id, riders);
        }
    }

    /// The saved ender dragon.
    pub fn load_dragon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_dragon_transferred(lp, tag, uuid, None, true)
    }
    pub(in crate::game::server_side) fn load_dragon_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
        from_disk: bool,
    ) {
        // The loaded dragon's own random (`Entity.random`): loading draws
        // nothing from the level's.
        let seed = random_source::unique_seed();
        if lp.common.lv.entities.dragon.is_none()
            && let Some(mut d) =
                sunrise_gameplay_common::game::dragon_common::Dragon::from_nbt(&tag, seed)
        {
            // EnderDragon's constructor takes its id and its
            // parts' from the entity counter.
            d.live
                .retain_supplier(self.common.motion.attributes(), "minecraft:ender_dragon");
            d.id = candidate_entity_id(self.server.next_entity);
            super::dragon::commit_dragon_and_part_ids(&mut self.server.next_entity);
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, d.id, state);
            }
            let uuid = with_constructor_uuid(uuid);
            if from_disk && let Some(saved_uuid) = uuid.or_else(|| entity_nbt::uuid(&tag)) {
                if lp.common.lv.persist.dragon_death_canceled.is_none() {
                    let (set, on_disk) = lp.lv.save.0.load_dragon_death_canceled();
                    lp.common.lv.persist.dragon_death_canceled = Some(set);
                    lp.common.lv.persist.entity_metadata_on_disk = on_disk;
                }
                if lp
                    .common
                    .lv
                    .persist
                    .dragon_death_canceled
                    .as_mut()
                    .is_some_and(|set| set.remove(&saved_uuid))
                {
                    d.death_canceled = true;
                }
            }
            self.remember_tags(lp, d.id, &tag);
            self.remember_uuid(lp, d.id, uuid, &tag);
            d.join = sunrise_sim::join_seq::JoinSeq::next();
            assert!(lp.common.lv.entities.dragon.install(d).is_ok());
        }
    }

    /// A saved end crystal.
    pub(in crate::game::server_side) fn load_crystal(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_crystal_transferred(lp, tag, uuid, None)
    }
    pub(in crate::game::server_side) fn load_crystal_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) {
        // The constructor's draws; the saved UUID replaces the one it drew.
        let (drawn, _) = sunrise_gameplay_common::game::dragon_common::Crystal::own_draws();
        if let Some(mut c) =
            sunrise_gameplay_common::game::dragon_common::Crystal::from_nbt(&tag, drawn)
        {
            c.time = sunrise_gameplay_common::game::dragon_common::Crystal::start_time(
                c.position,
                drawn,
                self.common.clock.still(),
            );
            // EndCrystal's constructor takes an id from the
            // entity counter.
            advance_entity_id_counter(&mut self.server.next_entity);
            c.id = self.server.next_entity;
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, c.id, state);
            }
            self.remember(lp, c.id, uuid, tag);
            lp.common.lv.entities.crystals.push(c);
        }
    }

    /// A saved item frame.
    pub fn load_item_frame(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_item_frame_transferred(lp, tag, uuid, None)
    }
    pub(in crate::game::server_side) fn load_item_frame_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) {
        advance_entity_id_counter(&mut self.server.next_entity);
        if let Some(mut f) = entity_nbt::item_frame_from_nbt(&tag, self.server.next_entity) {
            let item = f.item.take();
            f.set_item(item);
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, f.id, state);
            }
            self.remember_loaded_entity_before_bound_install(
                lp,
                f.id,
                uuid,
                tag,
                &mut f.attachment_lifetime,
            );
            lp.common.lv.entities.item_frames.push(f);
        }
    }

    /// A saved cushion.
    pub fn load_cushion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
    ) {
        self.load_cushion_transferred(lp, tag, uuid, None)
    }
    pub(in crate::game::server_side) fn load_cushion_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) {
        advance_entity_id_counter(&mut self.server.next_entity);
        if let Some(c) = entity_nbt::cushion_from_nbt(&tag, self.server.next_entity) {
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, c.id, state);
            }
            self.remember(lp, c.id, uuid, tag);
            lp.common.lv.entities.cushions.push(c);
        }
    }

    /// A saved painting, or its compound when its block position is unreadable.
    pub fn load_painting(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        key: ChunkKey,
    ) {
        self.load_painting_transferred(lp, tag, uuid, key, None)
    }
    pub(in crate::game::server_side) fn load_painting_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        uuid: Option<[i32; 4]>,
        key: ChunkKey,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) {
        // Painting.readAdditionalSaveData: a `variant` that does not resolve
        // leaves Painting.defineSynchedData's VariantUtils.getAny in place.
        if let Some((pos, facing, variant)) = entity_nbt::painting_from_nbt(&tag)
            && let Some(v) = world_paintings!(self).saved_or_default(variant.as_deref())
        {
            let id = commit_next_entity_id(&mut self.server.next_entity);
            if let Some(state) = transferred {
                self.adopt_transferred_entity_state(lp, id, state);
            }
            self.remember(lp, id, uuid, tag);
            let mut painting = sunrise_sim::entities::Painting {
                attachment_lifetime: Default::default(),
                join: Default::default(),
                id,
                pos,
                facing,
                variant: Some(v.id),
                asset: None,
                width: v.width,
                height: v.height,
                check_interval: 0,
                ticks: 0,
            };
            self.bind_saved_entity_attachments(lp, id, &mut painting.attachment_lifetime);
            lp.common.lv.entities.paintings.push(painting);
        } else {
            lp.common
                .lv
                .persist
                .unknown
                .entry(key)
                .or_default()
                .push(tag);
        }
    }

    /// `Entity.load`: adopt the bounded TAG_LIST_CODEC input as a set.
    /// Keep that adopted Mob state in the retained compound for commands and saves.
    pub(in crate::game::server_side) fn normalize_loaded_mob_tags(tag: &mut Tag) {
        let Tag::Compound(raw) = tag else {
            return;
        };
        let Some(Tag::List(mut tags)) = raw.remove(&"Tags".into()) else {
            return;
        };
        tags.retain(|tag| matches!(tag, Tag::String(_)));
        tags.truncate(1024);
        let mut seen = HashSet::new();
        tags.retain(|tag| seen.insert(tag.clone()));
        if !tags.is_empty() {
            raw.insert("Tags".into(), Tag::List(tags));
        }
    }

    /// A saved mob and, under `Passengers`, the mobs riding it.
    pub fn load_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut tag: Tag,
        mount: Option<u32>,
    ) -> Option<u32> {
        if !self.retain_feature_eligible_entity_tree(&mut tag) {
            return None;
        }
        self.load_mob_transferred(lp, tag, mount, None)
    }

    /// A passenger that uses the canonical mob NBT loader.
    pub(in crate::game::server_side) fn loads_as_mob_passenger(&self, passenger: &Tag) -> bool {
        entity_nbt::kind(passenger).is_some_and(|k| self.common.res.mob_types().contains_key(&k))
    }

    fn loads_as_passenger(&self, kind: &str) -> bool {
        self.common.res.mob_types().contains_key(kind)
            || super::general::general_type_catalog().slot(kind).is_some()
            || kind == "minecraft:lightning_bolt"
    }

    /// Install each supported passenger in list order. Raw records for an unavailable
    /// general type stay with the vehicle rather than becoming independent entities.
    fn load_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
        riders: Vec<Tag>,
    ) {
        let mut unknown = Vec::new();
        for rider in riders {
            if self.loads_as_mob_passenger(&rider) {
                if let Some(id) = self.load_mob_transferred(lp, rider, Some(vehicle), None)
                    && let Some(mob) = self.mob_object_mut(lp, vehicle)
                {
                    mob.extra.rider.get_or_insert(id);
                }
            } else if entity_nbt::kind(&rider).as_deref() == Some("minecraft:lightning_bolt") {
                let _ = self.load_bolt(lp, rider, Some(vehicle), false);
            } else if self
                .load_general_passenger(lp, &rider, Some(vehicle), None)
                .is_err()
                && let Some(kind) = entity_nbt::kind(&rider)
                && entity_nbt::position(&rider)
                    .is_some_and(|at| self.general_quarantine_admits(lp, &rider, &kind, at))
            {
                unknown.push(rider);
            }
        }
        if !unknown.is_empty()
            && let Some(raw) = lp.common.lv.persist.raw.get_mut(&vehicle)
        {
            add_passengers(raw, unknown);
        }
    }
    /// The UUIDs `spawn_entity_from_nbt` would add for `tag`, in
    /// `Entity.getSelfAndPassengers` order: the root's, then those of the
    /// riders its loader takes, read as the loaders read them (a malformed
    /// UUID is none). Passengers the loaders keep unloaded or that cannot
    /// attach to a non-serializable vehicle have none here.
    pub(in crate::game::server_side) fn summon_tree_uuids(&self, tag: &Tag) -> Vec<[i32; 4]> {
        let mut uuids: Vec<[i32; 4]> = entity_nbt::entity_uuid(tag).into_iter().collect();
        let kind = entity_nbt::kind(tag).unwrap_or_default();
        let takes_riders = ((!UNLISTED_KINDS.contains(&kind.as_str())
            && self.listed_kind_takes_riders(&kind))
            || kind == "minecraft:armor_stand"
            || super::general::general_type_catalog().slot(&kind).is_some()
            || (!UNLISTED_KINDS.contains(&kind.as_str())
                && !self.listed_kind_takes_riders(&kind)
                && Self::other_takes_passengers(&kind)))
            && sunrise_gameplay_common::game::seats_common::could_accept_passenger(&kind)
            && super::seats::saves_with_chunk(&kind);
        if takes_riders {
            self.rider_uuids(tag, &mut uuids);
        }
        uuids
    }
    fn rider_uuids(&self, tag: &Tag, uuids: &mut Vec<[i32; 4]>) {
        if let Some(Tag::List(list)) = tag.get("Passengers") {
            for p in list
                .iter()
                .filter(|p| entity_nbt::kind(p).is_some_and(|kind| self.loads_as_passenger(&kind)))
            {
                uuids.extend(entity_nbt::entity_uuid(p));
                let p_kind = entity_nbt::kind(p).unwrap_or_default();
                if sunrise_gameplay_common::game::seats_common::could_accept_passenger(&p_kind)
                    && super::seats::saves_with_chunk(&p_kind)
                {
                    self.rider_uuids(p, uuids);
                }
            }
        }
    }

    pub(in crate::game::server_side) fn put_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: &mut Tag,
        id: u32,
    ) {
        self.put_passengers_for(lp, tag, id, false);
    }

    /// The passengers of `id` under `tag`'s `Passengers`, whole subtrees of either family. Tags are
    /// built top-down and attached bottom-up, so no chain of passengers recurses (vanilla bounds a
    /// saved tree only by the NBT nesting limit, which the region writer applies).
    pub(in crate::game::server_side) fn put_passengers_for(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: &mut Tag,
        id: u32,
        transferring: bool,
    ) {
        let lp = std::cell::RefCell::new(lp);
        entity_nbt::write_passenger_tree(
            self,
            tag,
            id,
            |game, vehicle| game.vehicle_passenger_ids(&lp.borrow(), vehicle),
            |game, rider| {
                let mut lp = lp.borrow_mut();
                let lp = &mut **lp;
                if let Some(object) = game.mob_object_slot(lp, rider) {
                    Some(game.mob_object_nbt(lp, object))
                } else {
                    game.general_own_nbt(lp, rider, transferring)
                }
            },
        );
    }

    #[cfg(not(feature = "test-support"))]
    pub(in crate::game::server_side) fn vehicle_passenger_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<u32> {
        self.non_player_passenger_ids(lp, vehicle)
    }

    #[cfg(feature = "test-support")]
    pub fn vehicle_passenger_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<u32> {
        self.non_player_passenger_ids(lp, vehicle)
    }

    /// Non-player passengers in `getPassengers` order, shared by NBT and transfer state.
    fn non_player_passenger_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<u32> {
        self.seated_passengers(lp, vehicle)
            .into_iter()
            .filter_map(|(_, id, player)| (!player).then_some(id))
            .collect()
    }

    pub(in crate::game::server_side) fn vehicle_tree_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        root: u32,
    ) -> Vec<u32> {
        let mounts: Vec<_> = self
            .mob_objects(lp)
            .filter(|m| !m.removed)
            .map(|m| (m.core.id, m.extra.mount))
            .chain(
                lp.common
                    .lv
                    .entities
                    .general
                    .rows
                    .iter()
                    .map(|r| (r.core.id, r.mount)),
            )
            .collect();
        vehicle_tree(root, &mounts)
    }

    /// Read an unsimulated entity without assigning it a new identity; an eye
    /// of ender's `Item` is normalised in `tag`, which is what it saves.
    pub fn other_from_nbt(
        &self,
        tag: &mut Tag,
        id: u32,
        kind: &str,
    ) -> Option<sunrise_gameplay_common::game::commands_common::OtherEntity> {
        let mut position = entity_nbt::position(tag)?;
        let display = self.read_display_nbt(kind, tag).map(Arc::new);
        let knot_check = (kind == "minecraft:leash_knot").then_some(0);
        if knot_check.is_some() {
            // BlockAttachedEntity.setPos -> LeashFenceKnotEntity.recalculateBoundingBox.
            let block = BlockPos::containing(position);
            position = sunrise_sim::mobs::leash::knot_state([block.x, block.y, block.z]).position;
        }
        let interaction = is_interaction(kind).then(|| InteractionState::from_tag(tag));
        let rotation = entity_nbt::rotation(tag);
        Some(
            sunrise_gameplay_common::game::commands_common::OtherEntity {
                size_answer: None,
                attachment_lifetime: Default::default(),
                join: Default::default(),
                id,
                kind: kind.to_owned(),
                position,
                yaw: rotation[0],
                pitch: rotation[1],
                display,
                interaction,
                knot_check,
                eye: (kind == "minecraft:eye_of_ender").then(|| SummonedEye::load(tag)),
            },
        )
    }

    /// An entity of a type Sunrise does not simulate, kept as its compound.
    pub fn load_other(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: Tag,
        kind: &str,
    ) -> Option<u32> {
        self.load_other_transferred(lp, tag, kind, None)
    }
    pub fn load_other_transferred(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut tag: Tag,
        kind: &str,
        transferred: Option<super::entity_initialization::TransferredEntityState>,
    ) -> Option<u32> {
        // A missing mod's record is opaque, not a vanilla fallback entity to normalize.
        let quarantined = super::general::quarantined_kind(kind).then(|| tag.clone());
        strip_finalize(&mut tag);
        let id = candidate_entity_id(self.server.next_entity);
        let other = self.other_from_nbt(&mut tag, id, kind)?;
        if let Some(display) = &other.display {
            display::strip_display_nbt(display, &mut tag);
        }
        let riders = if quarantined.is_none() && Self::other_takes_passengers(kind) {
            self.take_passengers(lp, &mut tag)
        } else {
            Vec::new()
        };
        commit_decoded_entity_id(&mut self.server.next_entity, id);
        let uuid = with_constructor_uuid(entity_nbt::uuid(&tag));
        if let Some(state) = transferred {
            self.adopt_transferred_entity_state(lp, id, state);
        }
        self.remember(lp, id, uuid, tag);
        if let Some(original) = quarantined {
            lp.common.lv.persist.raw.insert(id, original);
        }
        lp.lv.others.0.push(other);
        self.load_passengers(lp, id, riders);
        Some(id)
    }

    /// A kept entity carries passengers in its save when it accepts and saves (quarantined records stay raw).
    pub(in crate::game::server_side) fn other_takes_passengers(kind: &str) -> bool {
        sunrise_gameplay_common::game::seats_common::could_accept_passenger(kind)
            && super::seats::saves_with_chunk(kind)
            && !super::general::quarantined_kind(kind)
    }

    /// The compound of an entity Sunrise does not simulate, with its current
    /// position, rotation and UUID.
    pub fn other_to_nbt(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        o: &sunrise_gameplay_common::game::commands_common::OtherEntity,
        uuid: [i32; 4],
    ) -> Tag {
        self.other_tag(lp, o, uuid, true)
    }

    pub(in crate::game::server_side) fn other_tag(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        o: &sunrise_gameplay_common::game::commands_common::OtherEntity,
        uuid: [i32; 4],
        include_id: bool,
    ) -> Tag {
        let mut tag = lp
            .common
            .lv
            .persist
            .raw
            .get(&o.id)
            .cloned()
            .unwrap_or_else(|| Tag::Compound(Default::default()));
        let marker = matches!(o.kind.as_str(), "minecraft:marker" | "marker");
        if marker || o.interaction.is_some() {
            if !marker {
                write_static_entity_fields(&mut tag);
            }
            let base = entity_nbt::Base {
                id: &o.kind,
                uuid,
                position: o.position,
                motion: entity_nbt::motion(&tag),
                rotation: [o.yaw, o.pitch],
                on_ground: entity_nbt::flag(&tag, "OnGround"),
                fall_distance: sunrise_sim::save::float(tag.get("fall_distance")).unwrap_or(0.0),
            };
            let mut out = entity_nbt::EntityTagWriter::from_saved(tag);
            base.write(&mut out, include_id);
            // Marker.addAdditionalSaveData is empty.
            if let Some(state) = &o.interaction {
                state.write(&mut out);
            }
            return out.finish();
        }
        if let Tag::Compound(c) = &mut tag {
            if include_id {
                c.insert("id".into(), Tag::String(o.kind.as_str().into()));
            } else {
                c.remove(&"id".into());
            }
            c.insert(
                "Pos".into(),
                sunrise_sim::save::doubles(&[o.position.x, o.position.y, o.position.z]),
            );
            c.insert(
                "Rotation".into(),
                sunrise_sim::save::floats(&[o.yaw, o.pitch]),
            );
            c.insert("UUID".into(), Tag::IntArray(uuid.to_vec()));
        }
        if o.display.is_some() || is_interaction(&o.kind) {
            write_static_entity_fields(&mut tag);
        }
        if let Some(display) = &o.display {
            display.write_nbt(&mut tag, self.common.pack.assets.registry, self.items());
        }
        if let Some(eye) = o.eye
            && let Tag::Compound(c) = &mut tag
        {
            // Entity.saveWithoutId: the live motion and the fire ticks.
            let m = eye.motion;
            c.insert(
                "Motion".into(),
                sunrise_sim::save::doubles(&[m.x, m.y, m.z]),
            );
            c.insert("Fire".into(), Tag::Short(eye.fire_ticks as i16));
        }
        // LeashFenceKnotEntity and EyeOfEnder still use the common fields
        // of Entity.saveWithoutId, which their own saves leave out.
        if o.eye.is_some() || o.kind == "minecraft:leash_knot" {
            entity_nbt::fill_common_defaults(&mut tag);
        }
        with_raw(tag, None) // Entity.saveWithoutId's flags, as booleans.
    }
    /// A known, non-player vehicle's position for choosing the passenger tree's chunk.
    fn saved_vehicle_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<Vec3> {
        self.common
            .mob_object(&lp.common, id)
            .map(|m| m.core.position)
            .or_else(|| self.boat_object(lp, id).map(|b| b.core.position))
            .or_else(|| self.cart_object(lp, id).map(|c| c.core.position))
            .or_else(|| self.seat(lp, id).map(|seat| seat.position))
    }

    /// `Entity.getVehicle` for the entities whose tree a player can save.
    fn vehicle_of(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> Option<u32> {
        let vehicle = self.vehicle_of_any(lp, id)?;
        self.saved_vehicle_position(lp, vehicle).map(|_| vehicle)
    }
    fn riding_root(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> Option<u32> {
        let mut root = id;
        for _ in 0..=self.riding_link_limit(lp) {
            match self.vehicle_of(lp, root) {
                Some(parent) => root = parent,
                None => return Some(root),
            }
        }
        None
    }

    pub(in crate::game) fn write_entity_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: &mut Tag,
        id: u32,
    ) {
        let encode_context = self.attachment_codec_context(lp);
        write_attachments(
            tag,
            id,
            &self.common.entity_attachments,
            encode_context.as_ref(),
        );
    }

    /// The root vehicle `root` with its passengers (`Entity.save`).
    pub fn vehicle_tree_nbt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
    ) -> Option<Tag> {
        self.vehicle_tree_nbt_for(lp, root, false)
    }

    pub(in crate::game::server_side) fn vehicle_tree_nbt_for(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
        transferring: bool,
    ) -> Option<Tag> {
        if let Some(object) = self.mob_object_slot(lp, root) {
            return Some(self.mob_object_tree_nbt(lp, object, transferring));
        }
        if lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .any(|b| b.core.id == root)
            && self.resident_source_target_visible(
                lp,
                lp.common.lv.dim().key(),
                sunrise_gameplay_common::game::commands_common::Target::Boat(root),
            )
        {
            let uuid = self.uuid_for(lp, root);
            let b = self.boat_object(lp, root)?;
            let mut tag = b.to_nbt(
                uuid,
                lp.common.lv.persist.raw.get(&root),
                self.common.res.items(),
            );
            self.put_passengers_for(lp, &mut tag, root, transferring);
            self.write_entity_attachments(lp, &mut tag, root);
            return Some(tag);
        }
        if self.common.general_row(&lp.common, root).is_some() {
            return self.general_tree_nbt(lp, root, transferring);
        }
        let uuid = self.uuid_for(lp, root);
        let mut tag = if lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .any(|c| c.core.id == root)
            && self.resident_source_target_visible(
                lp,
                lp.common.lv.dim().key(),
                sunrise_gameplay_common::game::commands_common::Target::Cart(root),
            ) {
            self.cart_object(lp, root)?.to_nbt(
                uuid,
                lp.common.lv.persist.raw.get(&root),
                self.common.res.items(),
            )
        } else if let Some(stand) = lp
            .common
            .lv
            .entities
            .armor_stands
            .iter()
            .find(|a| a.core.id == root)
        {
            let mut tag = entity_nbt::armor_stand_to_nbt(
                stand,
                uuid,
                lp.common.lv.persist.raw.get(&root),
                self.common.res.items(),
            );
            self.save_portal_cooldown(lp, root, &mut tag);
            tag
        } else {
            let other = lp
                .lv
                .others
                .0
                .iter()
                .find(|o| o.id == root && Self::other_takes_passengers(&o.kind))?;
            self.other_to_nbt(lp, other, uuid)
        };
        self.put_passengers_for(lp, &mut tag, root, transferring);
        self.write_entity_attachments(lp, &mut tag, root);
        Some(tag)
    }
    /// `ServerPlayer.saveParentVehicle`: a player riding `vehicle` saves
    /// RootVehicle {Attach: that mount's UUID, Entity: the root vehicle with
    /// its passengers}, only while it is the root's one player passenger
    /// (`Entity.hasExactlyOnePlayerPassenger`); `others` are the vehicles the
    /// other players in the level ride. With the root and the mount's UUID.
    pub(in crate::game::server_side) fn parent_vehicle_tag(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: Option<u32>,
        others: &[u32],
    ) -> Option<(Tag, u32, [i32; 4])> {
        let vehicle = vehicle?;
        let root = parent_vehicle_root(vehicle, others, |id| self.vehicle_of(lp, id))?;
        if lp.common.lv.persist.transient.contains(&root) {
            return None;
        }
        let entity = self.vehicle_tree_nbt(lp, root)?;
        let attach = self.uuid_for(lp, vehicle);
        Some((root_vehicle_tag(attach, entity), root, attach))
    }

    /// On logout the sole player's tree leaves even if its root opts out of saving.
    pub fn snapshot_parent_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
        others: &[u32],
        remove: bool,
    ) -> Option<(Tag, [i32; 4])> {
        let saved = self.parent_vehicle_tag(lp, Some(vehicle), others);
        if remove {
            let root = saved.as_ref().map(|(_, root, _)| *root).or_else(|| {
                if lp.common.lv.persist.transient.is_empty() {
                    return None;
                }
                parent_vehicle_root(vehicle, others, |id| self.vehicle_of(lp, id))
                    .filter(|root| lp.common.lv.persist.transient.contains(root))
            });
            if let Some(root) = root {
                self.remove_vehicle_tree(lp, root);
            }
        }
        saved.map(|(tag, _, attach)| (tag, attach))
    }
    /// `PlayerList.remove`: the root vehicle and its passengers leave the
    /// world with the player (`setRemoved(UNLOADED_WITH_PLAYER)`).
    pub fn remove_vehicle_tree(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        root: u32,
    ) {
        let gone = self.vehicle_tree_ids(lp, root);
        #[cfg(feature = "state-digest")]
        crate::game::state_transcript::record_vehicle_tree_departures(
            self,
            lp,
            &gone,
            Some("unloaded_with_player"),
        );
        self.remove_vehicle_rows(lp, &gone);
        for id in gone {
            self.forget_entity(lp, id);
        }
    }

    #[inline(always)]
    pub(in crate::game::server_side) fn extract_vehicle_rows_for_reconstruction(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        ids: Vec<u32>,
    ) {
        self.remove_vehicle_rows(lp, &ids);
        for id in ids {
            self.detach_entity(lp, id);
        }
    }

    /// Drop objects after the caller captured the tree, before forgetting or transferring its state.
    pub(in crate::game::server_side) fn remove_vehicle_rows(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        gone: &[u32],
    ) {
        use crate::game::natural_spawning::NaturalAdmission;
        if let Some(NaturalAdmission::Placed { level, id, join }) = &self.server.natural_admission
            && *level == lp.common.lv.dim()
            && gone.contains(id)
            && let Some(index) = lp.common.lv.entities.mobs.locate(*join)
        {
            self.detach_natural_candidate(lp, *id, index);
        }
        lp.common
            .lv
            .entities
            .mobs
            .retain(|m| !gone.contains(&m.core.id));
        lp.common
            .lv
            .persist
            .retain_off_level_payloads(|id, _| !gone.contains(id));
        for &id in gone {
            self.common.release_vehicle_container(&mut lp.common, id);
        }
        lp.common
            .lv
            .entities
            .boats
            .retain(|b| !gone.contains(&b.core.id));
        lp.common
            .lv
            .entities
            .carts
            .retain(|c| !gone.contains(&c.core.id));
        lp.common
            .lv
            .entities
            .armor_stands
            .retain(|a| !gone.contains(&a.core.id));
        lp.lv.others.0.retain(|o| !gone.contains(&o.id));
        lp.common
            .lv
            .entities
            .general
            .rows
            .retain(|r| !gone.contains(&r.core.id));
    }
    /// The vehicle with this UUID, among the ones in the world.
    pub fn vehicle_by_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
    ) -> Option<u32> {
        lp.common.lv.persist.uuids.iter().find_map(|(&id, &found)| {
            (found == uuid
                && (lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .any(|mob| mob.core.id == id && !mob.removed)
                    || (lp
                        .common
                        .lv
                        .entities
                        .boats
                        .iter()
                        .any(|boat| boat.core.id == id)
                        && self.resident_source_target_visible(
                            lp,
                            lp.common.lv.dim().key(),
                            sunrise_gameplay_common::game::commands_common::Target::Boat(id),
                        ))
                    || (lp
                        .common
                        .lv
                        .entities
                        .carts
                        .iter()
                        .any(|cart| cart.core.id == id)
                        && self.resident_source_target_visible(
                            lp,
                            lp.common.lv.dim().key(),
                            sunrise_gameplay_common::game::commands_common::Target::Cart(id),
                        ))
                    || self.seat(lp, id).is_some()))
            .then_some(id)
        })
    }
    /// A vehicle already in the world that was restored from the player's file
    /// during this load (not any entity whose UUID is remembered).
    pub fn restored_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
    ) -> Option<u32> {
        if !lp.common.lv.persist.restored.contains(&uuid) {
            return None;
        }
        self.vehicle_by_uuid(lp, uuid)
    }
    /// Vanilla stores the root entity in the player's file, outside chunk entities.
    /// Keep the raw wrapper until attachment succeeds, including unsupported trees.
    pub fn restore_saved_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
        raw: Option<&Tag>,
    ) -> Option<u32> {
        if let Some(id) = self.vehicle_by_uuid(lp, uuid) {
            return Some(id);
        }
        let tag = raw?.get("RootVehicle")?.get("Entity")?.clone();
        let root_uuid = entity_nbt::uuid(&tag)?;
        let kind = entity_nbt::kind(&tag)?;
        if !self.common.res.mob_types().contains_key(&kind)
            && sunrise_gameplay_common::game::boats_common::any_boat_wood(&kind).is_none()
            && super::minecarts::CartKind::from_id(&kind).is_none()
            && super::general::general_type_catalog().slot(&kind).is_none()
            && kind != "minecraft:armor_stand"
            && !(Self::other_takes_passengers(&kind) && self.entity_type_exists(&kind))
        {
            return None;
        }
        if self.vehicle_by_uuid(lp, root_uuid).is_none() {
            let at = entity_nbt::position(&tag)?;
            let key = (
                (at.x.floor() as i32).div_euclid(16),
                (at.z.floor() as i32).div_euclid(16),
            );
            lp.common.lv.persist.restored.insert(root_uuid);
            lp.common.lv.world.queue_entity_nbt(key, vec![tag]);
            self.spawn_loaded_entities(lp);
        }
        lp.common.lv.persist.restored.insert(uuid);
        self.vehicle_by_uuid(lp, uuid)
    }
    /// `ServerPlayer.loadAndSpawnParentVehicle`: the ride the player's file
    /// names, once the vehicle is in the world.
    pub(in crate::game::server_side) fn restore_root_vehicle(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if self.server.serving.is_some()
            || self.common.options.dedicated.is_some()
            || lp.common.pl.riding.is_some()
            || lp.common.pl.player.is_none()
        {
            return;
        }
        let Some(uuid) = self.server.pending_vehicle else {
            return;
        };
        let raw = lp.pl.data.persistent.clone();
        let Some(id) = self.restore_saved_vehicle(lp, uuid, raw.as_ref()) else {
            return;
        };
        if let Some(Tag::Compound(p)) = &mut lp.pl.data.persistent {
            p.remove(&"RootVehicle".into());
        }
        self.server.pending_vehicle = None;
        lp.common.pl.riding = Some(id);
        // `PlayerList.placeNewPlayer` boards the saved vehicle through `startRiding`, so `addPassenger` places it.
        self.seat_player(lp, id);
    }
    /// A mob's entity tag with the mobs riding it under `Passengers`.
    pub fn mob_tree_nbt(&mut self, lp: &mut crate::game::server_side::ServerTurn, i: usize) -> Tag {
        self.mob_object_tree_nbt(lp, MobObject::Resident(i), false)
    }

    pub(in crate::game::server_side) fn mob_tree_tag_without_id(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) -> Tag {
        let id = lp.common.lv.entities.mobs[i].core.id;
        let mut tag = self.mob_object_tag(lp, MobObject::Resident(i), false);
        self.put_passengers(lp, &mut tag, id);
        tag
    }
    /// A hive stores just its entering bee, not its riding tree.
    pub(in crate::game::server_side) fn mob_own_nbt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
    ) -> Tag {
        self.mob_object_nbt(lp, MobObject::Resident(i))
    }
    /// Forget the records of an entity that left the world.
    pub fn forget_entity(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        forget_entity_in_level(&mut lp.common.lv, id);
        self.server.last_hurt_by_player.remove(&id);
        self.common
            .forget_entity_initialization(&mut lp.common, mod_api::Holder::Entity(id));
        self.common.entity_attachments.remove(&id);
        self.common.entity_attachments.remove_collider(id);
    }
    /// What a discarded entity leaves in the game's own tables, once its level's are forgotten.
    pub(in crate::game) fn forget_entity_globals(&mut self, id: u32) {
        self.server.last_hurt_by_player.remove(&id);
        self.common
            .entity_initialization
            .initialized
            .remove(&mod_api::Holder::Entity(id));
        self.common.entity_attachments.remove(&id);
        self.common.entity_attachments.remove_collider(id);
    }
    /// Detach a travelling entity without discarding its in-memory attachments.
    pub fn detach_entity(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        lp.common.lv.persist.score_destroyed.remove(&id);
        lp.common.lv.persist.uuids.remove(&id);
        lp.common.lv.persist.raw.remove(&id);
        lp.common.lv.persist.piston_movement.remove(&id);
    }
    /// The compound a crystal or the dragon was loaded with, found again by type
    /// and position.
    pub(in crate::game::server_side) fn persist_anon<'a>(
        &self,
        lp: &'a crate::game::server_side::ServerTurn,
        kind: &str,
        p: Vec3,
    ) -> Option<&'a Tag> {
        lp.common
            .lv
            .persist
            .anon
            .get(&anon_key(kind, p))
            .map(|(_, raw)| raw)
    }
    /// `Entity.applyEffectsFromBlocks` on a fire-immune entity that is not
    /// burning (`EndCrystal.tick`): the loaded `Fire` is reset to
    /// `-getFireImmuneTicks()`, which is 0.
    pub fn clear_crystal_fire(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        for crystal in &mut lp.common.lv.entities.crystals {
            crystal.fire = 0;
        }
    }

    pub fn crystal_nbt(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        crystal: &sunrise_gameplay_common::game::dragon_common::Crystal,
    ) -> Tag {
        let uuid = saved_uuid(&lp.common.lv.persist, crystal.id);
        let raw = lp
            .common
            .lv
            .persist
            .raw
            .get(&crystal.id)
            .or_else(|| self.persist_anon(lp, "minecraft:end_crystal", crystal.position));
        crystal.to_nbt(uuid, raw)
    }

    /// An entity Sunrise keeps no compound for (orbs, projectiles, the
    /// crystals and the dragon) still keeps its `Tags`, by entity id, so
    /// `@e[tag=]`, `/tag` and `/data get` see them, and the `Item` a
    /// fireball or a thrown item projectile was loaded with.
    pub(in crate::game) fn remember_tags(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        tag: &Tag,
    ) {
        let mut map = sunrise_core::nbt::Compound::new();
        if let Some(tags @ Tag::List(_)) = tag.get("Tags") {
            map.insert("Tags".into(), tags.clone());
        }
        if let Some(item @ Tag::Compound(_)) = tag.get("Item") {
            map.insert("Item".into(), item.clone());
        }
        // Entity.saveWithoutId's optional fields Sunrise models nowhere for
        // these entities, kept as loaded (written only when set).
        for key in [
            "Silent",
            "Glowing",
            "HasVisualFire",
            "Invulnerable",
            "CustomName",
            "CustomNameVisible",
        ] {
            if let Some(v) = tag.get(key)
                && (key != "CustomName" || entity_nbt::valid_custom_name_tag(v))
            {
                map.insert(key.into(), v.clone());
            }
        }
        if !map.is_empty() {
            lp.common.lv.persist.raw.insert(id, Tag::Compound(map));
        }
    }
    /// `Entity.isSilent`: mobs model it directly; other entities retain it
    /// in their saved fields, including command changes to `Silent`.
    pub(in crate::game) fn entity_silent(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        lp.common
            .lv
            .entities
            .mobs
            .iter()
            .find(|m| m.core.id == id)
            .map_or_else(
                || {
                    lp.common
                        .lv
                        .persist
                        .raw
                        .get(&id)
                        .is_some_and(|tag| sunrise_sim::entity_nbt::flag(tag, "Silent"))
                },
                |m| m.silent,
            )
    }
    /// The `Tags` of the projectile `add_projectile` just pushed.
    fn remember_last_projectile_tags(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: &Tag,
    ) {
        if let Some(id) = lp.common.lv.entities.projectiles.last().map(|p| p.core.id) {
            self.remember_tags(lp, id, tag);
        }
    }
    pub(in crate::game::server_side) fn remember(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: Option<[i32; 4]>,
        mut tag: Tag,
    ) {
        self.restore_portal_cooldown(lp, id, &tag);
        self.remember_uuid(lp, id, uuid, &tag);
        // `Team` is read, never written: the team keeps its members itself.
        if let Tag::Compound(c) = &mut tag {
            c.remove(&"Team".into());
        }
        entity_nbt::sanitize_custom_name(&mut tag);
        lp.common.lv.persist.raw.insert(id, tag);
    }
    #[inline(always)]
    fn remember_loaded_entity_before_bound_install(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: Option<[i32; 4]>,
        tag: Tag,
        lifetime: &mut sunrise_mod_runtime::attachments::AttachmentLifetime,
    ) {
        self.remember(lp, id, uuid, tag);
        self.bind_saved_entity_attachments(lp, id, lifetime);
    }

    /// The UUID entity `id` was loaded with, and the attachments `tag` saved under it.
    pub fn remember_uuid(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: Option<[i32; 4]>,
        tag: &Tag,
    ) {
        if let Some(u) = uuid {
            lp.common.lv.persist.uuids.insert(id, u);
        }
        // `EntityType.create` then `Entity.load`: the constructing listeners set their
        // values first and the saved attachments are read over them. An entity whose map
        // is already live (told before) keeps it, as before.
        let live = self.common.entity_attachments.contains_key(&id);
        if let Some(kind) = text(tag.get("id")) {
            self.initialize_entity(lp, mod_api::Holder::Entity(id), &kind);
        }
        read_attachments(tag, id, &mut self.common.entity_attachments, live);
        self.load_saved_collider(lp, id, tag);
        self.join_saved_team(lp, id, tag);
    }
    pub(in crate::game::server_side) fn join_saved_team(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        tag: &Tag,
    ) {
        if tag.get("Team").is_some() {
            let name = uuid_text(self.uuid_for(lp, id));
            join_saved_team(&mut self.common.score.board, &name, tag);
        }
    }
    /// The entity a UUID read back from a save names, while it is in the level:
    /// the player, or a mob loaded or saved with that UUID. `None` for nothing
    /// loaded (an entity that is not here, or one `Who` cannot carry) - never
    /// some other entity as a stand-in.
    pub fn who_by_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
    ) -> Option<Who> {
        let player = if lp.common.pl.player.is_some() {
            self.common.level.player_uuid
        } else {
            None
        };
        entity_nbt::who_by_uuid(
            &lp.common.lv.persist.uuids,
            &lp.common.lv.entities.mobs,
            player,
            uuid,
        )
    }
    /// The mob that was loaded or saved with a UUID.
    pub fn mob_by_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
    ) -> Option<u32> {
        match self.who_by_uuid(lp, uuid) {
            Some(Who::Mob(id)) => Some(id),
            _ => None,
        }
    }
    /// A mob's UUID, made up for new ones.
    pub fn mob_uuid(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) -> [i32; 4] {
        self.uuid_for(lp, id)
    }
    pub fn uuid_for(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) -> [i32; 4] {
        if let Some(uuid) = self.known_resident_entity_uuid_at(lp, lp.common.lv.dim().key(), id) {
            return uuid;
        }
        lp.common
            .lv
            .persist
            .uuids
            .get_or_insert_with(id, random_uuid)
    }

    pub(in crate::game) fn entity_set_persistent(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: mod_api::EntityRef,
        persistent: bool,
    ) -> std::result::Result<bool, mod_api::LevelWriteError> {
        use sunrise_gameplay_common::game::commands_common::Target;
        let id = entity.id();
        match self.native_entity_target(lp, entity) {
            None | Some(Target::Player | Target::Guest(_) | Target::DragonPart(_)) => {
                return Ok(false);
            }
            Some(Target::Spawner(_)) => {
                // A freshly spawned ominous spawner already carries its save UUID.
                let Some(spawner) = lp
                    .common
                    .lv
                    .entities
                    .ominous_spawners
                    .iter()
                    .find(|row| row.id == id)
                else {
                    return Ok(false);
                };
                lp.common
                    .lv
                    .persist
                    .uuids
                    .get_or_insert_with(id, || spawner.uuid);
            }
            Some(_) => {
                self.uuid_for(lp, id);
            }
        }
        if persistent {
            lp.common.lv.persist.transient.remove(&id);
        } else {
            lp.common.lv.persist.transient.insert(id);
        }
        Ok(true)
    }

    /// `BlockState.CODEC`: a block name or `{id, properties}` (or legacy `{Name, Properties}`).
    pub fn state_from_nbt(&self, tag: &Tag) -> Option<BlockStateId> {
        entity_nbt::state_from_nbt(self.common.pack.assets.registry, tag)
    }
    /// `PersistentEntitySectionManager.storeChunkSections`: save each column by section and then by entry order.
    pub fn entity_chunks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        keys: &HashSet<(i32, i32)>,
        remove: bool,
    ) -> Vec<((i32, i32), Vec<Tag>)> {
        let purpose = if remove {
            EntitySnapshot::Unload
        } else {
            EntitySnapshot::Save
        };
        self.snapshot_entity_chunks(lp, keys, purpose).0
    }

    /// The entity NBT in `keys`, plus any unknown entities kept for them.
    /// No snapshot holds a player vehicle: a mob seated on a player gets off first.
    pub fn snapshot_entity_chunks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        keys: &HashSet<ChunkKey>,
        purpose: EntitySnapshot,
    ) -> (Vec<(ChunkKey, Vec<Tag>)>, HashSet<ChunkKey>) {
        use sunrise_sim::join_seq::{JoinSeq, Joined};
        self.eject_player_riders(lp, None);
        let structure = matches!(purpose, EntitySnapshot::Structure);
        // Each root with its id and join number, ordered once all are in.
        let mut roots: HashMap<ChunkKey, Vec<(u32, JoinSeq, Tag)>> = HashMap::new();
        // Every kind in `entity_lists!` saves itself (`Entity::save_nbt`).
        self.save_every_entity(lp, keys, &mut roots, structure);
        let encode_context = self.attachment_codec_context(lp);
        // Owned, since saving a passenger tree borrows `self` mutably.
        let transient = lp.common.lv.persist.transient.clone();
        let include =
            |id, at| keys.contains(&chunk_of(at)) && (structure || !transient.contains(&id));
        if let Some(d) = lp.common.lv.entities.dragon.as_ref()
            && include(d.id, d.position)
        {
            let raw = anon_raw(&lp.common.lv.persist, "minecraft:ender_dragon", d.position);
            let uuid = saved_uuid(&lp.common.lv.persist, d.id);
            // The fields kept with it (`remember_tags`: Silent, Tags, a
            // name...) once it has flown from where it was loaded.
            let mut tag = with_raw(
                d.to_nbt(uuid, raw.as_ref(), self.common.res.items()),
                lp.common.lv.persist.raw.get(&d.id),
            );
            let key = chunk_of(d.position);
            write_attachments(
                &mut tag,
                d.id,
                &self.common.entity_attachments,
                encode_context.as_ref(),
            );
            roots
                .entry(key)
                .or_default()
                .push((d.id, d.join_seq(), tag));
        }
        for c in &lp.common.lv.entities.crystals {
            if include(c.id, c.position) {
                let mut tag = self.crystal_nbt(lp, c);
                let key = chunk_of(c.position);
                write_attachments(
                    &mut tag,
                    c.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((c.id, c.join_seq(), tag));
            }
        }
        for s in &lp.common.lv.entities.ominous_spawners {
            let at = Vec3::new(s.position[0], s.position[1], s.position[2]);
            if include(s.id, at) {
                let mut tag = entity_nbt::ominous_item_spawner_to_nbt(
                    &s.item,
                    at,
                    s.spawn_item_after,
                    s.fire_ticks,
                    lp.common
                        .lv
                        .persist
                        .uuids
                        .get(&s.id)
                        .copied()
                        .unwrap_or(s.uuid),
                    s.raw.as_deref(),
                    self.common.res.items(),
                );
                let key = chunk_of(at);
                write_attachments(
                    &mut tag,
                    s.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((s.id, s.join_seq(), tag));
            }
        }
        for f in &lp.common.lv.entities.item_frames {
            let (lo, hi) = f.bounds();
            let at = Vec3::new(
                (lo[0] + hi[0]) / 2.0,
                (lo[1] + hi[1]) / 2.0,
                (lo[2] + hi[2]) / 2.0,
            );
            if include(f.id, at) {
                let uuid = lp
                    .common
                    .lv
                    .persist
                    .uuids
                    .get(&f.id)
                    .copied()
                    .unwrap_or_else(random_uuid);
                let mut tag = entity_nbt::item_frame_to_nbt(
                    f,
                    uuid,
                    lp.common.lv.persist.raw.get(&f.id),
                    self.common.res.items(),
                );
                let key = chunk_of(at);
                write_attachments(
                    &mut tag,
                    f.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((f.id, f.join_seq(), tag));
            }
        }
        for c in &lp.common.lv.entities.cushions {
            if include(c.id, c.position) {
                let uuid = lp
                    .common
                    .lv
                    .persist
                    .uuids
                    .get(&c.id)
                    .copied()
                    .unwrap_or_else(random_uuid);
                let mut tag =
                    entity_nbt::cushion_to_nbt(c, uuid, lp.common.lv.persist.raw.get(&c.id));
                let key = chunk_of(c.position);
                write_attachments(
                    &mut tag,
                    c.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((c.id, c.join_seq(), tag));
            }
        }
        for p in &lp.common.lv.entities.paintings {
            let at = painting_center(p);
            if include(p.id, at) {
                let uuid = lp
                    .common
                    .lv
                    .persist
                    .uuids
                    .get(&p.id)
                    .copied()
                    .unwrap_or_else(random_uuid);
                let mut tag =
                    entity_nbt::painting_to_nbt(p, uuid, lp.common.lv.persist.raw.get(&p.id));
                let key = chunk_of(at);
                write_attachments(
                    &mut tag,
                    p.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((p.id, p.join_seq(), tag));
            }
        }
        for f in &lp.common.lv.entities.fangs.list {
            let at = Vec3::new(f.pos[0], f.pos[1], f.pos[2]);
            if include(f.id, at) {
                let uuid = lp
                    .common
                    .lv
                    .persist
                    .uuids
                    .get(&f.id)
                    .copied()
                    .unwrap_or_else(random_uuid);
                let mut tag = self.fangs_to_nbt(lp, f, uuid);
                let key = chunk_of(at);
                write_attachments(
                    &mut tag,
                    f.id,
                    &self.common.entity_attachments,
                    encode_context.as_ref(),
                );
                roots
                    .entry(key)
                    .or_default()
                    .push((f.id, f.join_seq(), tag));
            }
        }
        // `AreaEffectCloud.addAdditionalSaveData`: a lingering potion's cloud is
        // an entity of its chunk. A dragon's own breath carries no potion and
        // is not written.
        for c in &lp.common.lv.entities.breath_clouds {
            let at = Vec3::new(c.at[0], c.at[1], c.at[2]);
            if c.potion.is_none() || !include(c.id, at) {
                continue;
            }
            let uuid = lp
                .common
                .lv
                .persist
                .uuids
                .get(&c.id)
                .copied()
                .unwrap_or_else(random_uuid);
            let mut tag = area_effect_cloud_to_nbt(c, uuid, lp.common.lv.persist.raw.get(&c.id));
            let key = chunk_of(at);
            write_attachments(
                &mut tag,
                c.id,
                &self.common.entity_attachments,
                encode_context.as_ref(),
            );
            roots
                .entry(key)
                .or_default()
                .push((c.id, c.join_seq(), tag));
        }
        for i in 0..lp.lv.others.0.len() {
            let o = &lp.lv.others.0[i];
            // EntityType.noSave: Entity.getEncodeId is null, so the chunk never stores it.
            if include(o.id, o.position) && o.kind.as_str() != "minecraft:leash_knot" {
                let uuid = lp
                    .common
                    .lv
                    .persist
                    .uuids
                    .get(&o.id)
                    .copied()
                    .unwrap_or_else(random_uuid);
                let (id, position, join) = (o.id, o.position, o.join_seq());
                let key = chunk_of(position);
                let tag = if super::general::quarantined_kind(&o.kind)
                    && let Some(raw) = lp.common.lv.persist.raw.get(&o.id)
                {
                    raw.clone()
                } else {
                    let mut tag = self.other_to_nbt(lp, o, uuid);
                    self.put_passengers(lp, &mut tag, id);
                    write_attachments(
                        &mut tag,
                        id,
                        &self.common.entity_attachments,
                        encode_context.as_ref(),
                    );
                    tag
                };
                roots.entry(key).or_default().push((id, join, tag));
            }
        }
        let mut out: HashMap<(i32, i32), Vec<Tag>> =
            keys.iter().map(|k| (*k, Vec::new())).collect();
        let refused: HashSet<ChunkKey> = HashSet::new();
        {
            // A native discard takes effect before the physical removal sweep.
            let removed: HashSet<_> = lp
                .common
                .lv
                .persist
                .removals
                .iter()
                .filter_map(|&target| {
                    sunrise_gameplay_common::game::commands_common::target_id(target)
                })
                .collect();
            // An unfiled resident still has its entry sequence from admission.
            let entry = self
                .common
                .resident_entities
                .table
                .get_mut()
                .section_entry_order();
            for (key, mut tags) in roots {
                tags.retain(|(id, _, _)| !removed.contains(id));
                let Some(dest) = out.get_mut(&key) else {
                    continue;
                };
                // A root without a residency entry falls back to its storage join sequence.
                tags.sort_by_cached_key(|(id, join, tag)| {
                    (section_order(tag), entry(*id).unwrap_or(*join))
                });
                dest.extend(tags.into_iter().map(|(_, _, tag)| tag));
            }
        }
        for key in keys {
            if let Some(dest) = out.get_mut(key)
                && let Some(list) = lp.common.lv.persist.unknown.get(key)
            {
                dest.extend(list.iter().cloned());
            }
        }
        if matches!(purpose, EntitySnapshot::Unload) {
            let unloading = keys.difference(&refused).copied().collect();
            self.remove_unloading_entities(lp, &unloading);
        }
        let mut chunks: Vec<_> = out.into_iter().collect();
        if structure {
            sort_structure_entity_columns(&mut chunks);
        }
        (chunks, refused)
    }

    /// Every chunk that currently holds an in-memory savable entity or kept
    /// unknown record (`PersistentEntitySectionManager.getAllChunksToSave`).
    fn occupied_entity_chunks(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> HashSet<ChunkKey> {
        use sunrise_gameplay_common::game::entity::{
            Entity as _, entity_lists_of, for_each_entity,
        };
        let mut keys = HashSet::new();
        let mut include = |id: u32, at: Vec3| {
            if at.x.is_finite() && at.z.is_finite() && !lp.common.lv.persist.transient.contains(&id)
            {
                keys.insert(chunk_of(at));
            }
        };
        for_each_entity!(entity_lists_of!(lp.common), e => {
            if !e.is_removed() {
                include(e.id(), e.position());
            }
        });
        if let Some(d) = lp.common.lv.entities.dragon.as_ref() {
            include(d.id, d.position);
        }
        for c in &lp.common.lv.entities.crystals {
            include(c.id, c.position);
        }
        for s in &lp.common.lv.entities.ominous_spawners {
            include(s.id, Vec3::new(s.position[0], s.position[1], s.position[2]));
        }
        for f in &lp.common.lv.entities.item_frames {
            let (lo, hi) = f.bounds();
            include(
                f.id,
                Vec3::new(
                    (lo[0] + hi[0]) / 2.0,
                    (lo[1] + hi[1]) / 2.0,
                    (lo[2] + hi[2]) / 2.0,
                ),
            );
        }
        for c in &lp.common.lv.entities.cushions {
            include(c.id, c.position);
        }
        for p in &lp.common.lv.entities.paintings {
            include(p.id, painting_center(p));
        }
        for f in &lp.common.lv.entities.fangs.list {
            include(f.id, Vec3::new(f.pos[0], f.pos[1], f.pos[2]));
        }
        for c in &lp.common.lv.entities.breath_clouds {
            if c.potion.is_some() {
                include(c.id, Vec3::new(c.at[0], c.at[1], c.at[2]));
            }
        }
        for o in &lp.lv.others.0 {
            if o.kind.as_str() != "minecraft:leash_knot" {
                include(o.id, o.position);
            }
        }
        keys.extend(lp.common.lv.persist.unknown.keys().copied());
        keys
    }

    /// `PersistentEntitySectionManager.getAllChunksToSave` / `storeChunkSections`:
    /// a fresh section with entities must read and admit the old records first.
    /// Its later saves replace only from the live section, even once empty.
    pub(in crate::game) fn prepare_entity_save(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> HashSet<ChunkKey> {
        self.spawn_loaded_entities(lp);
        let mut keys: HashSet<_> = lp.common.lv.world.chunks.keys().copied().collect();
        keys.extend(lp.common.lv.persist.hidden_entity_sections.iter().copied());
        let mut failed = HashSet::new();
        loop {
            let mut queued = false;
            for key in self.occupied_entity_chunks(lp) {
                // Skip columns already known-pending from an earlier failed read:
                // keep them out of `keys` (never write) and out of `failed` (only
                // fresh admission failures make `entity_save_complete` error).
                if keys.contains(&key)
                    || failed.contains(&key)
                    || lp.lv.save.0.is_entity_read_failed(key.0, key.1)
                {
                    continue;
                }
                let Ok(tags) = lp.lv.save.0.load_entities(key.0, key.1) else {
                    failed.insert(key);
                    continue;
                };
                lp.common.lv.persist.hidden_entity_sections.insert(key);
                keys.insert(key);
                if !tags.is_empty() {
                    // Ownership is already set. Queue admission, not a worker
                    // snapshot which would be ignored for an owned section.
                    lp.common.lv.world.queue_entity_nbt(key, tags);
                    queued = true;
                }
            }
            if !queued {
                lp.common.lv.persist.unreadable_entity_sections = failed.len();
                return keys;
            }
            // Loading entities can itself add or move them to another column.
            self.spawn_loaded_entities(lp);
        }
    }

    /// Save a generated full chunk that finished outside the kept terrain. If the
    /// level already owns its entity section, file the new generation records
    /// there rather than letting the terrain writer replace that section.
    pub(in crate::game) fn save_late_full_chunk(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut chunk: Chunk,
    ) {
        let key = (chunk.x, chunk.z);
        let additions = if lp.common.lv.persist.hidden_entity_sections.contains(&key) {
            std::mem::take(&mut chunk.entities)
        } else {
            Vec::new()
        };
        lp.lv.streaming.save_finished(chunk);
        if !additions.is_empty() {
            lp.common.lv.world.queue_entity_nbt(key, additions);
            if let Err(e) = self.save_entities(lp, false) {
                log::warn!("Sunrise: failed to save entities: {e}");
            }
        }
    }
    #[inline(always)]
    pub(in crate::game) fn save_entity_metadata(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Result<()> {
        if let Some(d) = lp.common.lv.entities.dragon.as_ref() {
            if d.death_canceled {
                if lp.common.lv.persist.dragon_death_canceled.is_none() {
                    let (set, on_disk) = lp.lv.save.0.load_dragon_death_canceled();
                    lp.common.lv.persist.dragon_death_canceled = Some(set);
                    lp.common.lv.persist.entity_metadata_on_disk = on_disk;
                }
                let id = d.id;
                let uuid = self.uuid_for(lp, id);
                lp.common
                    .lv
                    .persist
                    .dragon_death_canceled
                    .get_or_insert_with(HashSet::new)
                    .insert(uuid);
            } else if let Some(&uuid) = lp.common.lv.persist.uuids.get(&d.id)
                && let Some(set) = lp.common.lv.persist.dragon_death_canceled.as_mut()
            {
                set.remove(&uuid);
            }
        }
        if !lp.common.lv.persist.entity_metadata_on_disk
            && lp
                .common
                .lv
                .persist
                .dragon_death_canceled
                .as_ref()
                .is_none_or(HashSet::is_empty)
        {
            return Ok(());
        }
        let empty = HashSet::new();
        let set = lp
            .common
            .lv
            .persist
            .dragon_death_canceled
            .as_ref()
            .unwrap_or(&empty);
        lp.lv.save.0.save_dragon_death_canceled(set)?;
        lp.common.lv.persist.entity_metadata_on_disk = !set.is_empty();
        Ok(())
    }

    /// Write the entities of every resident chunk (an autosave or quit).
    /// Without `wait` (the autosave) they are written on the region writer
    /// meanwhile: `PersistentEntitySectionManager.autoSave` stores them
    /// without `saveAll`'s flush.
    pub fn save_entities(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        wait: bool,
    ) -> Result<()> {
        let keys = self.prepare_entity_save(lp);
        let chunks = self.entity_chunks(lp, &keys, false);
        self.save_entity_metadata(lp)?;
        self.prune_entity_memory(lp);
        if wait {
            lp.lv.save.0.save_entities(chunks)?;
        } else {
            lp.lv.save.0.save_entities_later(chunks)?;
        }
        self.entity_save_complete(lp)
    }
    pub(in crate::game) fn entity_save_complete(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Result<()> {
        match lp.common.lv.persist.unreadable_entity_sections {
            0 => Ok(()),
            n => Err(format!("the old entity records of {n} column(s) could not be read").into()),
        }
    }

    /// Complete a removed vehicle's scoreboard callback at logical removal,
    /// even when physical removal waits for the native-removal sweep.
    pub(in crate::game::server_side) fn score_destroyed_vehicle_once(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        if lp.common.lv.persist.score_destroyed.insert(id)
            && let Some(uuid) = lp.common.lv.persist.uuids.get(&id)
        {
            self.common.score.board.entity_removed(&uuid_text(*uuid));
        }
    }
    /// `ServerLevel.EntityCallbacks.onDestroyed` → `Scoreboard.entityRemoved`
    /// for a non-player entity removed immediately (such as `Entity.kill`),
    /// using its captured UUID so paths that call `forget_entity` still clear
    /// its scores and team.
    pub(in crate::game::server_side) fn score_destroyed_entity_once(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        uuid: [i32; 4],
    ) {
        if lp.common.lv.persist.score_destroyed.insert(id) {
            self.common.score.board.entity_removed(&uuid_text(uuid));
        }
    }

    /// `ServerLevel.EntityCallbacks.onDestroyed` → `Scoreboard.entityRemoved`
    /// for every kind of entity: a mob's body once it is removed, an item
    /// picked up or killed, an expired cloud, a discarded projectile leaves
    /// the board and its team. Unloaded and
    /// travelling entities leave `persist.uuids` first (`forget_entity`,
    /// `detach_entity`), so they keep their scores, as vanilla's do. Once a
    /// tick, so a command in the same tick still sees them; nothing to do
    /// while no entity holds a score or a team.
    pub fn score_destroyed_entities(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if !lp.common.lv.persist.off_level.is_empty() {
            for (&id, object) in &lp.common.lv.persist.off_level {
                if object.is_removed()
                    && lp.common.lv.persist.score_destroyed.insert(id)
                    && let Some(uuid) = lp.common.lv.persist.uuids.get(&id)
                {
                    self.common.score.board.entity_removed(&uuid_text(*uuid));
                }
            }
        }
        for &id in lp.common.lv.persist.removed_vehicles.keys() {
            if lp.common.lv.persist.score_destroyed.insert(id)
                && let Some(uuid) = lp.common.lv.persist.uuids.get(&id)
            {
                self.common.score.board.entity_removed(&uuid_text(*uuid));
            }
        }
        let board = &self.common.score.board;
        let held: HashSet<[i32; 4]> = board
            .scores
            .keys()
            .map(String::as_str)
            .chain(board.team_members())
            .filter(|holder| holder.len() == 36)
            .filter_map(uuid_from_text)
            .collect();
        if held.is_empty() {
            return;
        }
        let candidates: Vec<(u32, [i32; 4])> = lp
            .common
            .lv
            .persist
            .uuids
            .iter()
            .filter(|(id, uuid)| {
                !lp.common.lv.persist.score_destroyed.contains(*id) && held.contains(*uuid)
            })
            .map(|(&id, &uuid)| (id, uuid))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let mut alive = self.live_entity_ids(lp);
        if !lp.common.lv.persist.off_level.is_empty() {
            // Query residency is not destruction. Rejected objects still own
            // their UUID state until removed, just like registered objects.
            alive.extend(
                lp.common
                    .lv
                    .persist
                    .off_level
                    .iter()
                    .filter_map(|(&id, object)| (!object.is_removed()).then_some(id)),
            );
        }
        for (id, uuid) in candidates {
            if !alive.contains(&id) {
                self.common.score.board.entity_removed(&uuid_text(uuid));
            }
        }
    }
    pub fn prune_entity_memory(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if !lp.common.lv.persist.removed_vehicles.is_empty()
            || lp
                .common
                .lv
                .persist
                .off_level
                .values()
                .any(OffLevel::is_removed)
        {
            // Complete the former resident's destruction before graph GC can
            // forget the UUID retained solely for dismount geometry.
            self.score_destroyed_entities(lp);
        }
        // Forget entities that no longer exist.
        let mut alive = self.live_entity_ids(lp);
        if !lp.common.lv.persist.off_level.is_empty()
            || !lp.common.lv.persist.removed_vehicles.is_empty()
        {
            self.retain_off_level_objects(lp, &mut alive);
        }
        for id in lp.common.lv.persist.uuids.keys() {
            if !alive.contains(id) {
                self.common.entity_attachments.remove(id);
            }
        }
        self.prune_entity_initializations(lp, &alive);
        lp.common
            .lv
            .persist
            .transient
            .retain(|id| alive.contains(id));
        lp.common
            .lv
            .persist
            .uuids
            .retain(|id, _| alive.contains(id));
        lp.common.lv.persist.raw.retain(|id, _| alive.contains(id));
        lp.common
            .lv
            .persist
            .score_destroyed
            .retain(|id| alive.contains(id));
    }

    /// A loaded projectile's `Owner`: living hit credit and vehicle collision identity.
    pub(in crate::game::server_side) fn claim_owner(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        p: &mut sunrise_sim::projectiles::Projectile,
    ) {
        let Some(uuid) = p.owner_uuid else {
            return;
        };
        let guest = self.server.lan.as_ref().and_then(|host| {
            let ints = sunrise_sim::lan::playerdata::uuid_ints;
            host.hub
                .guests
                .iter()
                .find(|g| ints(g.uuid) == uuid)
                .map(|g| g.conn)
        });
        if guest.is_some() {
            (p.owner, p.guest) = (Some(Who::Player), guest);
        } else if p.owner.is_none() {
            p.owner = self.mob_by_uuid(lp, uuid).map(Who::Mob);
        }
        use sunrise_gameplay_common::game::commands_common::Target;
        p.owner_vehicle =
            match self.target_by_uuid(lp, sunrise_sim::lan::playerdata::ints_uuid(uuid)) {
                Some(Target::Boat(id) | Target::Cart(id)) => Some(id),
                _ => None,
            };
    }

    /// Capture the entity records before committing a chunk unload
    /// (`PersistentEntitySectionManager.processChunkUnload`), with the chunks
    /// whose record was refused: those stay loaded with their entities.
    pub fn unloading_entity_snapshots(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        keys: &HashSet<ChunkKey>,
    ) -> (Vec<(ChunkKey, Vec<Tag>)>, HashSet<ChunkKey>) {
        self.spawn_loaded_entities(lp);
        if keys.is_empty() {
            return (Vec::new(), HashSet::new());
        }
        if lp
            .common
            .lv
            .entities
            .dragon
            .as_ref()
            .is_some_and(|d| d.death_canceled && keys.contains(&chunk_of(d.position)))
        {
            let _ = self.save_entity_metadata(lp);
        }
        self.snapshot_entity_chunks(lp, keys, EntitySnapshot::Save)
    }
    /// Remove the entities and kept unknown records for `keys` (the chunks
    /// actually queued by `SaveDir::save_entities_later` / `save_eviction`,
    /// minus any refused or kept columns).
    pub fn remove_unloading_entities(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        keys: &HashSet<ChunkKey>,
    ) {
        self.evict_entity_sections(lp, keys);
    }

    #[inline(always)]
    fn evict_entity_sections(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        keys: &HashSet<ChunkKey>,
    ) {
        if keys.is_empty() {
            return;
        }
        for key in keys {
            lp.common.lv.persist.unknown.remove(key);
        }
        self.unload_removed_entities(lp, keys);
    }
}

impl crate::game::ServerGame<'_> {
    /// `Entity::save_nbt` for a mob: a rider is saved inside its root vehicle,
    /// in the root's chunk; a boat's or cart's passengers inside the vehicle.
    pub fn save_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let m = &lp.common.lv.entities.mobs[i];
        // `Entity.shouldBeSaved`: a passenger saves only under its root, even
        // when that root is a boat or cart retained off-level and never saved.
        let saves = m
            .extra
            .mount
            .is_none_or(|vehicle| self.saved_vehicle_position(lp, vehicle).is_none())
            && keys.contains(&chunk_of(m.core.position))
            && !m.removed;
        saves.then(|| {
            (
                chunk_of(lp.common.lv.entities.mobs[i].core.position),
                self.mob_tree_nbt(lp, i),
            )
        })
    }
    pub(in crate::game::server_side) fn save_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let at = lp.common.lv.entities.dropped[i].core.position;
        keys.contains(&chunk_of(at)).then(|| {
            let id = lp.common.lv.entities.dropped[i].core.id;
            let uuid = self.uuid_for(lp, id);
            let mut tag = entity_nbt::item_entity_to_nbt(
                &lp.common.lv.entities.dropped[i],
                uuid,
                lp.common.lv.persist.raw.get(&id),
                self.items(),
            );
            self.save_portal_cooldown(lp, id, &mut tag);
            (chunk_of(at), tag)
        })
    }
    pub(in crate::game::server_side) fn save_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let o = &lp.common.lv.entities.orbs[i];
        keys.contains(&chunk_of(o.core.position)).then(|| {
            let raw = anon_raw(
                &lp.common.lv.persist,
                "minecraft:experience_orb",
                o.core.position,
            );
            let uuid = saved_uuid(&lp.common.lv.persist, o.core.id);
            // Entity.saveWithoutId: the live fire, air and portal cooldown.
            let mut tag = with_raw_over(
                with_raw_over(entity_nbt::orb_to_nbt(o, uuid), raw.as_ref(), ORB_LIVE),
                lp.common.lv.persist.raw.get(&o.core.id),
                ORB_LIVE,
            );
            self.save_portal_cooldown(lp, o.core.id, &mut tag);
            (chunk_of(o.core.position), tag)
        })
    }
    pub fn save_projectile(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let p = &lp.common.lv.entities.projectiles[i];
        if !keys.contains(&chunk_of(p.core.position)) || !entity_nbt::saved_with_chunk(p) {
            return None;
        }
        // `ShulkerBullet`'s target, over the UUID bridge: a mob the level has
        // no UUID for writes no `Target` rather than a made-up one.
        let target = match &p.kind {
            sunrise_sim::projectiles::ProjectileKind::ShulkerBullet {
                target: Some(who), ..
            } => self.save_who_uuid(lp, *who),
            _ => None,
        };
        let owner = p.owner_uuid;
        // Throwables own their typed Item and use id-keyed memory, never a position-keyed entry.
        let raw = if p.kind.is_throwable_item() {
            lp.common.lv.persist.raw.get(&p.core.id).cloned()
        } else {
            anon_raw(&lp.common.lv.persist, p.kind.id(), p.core.position)
        };
        let uuid = saved_uuid(&lp.common.lv.persist, p.core.id);
        let in_block = p
            .arrow
            .as_ref()
            .and_then(|a| a.last_state)
            .map(|s| self.common.state_to_nbt(s));
        let tag = entity_nbt::arrow_to_nbt(
            p,
            uuid,
            owner,
            in_block,
            raw.as_ref(),
            self.common.res.items(),
        )
        .or_else(|| {
            entity_nbt::fireball_to_nbt(p, uuid, owner, raw.as_ref(), self.common.res.items())
        })
        .or_else(|| {
            entity_nbt::throwable_to_nbt(p, uuid, owner, raw.as_ref(), self.common.res.items())
        })
        .or_else(|| entity_nbt::spit_or_bullet_to_nbt(p, uuid, owner, target, raw.as_ref()))?;
        // HasBeenShot and Fire are modeled for these projectiles. The generic raw
        // overlay also serves entity types whose fields are still opaque.
        let shot = tag.get("HasBeenShot").cloned();
        let fire = tag.get("Fire").cloned();
        let mut tag = with_raw(tag, lp.common.lv.persist.raw.get(&p.core.id));
        if let Tag::Compound(map) = &mut tag {
            if let Some(shot) = shot {
                map.insert("HasBeenShot".into(), shot);
            }
            if let Some(fire) = fire {
                map.insert("Fire".into(), fire);
            }
        }
        self.save_projectile_portal_cooldown(lp, p, &mut tag);
        Some((chunk_of(p.core.position), tag))
    }
    /// The UUID a save writes for a reference to `who`, as `mob_to_nbt`'s
    /// `angry_at` does: the bridge's `who_uuid` over `EntityMemory::uuid_of`,
    /// which answers the UUID the entity was loaded or saved with. A mob the
    /// level has none for writes nothing.
    pub(in crate::game) fn save_who_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        who: Who,
    ) -> Option<[i32; 4]> {
        entity_nbt::who_uuid(who, &mut |id| lp.common.lv.persist.uuid_of(id))
    }
    pub fn save_falling(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let (id, pos) = (
            lp.common.lv.entities.falling[i].core.id,
            lp.common.lv.entities.falling[i].core.position,
        );
        if !keys.contains(&chunk_of(pos)) {
            return None;
        }
        let uuid = if id != 0 {
            self.uuid_for(lp, id)
        } else {
            random_uuid()
        };
        let f = &lp.common.lv.entities.falling[i];
        let raw = match &f.saved {
            Some(saved) => Some(saved.1.clone()),
            None => anon_raw(
                &lp.common.lv.persist,
                "minecraft:falling_block",
                f.core.position,
            ),
        };
        let tag = entity_nbt::falling_block_to_nbt(
            self.state_to_nbt(f.state),
            f.core.position,
            f.core.velocity,
            f.age,
            f.drop_item,
            f.damage,
            f.fall_distance,
            f.ground.on_ground,
            f.rotation,
            uuid,
        );
        let mut tag = with_raw(tag, raw.as_ref());
        if let Tag::Compound(fields) = &mut tag {
            fields.insert("PortalCooldown".into(), Tag::Int(f.portal.cooldown));
            // Its simulated fire, not a saved copy's (`with_raw` keeps those).
            fields.insert("Fire".into(), Tag::Short(f.fire_ticks as i16));
        }
        Some((chunk_of(pos), tag))
    }
    pub(in crate::game::server_side) fn save_rocket(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let (id, at) = (
            lp.common.lv.entities.rockets[i].core.id,
            lp.common.lv.entities.rockets[i].core.position,
        );
        keys.contains(&chunk_of(at)).then(|| {
            let uuid = self.uuid_for(lp, id);
            let tag = lp.common.lv.entities.rockets[i].to_nbt(
                uuid,
                self.common.level.player_uuid,
                lp.common.lv.persist.raw.get(&id),
                self.common.res.items(),
            );
            (chunk_of(at), tag)
        })
    }
    pub(in crate::game::server_side) fn save_trident(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let (id, at) = (
            lp.common.lv.entities.tridents[i].core.id,
            lp.common.lv.entities.tridents[i].core.position,
        );
        keys.contains(&chunk_of(at)).then(|| {
            let (uuid, reg) = (self.uuid_for(lp, id), self.common.pack.assets.registry);
            let tag = lp.common.lv.entities.tridents[i].to_nbt(
                uuid,
                reg,
                lp.common.lv.persist.raw.get(&id),
                self.common.res.items(),
            );
            (chunk_of(at), tag)
        })
    }
    pub(in crate::game::server_side) fn save_tnt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let at = lp.common.lv.entities.tnts[i].core.position;
        keys.contains(&chunk_of(at))
            .then(|| (chunk_of(at), self.tnt_nbt(lp, i)))
    }
    pub(in crate::game::server_side) fn save_boat(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let b = &lp.common.lv.entities.boats[i];
        let (id, at) = (b.core.id, b.core.position);
        if !keys.contains(&chunk_of(at)) {
            return None;
        }
        let uuid = self.saved_uuid_or_random(lp, id);
        let mut tag = b.to_nbt(
            uuid,
            lp.common.lv.persist.raw.get(&id),
            self.common.res.items(),
        );
        self.put_passengers(lp, &mut tag, id);
        // AbstractBoat.addAdditionalSaveData: the lead's holder.
        self.write_boat_leash(lp, &mut tag, i);
        self.save_portal_cooldown(lp, id, &mut tag);
        Some((chunk_of(at), tag))
    }
    pub fn save_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let (id, at) = (
            lp.common.lv.entities.carts[i].core.id,
            lp.common.lv.entities.carts[i].core.position,
        );
        if !keys.contains(&chunk_of(at)) {
            return None;
        }
        let uuid = self.saved_uuid_or_random(lp, id);
        let mut tag = lp.common.lv.entities.carts[i].to_nbt(
            uuid,
            lp.common.lv.persist.raw.get(&id),
            self.common.res.items(),
        );
        self.put_passengers(lp, &mut tag, id);
        self.save_portal_cooldown(lp, id, &mut tag);
        Some((chunk_of(at), tag))
    }
    pub(in crate::game::server_side) fn save_armor_stand(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        keys: &HashSet<ChunkKey>,
    ) -> Option<(ChunkKey, Tag)> {
        let a = &lp.common.lv.entities.armor_stands[i];
        let (id, key) = (a.core.id, chunk_of(a.core.position));
        if !keys.contains(&key) {
            return None;
        }
        let uuid = self.saved_uuid_or_random(lp, id);
        let mut tag = entity_nbt::armor_stand_to_nbt(
            a,
            uuid,
            lp.common.lv.persist.raw.get(&id),
            self.common.res.items(),
        );
        self.put_passengers(lp, &mut tag, id);
        self.save_portal_cooldown(lp, id, &mut tag);
        Some((key, tag))
    }
    /// The UUID kept for `id`, or a new one that is not remembered (what a
    /// saved vehicle or stand gets when it never had one).
    fn saved_uuid_or_random(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> [i32; 4] {
        lp.common
            .lv
            .persist
            .uuids
            .get(&id)
            .copied()
            .unwrap_or_else(random_uuid)
    }
}

/// The mob layer's [`sunrise_client::mobs::WhoLookup`]: a warden's anger keeps
/// the suspects that left by UUID, and resolves the ones that are back through
/// the same map a save writes them from (`mob_to_nbt`'s `uuid_of`).
impl sunrise_sim::mobs::WhoLookup for crate::game::server_side::ServerAtRef<'_, '_> {
    fn who_by_uuid(&self, uuid: [i32; 4]) -> Option<Who> {
        crate::game::ServerGame::who_by_uuid(self.g, self.lp, uuid)
    }

    fn mob_uuid(&self, id: u32) -> Option<[i32; 4]> {
        self.lp.common.lv.persist.uuids.get(&id).copied()
    }
}

/// A chunk's key, as `chunk_of` gives it.
pub type ChunkKey = (i32, i32);

/// The raw compound kept for an entity loaded at `at`, found by kind and position.
fn anon_raw(persist: &EntityMemory, kind: &str, at: Vec3) -> Option<Tag> {
    persist
        .anon
        .get(&anon_key(kind, at))
        .map(|(_, raw)| raw.clone())
}
/// The UUID entity `id` was loaded with or given, else a new one for this save.
fn saved_uuid(persist: &EntityMemory, id: u32) -> [i32; 4] {
    persist.uuids.get(&id).copied().unwrap_or_else(random_uuid)
}

/// Only a mob is finalized; another entity drops the request.
fn strip_finalize(tag: &mut Tag) {
    if let Tag::Compound(c) = tag {
        c.remove(&"sunrise:finalize".into());
    }
}
/// `Entity.getRootVehicle`: up the vehicles `vehicle_of` gives, from `id`.
fn root_vehicle(id: u32, vehicle_of: impl Fn(u32) -> Option<u32>) -> u32 {
    let mut root = id;
    // A bound against a loop of mounts.
    for _ in 0..16 {
        match vehicle_of(root) {
            Some(v) if v != root => root = v,
            _ => break,
        }
    }
    root
}
/// `ServerPlayer.saveParentVehicle`'s root: that of `vehicle`, while no
/// other player rides its tree (`Entity.hasExactlyOnePlayerPassenger`);
/// `others` are the vehicles the other players ride.
pub fn parent_vehicle_root(
    vehicle: u32,
    others: &[u32],
    vehicle_of: impl Fn(u32) -> Option<u32>,
) -> Option<u32> {
    let root = root_vehicle(vehicle, &vehicle_of);
    let shared = others.iter().any(|&o| root_vehicle(o, &vehicle_of) == root);
    (!shared).then_some(root)
}
/// RootVehicle {Attach: the mount's UUID, Entity: the root's tree}.
pub fn root_vehicle_tag(attach: [i32; 4], entity: Tag) -> Tag {
    Tag::compound([
        ("Attach", Tag::IntArray(attach.to_vec())),
        ("Entity", entity),
    ])
}
/// `Entity.getPassengersAndSelf` of `root`, from each rider's mount.
pub fn vehicle_tree(root: u32, mounts: &[(u32, Option<u32>)]) -> Vec<u32> {
    let mut tree = vec![root];
    let mut k = 0;
    while k < tree.len() {
        let v = tree[k];
        let riders: Vec<u32> = mounts
            .iter()
            .filter(|(id, m)| *m == Some(v) && !tree.contains(id))
            .map(|(id, _)| *id)
            .collect();
        tree.extend(riders);
        k += 1;
    }
    tree
}

/// Only a Mob or an AbstractBoat is Leashable: any other kind never reads
/// `leash`, so a summoned or loaded tag must not be kept and saved.
pub fn drop_unleashable_leash(tag: &mut Tag, kind: &str, is_mob: bool) {
    if !is_mob
        && sunrise_gameplay_common::game::boats_common::any_boat_wood(kind).is_none()
        && let Tag::Compound(c) = tag
    {
        c.remove(&"leash".into());
    }
}
/// `Entity.load`: a string `Team` adds the entity (`name`, its UUID) to that
/// team when the scoreboard has it; else vanilla only logs a warning.
pub fn join_saved_team(board: &mut Scoreboard, name: &str, tag: &Tag) -> bool {
    let Some(team) = text(tag.get("Team")) else {
        return false;
    };
    if board.team(&team).is_none() {
        log::warn!("Unable to add mob to team \"{team}\" (that team probably doesn't exist)");
        return false;
    }
    board.add_to_team(name, &team);
    true
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::entity_initialization_common::EntityInitializationCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

#[cfg(test)]
mod departure_order_tests {
    use super::*;
    use crate::game::{
        native_entity_refs::tests::with_resident_game, natural_spawning::NaturalAdmission,
    };

    #[test]
    #[ignore = "daily"]
    fn reconstruction_captures_natural_candidate_before_detaching_saved_tags() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                let id = game.take_entity_id();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                game.server.natural_admission = Some(NaturalAdmission::Placed {
                    level: lp.common.lv.dim(),
                    id,
                    join: lp.common.lv.entities.mobs[0].core.join,
                });
                lp.common.lv.persist.raw.insert(
                    id,
                    Tag::compound([("Tags", Tag::List(vec![Tag::String("travelling".into())]))]),
                );
                lp.common.lv.persist.transient.insert(id);
                lp.common.lv.persist.uuids.insert(id, [0, 0, 0, 1]);

                game.extract_vehicle_rows_for_reconstruction(lp, vec![id]);

                let Some(NaturalAdmission::Detached(candidate)) = &game.server.natural_admission
                else {
                    panic!("natural candidate should survive as a detached owner");
                };
                assert_eq!(candidate.extra.spawn_tags, ["travelling"]);
                assert!(lp.common.lv.entities.mobs.is_empty());
                assert!(!lp.common.lv.persist.raw.contains_key(&id));
                assert!(!lp.common.lv.persist.uuids.contains_key(&id));
                assert!(lp.common.lv.persist.transient.contains(&id));

                game.server.natural_admission = None;
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                game.remove_vehicle_tree(lp, id);
                assert!(!lp.common.lv.persist.transient.contains(&id));
            });
        });
    }
}
