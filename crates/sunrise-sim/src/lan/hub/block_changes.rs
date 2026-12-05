//! `ChunkHolder.broadcastChanges`: the light and blocks that changed in a level, to the players
//! sent those chunks, and, wrapped with the level, to the players whose client views it
//! (`viewed_levels`).
use super::{Hub, levels::HubLevelId};
use crate::chunk::{Chunk, ConnectionCell, LevelShape};
use crate::fast_hash::{FxHashMap, FxHashSet};
use crate::lan::viewed_levels::send::Runs;
use crate::world::{ChunkResend, World};
use std::collections::BTreeMap;
use sunrise_core::position::{BlockPos, ChunkPos, SectionPos};
use sunrise_core::short_open_set::ShortOpenHashSet;
use sunrise_protocol::{
    connection_groups::{self, Cell, Entry, Section},
    packets::{
        Empty,
        custom_payload::CustomPayload,
        play::{self, Clientbound as C},
    },
    viewed_levels::Level,
};

/// Per-holder pending block-change sets matching `ChunkHolder.changedBlocksPerSection`.
#[derive(Clone, Debug)]
pub struct HolderChanges {
    // ORDER: ChunkHolder.changedBlocksPerSection
    sections: Box<[Option<ShortOpenHashSet>]>,
    has_changed_sections: bool,
    min_section: i32,
}

impl HolderChanges {
    pub fn new(min_section: i32, section_count: usize) -> Self {
        Self {
            sections: vec![None; section_count].into_boxed_slice(),
            has_changed_sections: false,
            min_section,
        }
    }

    pub fn for_shape(shape: LevelShape) -> Self {
        Self::new(shape.min_section(), shape.section_count())
    }

    #[allow(dead_code)]
    pub fn min_section(&self) -> i32 {
        self.min_section
    }

    #[allow(dead_code)]
    pub fn section_count(&self) -> usize {
        self.sections.len()
    }

    pub fn has_changed_sections(&self) -> bool {
        self.has_changed_sections
    }

    /// Record a block change and return true when this holder had no changed section yet.
    pub fn blocks_changed(&mut self, pos: BlockPos) -> bool {
        let Some(index) = (pos.y >> 4)
            .checked_sub(self.min_section)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&index| index < self.sections.len())
        else {
            return false;
        };
        let had = self.has_changed_sections;
        let set = self.sections[index].get_or_insert_with(|| {
            self.has_changed_sections = true;
            ShortOpenHashSet::default()
        });
        set.add(pos.section_relative() as i16);
        !had
    }

    /// Drain changed sections in ascending section-index order, nulling each slot on rollover.
    pub fn take_sections(&mut self) -> DrainSections<'_> {
        self.has_changed_sections = false;
        DrainSections {
            sections: &mut self.sections,
            next_index: 0,
            min_section: self.min_section,
        }
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.has_changed_sections = false;
        for slot in &mut self.sections {
            *slot = None;
        }
    }
}

/// Ascending section-index drain over a [`HolderChanges`] that nulls every slot on rollover.
pub struct DrainSections<'a> {
    // ORDER: ChunkHolder.changedBlocksPerSection
    sections: &'a mut [Option<ShortOpenHashSet>],
    next_index: usize,
    min_section: i32,
}

impl Iterator for DrainSections<'_> {
    type Item = (i32, ShortOpenHashSet);

    fn next(&mut self) -> Option<Self::Item> {
        while self.next_index < self.sections.len() {
            let index = self.next_index;
            self.next_index += 1;
            if let Some(set) = self.sections[index].take() {
                return Some((self.min_section + index as i32, set));
            }
        }
        None
    }
}

impl Drop for DrainSections<'_> {
    fn drop(&mut self) {
        for slot in &mut self.sections[self.next_index..] {
            *slot = None;
        }
    }
}

/// Chunk holders queued for broadcast in first-change order.
#[derive(Clone, Debug, Default)]
pub struct BroadcastQueue {
    holders: Vec<ChunkPos>,
}

impl BroadcastQueue {
    pub fn new() -> Self {
        Self {
            holders: Vec::new(),
        }
    }

    pub fn enqueue(&mut self, chunk: ChunkPos) {
        self.holders.push(chunk);
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.holders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.holders.is_empty()
    }

    #[allow(dead_code)]
    pub fn holders(&self) -> &[ChunkPos] {
        &self.holders
    }

    pub fn drain(&mut self) -> std::vec::Drain<'_, ChunkPos> {
        self.holders.drain(..)
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.holders.clear();
    }
}

/// Level-scoped owner of per-holder section change sets and their first-change broadcast queue.
#[derive(Clone, Debug)]
pub struct PendingBlockChanges {
    shape: LevelShape,
    // LOOKUP
    by_chunk: FxHashMap<ChunkPos, HolderChanges>,
    queue: BroadcastQueue,
}

impl PendingBlockChanges {
    pub fn new(shape: LevelShape) -> Self {
        Self {
            shape,
            by_chunk: FxHashMap::default(),
            queue: BroadcastQueue::new(),
        }
    }

    pub fn blocks_changed(&mut self, pos: BlockPos) -> bool {
        let chunk = pos.chunk();
        let shape = self.shape;
        let holder = self
            .by_chunk
            .entry(chunk)
            .or_insert_with(|| HolderChanges::for_shape(shape));
        if holder.blocks_changed(pos) {
            self.queue.enqueue(chunk);
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn queue(&self) -> &BroadcastQueue {
        &self.queue
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    #[allow(dead_code)]
    pub fn remove_holder(&mut self, chunk: ChunkPos) {
        self.by_chunk.remove(&chunk);
    }

    /// Visit each queued holder in first-change order and roll over its section sets.
    pub fn for_each_holder(&mut self, mut visit: impl FnMut(ChunkPos, DrainSections<'_>)) {
        for chunk in self.queue.drain() {
            if let Some(holder) = self.by_chunk.get_mut(&chunk)
                && holder.has_changed_sections()
            {
                visit(chunk, holder.take_sections());
            }
        }
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        for chunk in self.queue.drain() {
            if let Some(holder) = self.by_chunk.get_mut(&chunk) {
                holder.clear();
            }
        }
    }
}

fn encode_groups(section: Section) -> Vec<u8> {
    C::CustomPayload(CustomPayload {
        channel: connection_groups::CHANNEL.into(),
        data: section
            .encode()
            .expect("at most one group per section cell"),
    })
    .encode()
}

/// `LevelChunkAuxiliaryLightManager.sendLightDataTo`: the vanilla packet is
/// first, followed by private data, only when this peer negotiated the channel.
pub(in crate::lan) fn group_bundle(
    body: Vec<u8>,
    groups: Vec<Vec<u8>>,
) -> impl Iterator<Item = Vec<u8>> {
    let delimiter = (!groups.is_empty()).then(|| C::BundleDelimiter(Empty).encode());
    delimiter
        .clone()
        .into_iter()
        .chain([body])
        .chain(groups)
        .chain(delimiter)
}

/// The wire entry of one cell; the empty cell is the clear.
fn entry(at: [i32; 3], value: ConnectionCell) -> Entry {
    Entry {
        cell: Cell::of(at),
        group: value.group,
        appearance: value
            .appearance
            .map(|appearance| connection_groups::Appearance {
                state: appearance.state,
                faces: appearance.faces,
            }),
    }
}

pub(in crate::lan) fn encode_chunk_connection_groups(chunk: &Chunk) -> Vec<Vec<u8>> {
    // ORDER: ChunkHolder.changedBlocksPerSection
    let mut sections: BTreeMap<i32, Vec<Entry>> = BTreeMap::new();
    for (&cell, &value) in &chunk.connection_groups {
        let (x, y, z) = chunk.dynamic_cell_coords(cell);
        sections
            .entry(y >> 4)
            .or_default()
            .push(entry([x.into(), y, z.into()], value));
    }
    sections
        .into_iter()
        .map(|(y, entries)| {
            encode_groups(Section {
                pos: [chunk.x, y, chunk.z],
                entries,
            })
        })
        .collect()
}

type Block = (i32, i32, i32);

fn block_packet(world: &World, section: Block, positions: &[Block]) -> C {
    if let [(x, y, z)] = *positions {
        C::BlockUpdate(play::BlockUpdate {
            pos: [x, y, z],
            state: world.block(x, y, z).0 as i32,
        })
    } else {
        C::SectionBlocksUpdate(play::SectionBlocksUpdate {
            section: [section.0, section.1, section.2],
            changes: positions
                .iter()
                .map(|&(x, y, z)| {
                    i64::from(world.block(x, y, z).0) << 12
                        | i64::from(x & 15) << 8
                        | i64::from(z & 15) << 4
                        | i64::from(y & 15)
                })
                .collect(),
        })
    }
}

impl Hub {
    /// Whether any player currently holds `key` in `dimension` for an explicit resend:
    /// a tracked chunk in their own level (`Guest::tracks_chunk`) or a sent chunk in a viewed one.
    pub fn has_chunk_resend_target(&self, dimension: &str, key: (i32, i32)) -> bool {
        self.resend_holders(dimension, key).next().is_some()
    }

    /// The players eligible for an explicit chunk resend of `key` in `dimension`:
    /// same-level players for whom `Guest::tracks_chunk` holds (`ChunkMap.isChunkTracked`),
    /// plus players viewing `dimension` who have been sent `key`.
    fn resend_holders<'a>(
        &'a self,
        dimension: &'a str,
        key: (i32, i32),
    ) -> impl Iterator<Item = (usize, Option<Level>)> + 'a {
        let viewed = self.viewed.active();
        self.guests
            .simulation_indexed_iter()
            .filter_map(move |(i, g)| {
                if g.watches_level(dimension) {
                    g.tracks_chunk(dimension, key).then_some((i, None))
                } else if viewed && g.views_level(dimension) {
                    g.viewed
                        .view(dimension)
                        .filter(|v| v.sent.contains(&key))
                        .map(|v| (i, Some(v.level)))
                } else {
                    None
                }
            })
    }

    /// The players sent chunk `key` in `dimension` (`ChunkMap.getPlayers`): those in it (None),
    /// and those whose client views it, with the level to wrap with and the chunks each was sent.
    fn chunk_holders<'a>(
        &'a self,
        dimension: &'a str,
        key: (i32, i32),
    ) -> impl Iterator<Item = (usize, Option<Level>, &'a FxHashSet<(i32, i32)>)> + 'a {
        let viewed = self.viewed.active();
        self.guests
            .simulation_indexed_iter()
            .filter_map(move |(i, g)| {
                if g.watches_level(dimension) {
                    g.sent_chunks
                        .contains(&key)
                        .then_some((i, None, &g.sent_chunks))
                } else if viewed && g.views_level(dimension) {
                    g.viewed
                        .view(dimension)
                        .filter(|v| v.sent.contains(&key))
                        .map(|v| (i, Some(v.level), &v.sent))
                } else {
                    None
                }
            })
    }

    /// Send a world-state correction directly to one guest, with its group at the same
    /// receive boundary. This does not publish the replacement to its other holders.
    pub fn send_authoritative_block(&self, conn: u32, world: &World, pos: [i32; 3]) {
        let Some(guest) = self.guest(conn) else {
            return;
        };
        let [x, y, z] = pos;
        let block = block_packet(world, (x >> 4, y >> 4, z >> 4), &[(x, y, z)]);
        if guest.negotiated_connection_groups() && guest.sent_chunks.contains(&(x >> 4, z >> 4)) {
            let cell = world.connection_cell(x, y, z);
            if !cell.is_empty()
                || world
                    .connection_group_log
                    .as_ref()
                    .is_some_and(|log| log.contains(&(x, y, z)))
            {
                let payload = encode_groups(Section {
                    pos: [x >> 4, y >> 4, z >> 4],
                    entries: vec![entry(pos, cell)],
                });
                guest
                    .sender
                    .send_batch(group_bundle(block.encode(), vec![payload]));
                return;
            }
        }
        guest.send(&block);
    }

    /// Plain holders take the original body, with the same scoped run if needed.
    /// For a refused scoped resend, forget the stale column and let the view's
    /// usual requeue pick it up. Do not publish just one half of a pair.
    fn send_to_holders_grouped(
        &mut self,
        level: HubLevelId,
        holders: &[(usize, Option<Level>)],
        body: &[u8],
        groups: &[Vec<u8>],
        resend: Option<(i32, i32)>,
    ) {
        let dimension = self.level(level).key.id();
        for &(i, wrap) in holders {
            self.guests.update(i, |guest| {
                let groups = if guest.negotiated_connection_groups() {
                    groups
                } else {
                    &[]
                };
                if let Some(wrap) = wrap {
                    let mut runs = Runs::new(wrap);
                    if runs.push_grouped(body, groups) {
                        if groups.is_empty() {
                            guest.sender.send_many(runs.finish());
                        } else {
                            guest.sender.send_batch(runs.finish());
                        }
                    } else if let Some(key @ (x, z)) = resend
                        && let Some(view) = guest.viewed.views.get_mut(dimension)
                    {
                        view.sent.remove(&key);
                        view.linger.remove(&key);
                        view.dirty = true;
                        let mut runs = Runs::new(wrap);
                        runs.push(
                            &C::ForgetLevelChunk(play::ForgetLevelChunk { pos: [x, z] }).encode(),
                        );
                        guest.sender.send_many(runs.finish());
                    }
                } else if groups.is_empty() {
                    guest.sender.send(body.to_vec());
                } else {
                    guest
                        .sender
                        .send_batch(group_bundle(body.to_vec(), groups.to_vec()));
                }
            });
        }
    }

    fn send_to_holders(
        &mut self,
        level: HubLevelId,
        holders: &[(usize, Option<Level>)],
        body: &[u8],
    ) {
        self.send_to_holders_grouped(level, holders, body, &[], None);
    }

    /// `ChunkHolder.broadcastChanges`' light part: the light sections that
    /// changed in a column go to the players for whom it is on the border of
    /// what they track (`ChunkMap.isChunkOnTrackedBorder`); the others light
    /// the blocks they are sent themselves.
    pub(in crate::lan) fn broadcast_light_changes(&mut self, level: HubLevelId, world: &mut World) {
        let Some(log) = world.light_log.as_mut() else {
            return;
        };
        if log.is_empty() {
            return;
        }
        let mut changes: Vec<_> = log.drain().collect();
        // ORDER: ServerChunkCache.chunkHoldersToBroadcast
        changes.sort_unstable_by_key(|&(column, _)| column);
        let (dimension, shape) = (self.level(level).key.id(), self.level(level).shape());
        for ((x, z), sections) in changes {
            let viewers: Vec<(usize, Option<Level>)> = self
                .chunk_holders(dimension, (x, z))
                .filter(|(_, _, sent)| {
                    (-1..=1).any(|dz| (-1..=1).any(|dx| !sent.contains(&(x + dx, z + dz))))
                })
                .map(|(i, level, _)| (i, level))
                .collect();
            if viewers.is_empty() {
                continue;
            }
            let Some(chunk) = world.chunks.get(&(x, z)) else {
                continue;
            };
            let body = self.encoder.light_update(shape, chunk, sections);
            self.send_to_holders(level, &viewers, &body);
        }
    }

    pub(in crate::lan) fn broadcast_block_changes(&mut self, level: HubLevelId, world: &mut World) {
        self.broadcast_block_changes_in(level, world, true);
    }

    /// [`Self::broadcast_block_changes`] without the whole-column sends: a column changed in
    /// bulk or waiting for a resend keeps everything it would send (its block and group
    /// changes too) for the next full broadcast. A view pass sends these before the level's
    /// new block entities load, as `ChunkHolder.broadcastChanges` sends its deltas first, and
    /// leaves whole columns until after, so they carry what the loads publish (#6142).
    pub(in crate::lan) fn broadcast_incremental_block_changes(
        &mut self,
        level: HubLevelId,
        world: &mut World,
    ) {
        self.broadcast_block_changes_in(level, world, false);
    }

    fn broadcast_block_changes_in(&mut self, level: HubLevelId, world: &mut World, whole: bool) {
        let (dimension, shape) = (self.level(level).key.id(), self.level(level).shape());
        // LOOKUP
        let deferred: FxHashSet<(i32, i32)> = if whole {
            Default::default()
        } else {
            (world.bulk_log.iter())
                .chain(world.chunk_resends.keys())
                .copied()
                .collect()
        };
        let mut bulk = Vec::new();
        if whole && !world.bulk_log.is_empty() {
            bulk.extend(world.bulk_log.drain());
            // ORDER: ServerChunkCache.chunkHoldersToBroadcast
            bulk.sort_unstable();
        }
        let mut resends = Vec::new();
        if whole && !world.chunk_resends.is_empty() {
            world.chunk_resends.retain(|&key, state| {
                if !world.chunks.contains_key(&key) {
                    return false;
                }
                match *state {
                    ChunkResend::Ready => {
                        resends.push(key);
                        false
                    }
                    ChunkResend::WaitingEdits { .. } | ChunkResend::WaitingLight { .. } => {
                        self.has_chunk_resend_target(dimension, key)
                    }
                }
            });
            // ORDER: ChunkMap.waitForLightBeforeSending
            resends.sort_unstable();
        }
        let mut sent_whole = Vec::new();
        if !bulk.is_empty() || !resends.is_empty() {
            let mut whole = bulk.clone();
            whole.extend_from_slice(&resends);
            // ORDER: ServerChunkCache.chunkHoldersToBroadcast
            whole.sort_unstable();
            whole.dedup();
            let columns: Vec<&Chunk> = whole
                .iter()
                .filter_map(|k| world.chunks.get(k).map(|c| &**c))
                .collect();
            self.encoder.warm(shape, &columns);
            for chunk in columns {
                let key = (chunk.x, chunk.z);
                let is_bulk = bulk.binary_search(&key).is_ok();
                let holders: Vec<_> = if is_bulk {
                    self.holders(level, key)
                } else {
                    self.resend_holders(dimension, key).collect()
                };
                if holders.is_empty() {
                    continue;
                }
                let body = match self.encoder.body_in(shape, chunk, world) {
                    Ok(body) => body,
                    Err(error) => {
                        log::warn!(
                            "[lan] bulk chunk ({}, {}) could not be encoded: {error}",
                            chunk.x,
                            chunk.z
                        );
                        continue;
                    }
                };
                let groups =
                    if !chunk.connection_groups.is_empty() && self.has_group_holders(&holders) {
                        encode_chunk_connection_groups(chunk)
                    } else {
                        Vec::new()
                    };
                self.send_to_holders_grouped(level, &holders, &body, &groups, Some(key));
                // An explicit resend can omit a still-held column outside the current view.
                // Do not discard ordinary updates unless all of their holders were covered.
                if is_bulk
                    || self
                        .chunk_holders(dimension, key)
                        .all(|(i, level, _)| holders.contains(&(i, level)))
                {
                    sent_whole.push(key);
                }
            }
        }
        let mut group_changes = world
            .connection_group_log
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        let mut log = world
            .block_log
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        let in_deferred = |p: &(i32, i32, i32)| deferred.contains(&(p.0 >> 4, p.2 >> 4));
        let deferred_log: Vec<_> = log.extract_if(.., |p| in_deferred(p)).collect();
        let deferred_groups: Vec<_> = group_changes.extract_if(|p| in_deferred(p)).collect();
        if !sent_whole.is_empty() {
            // (what changed in them one at a time went with them, but for one-shot fields: a chunk has none)
            log.retain(|p| {
                sent_whole.binary_search(&(p.0 >> 4, p.2 >> 4)).is_err()
                    || matches!(
                        world.block_entities.get(p),
                        Some(crate::containers::BlockEntity::Mod(m)) if m.has_client_update_fields()
                    )
            });
        }
        if !log.is_empty() {
            let mut pending = PendingBlockChanges::new(shape);
            for (x, y, z) in log {
                pending.blocks_changed(BlockPos::new(x, y, z));
            }
            if !pending.is_empty() {
                self.broadcast_pending_block_changes(
                    level,
                    world,
                    &mut pending,
                    &mut group_changes,
                );
            }
        }
        if !group_changes.is_empty() {
            // LOOKUP
            let held: FxHashSet<_> = world.block_log_held.iter().copied().collect();
            // ORDER: ChunkHolder.changedBlocksPerSection
            let mut sections: BTreeMap<Block, Vec<Block>> = BTreeMap::new();
            // ORDER-FREE: filtered into section BTreeMap and sorted per section.
            group_changes.retain(|&(x, y, z)| {
                let key = (x >> 4, z >> 4);
                if sent_whole.binary_search(&key).is_ok() || !world.is_loaded_at(x, y, z) {
                    return false;
                }
                if held.contains(&(x, y, z)) {
                    return true;
                }
                sections
                    .entry((key.0, y >> 4, key.1))
                    .or_default()
                    .push((x, y, z));
                false
            });
            for (section @ (x, y, z), mut positions) in sections {
                let mut holders = self.holders(level, (x, z));
                holders.retain(|&(i, _)| self.guests[i].negotiated_connection_groups());
                if holders.is_empty() {
                    continue;
                }
                // ORDER: ChunkHolder.changedBlocksPerSection
                positions.sort_unstable();
                let body = block_packet(world, section, &positions).encode();
                let groups = encode_groups(Section {
                    pos: [x, y, z],
                    entries: positions
                        .into_iter()
                        .map(|(x, y, z)| entry([x, y, z], world.connection_cell(x, y, z)))
                        .collect(),
                });
                self.send_to_holders_grouped(level, &holders, &body, &[groups], None);
            }
        }
        if let Some(log) = &mut world.connection_group_log {
            group_changes.extend(deferred_groups);
            *log = group_changes;
        }
        if let Some(log) = &mut world.block_log {
            log.extend(deferred_log);
        }
    }

    /// Broadcast queued holders in first-change order, sections by index, positions by ShortOpenHashSet.
    pub(in crate::lan) fn broadcast_pending_block_changes(
        &mut self,
        level: HubLevelId,
        world: &World,
        pending: &mut PendingBlockChanges,
        // LOOKUP
        group_changes: &mut FxHashSet<Block>,
    ) {
        pending.for_each_holder(|chunk, sections| {
            let key = (chunk.x, chunk.z);
            let holders = self.holders(level, key);
            let has_chunk_groups = world
                .chunks
                .get(&key)
                .is_some_and(|c| !c.connection_groups.is_empty());
            let negotiated = !holders.is_empty() && self.has_group_holders(&holders);
            for (sy, changed) in sections {
                let section_pos = SectionPos::new(chunk.x, sy, chunk.z);
                let mut positions = Vec::with_capacity(changed.len());
                for rel in changed.iter() {
                    let pos = section_pos.relative_to_block(rel as u16);
                    positions.push((pos.x, pos.y, pos.z));
                }
                let mut entries = Vec::new();
                if !group_changes.is_empty() || has_chunk_groups {
                    for &(x, y, z) in &positions {
                        let was_changed = group_changes.remove(&(x, y, z));
                        if negotiated {
                            let cell = world.connection_cell(x, y, z);
                            if was_changed || !cell.is_empty() {
                                entries.push(entry([x, y, z], cell));
                            }
                        }
                    }
                }
                if holders.is_empty() {
                    continue;
                }
                let body = block_packet(world, (chunk.x, sy, chunk.z), &positions).encode();
                let groups = (!entries.is_empty()).then(|| {
                    encode_groups(Section {
                        pos: [chunk.x, sy, chunk.z],
                        entries,
                    })
                });
                self.send_to_holders_grouped(level, &holders, &body, groups.as_slice(), None);
                self.send_block_entities(level, world, &holders, &positions);
            }
        });
    }

    fn send_block_entities(
        &mut self,
        level: HubLevelId,
        world: &World,
        holders: &[(usize, Option<Level>)],
        positions: &[Block],
    ) {
        for &(x, y, z) in positions {
            let state = world.block(x, y, z).0;
            if !self
                .encoder
                .entity_matches(state, world.block_entities.get(&(x, y, z)))
            {
                continue;
            }
            let tag = match world.block_entities.get(&(x, y, z)) {
                Some(entity) => self.encoder.change_tag((x, y, z), state, entity),
                None => world
                    .chunks
                    .get(&(x >> 4, z >> 4))
                    .and_then(|c| crate::lan::chunks::pot_tag(c, (x, y, z))),
            };
            let Some(tag) = tag else {
                continue;
            };
            let Some(kind) = self.encoder.entity_type(state) else {
                continue;
            };
            match C::BlockEntityData(play::BlockEntityData {
                pos: [x, y, z],
                kind,
                tag,
            })
            .try_encode()
            {
                Ok(body) => self.send_to_holders(level, holders, &body),
                Err(error) => log::warn!(
                    "[lan] block entity update at ({x}, {y}, {z}) could not be encoded: {error}"
                ),
            }
        }
    }

    fn has_group_holders(&self, holders: &[(usize, Option<Level>)]) -> bool {
        holders
            .iter()
            .any(|&(i, _)| self.guests[i].negotiated_connection_groups())
    }

    /// [`Self::chunk_holders`] without the chunks they were sent.
    fn holders(&self, level: HubLevelId, key: (i32, i32)) -> Vec<(usize, Option<Level>)> {
        self.chunk_holders(self.level(level).key.id(), key)
            .map(|(i, level, _)| (i, level))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holder_changes_enqueues_once_orders_sections_and_rolls_over() {
        let mut holder = HolderChanges::for_shape(LevelShape::OVERWORLD);
        assert!(!holder.has_changed_sections());
        assert!(!holder.blocks_changed(BlockPos::new(0, 320, 0)));
        assert!(!holder.has_changed_sections());

        assert!(holder.blocks_changed(BlockPos::new(1, 80, 2)));
        assert!(!holder.blocks_changed(BlockPos::new(3, -64, 4)));
        assert!(!holder.blocks_changed(BlockPos::new(5, 80, 6)));
        assert!(holder.has_changed_sections());

        let drained: Vec<(i32, Vec<i16>)> = holder
            .take_sections()
            .map(|(sy, set)| (sy, set.iter().collect()))
            .collect();
        assert!(!holder.has_changed_sections());
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].0, -4);
        assert_eq!(drained[1].0, 5);
        assert!(holder.take_sections().next().is_none());

        // After rollover, the next change signals enqueue again; dropping DrainSections early nulls the rest.
        assert!(holder.blocks_changed(BlockPos::new(0, 0, 0)));
        assert!(!holder.blocks_changed(BlockPos::new(0, 64, 0)));
        {
            let mut iter = holder.take_sections();
            assert_eq!(iter.next().map(|(sy, _)| sy), Some(0));
        }
        assert!(!holder.has_changed_sections());
        assert!(holder.take_sections().next().is_none());
    }

    #[test]
    fn pending_block_changes_matches_first_change_holder_and_short_open_set_order() {
        let mut pending = PendingBlockChanges::new(LevelShape::OVERWORLD);
        let section_coords: Vec<BlockPos> = [
            (15, 79, 15),
            (0, 64, 0),
            (1, 65, 1),
            (2, 66, 2),
            (3, 67, 3),
            (4, 68, 4),
            (5, 69, 5),
            (6, 70, 6),
            (7, 71, 7),
            (8, 72, 8),
            (9, 73, 9),
            (10, 74, 10),
            (11, 75, 11),
            (12, 76, 12),
            (13, 77, 13),
            (14, 78, 14),
            (0, 65, 2),
            (4, 70, 12),
            (0, 64, 0),
        ]
        .into_iter()
        .map(|(x, y, z)| BlockPos::new(x, y, z))
        .collect();

        // Interleave chunk (2, -1) first, then chunk (0, 0), then chunk (2, -1) again.
        assert!(pending.blocks_changed(BlockPos::new(33, 96, -15)));
        for &pos in &section_coords {
            pending.blocks_changed(pos);
        }
        assert!(!pending.blocks_changed(BlockPos::new(34, -48, -14)));
        assert_eq!(
            pending.queue().holders(),
            &[ChunkPos::new(2, -1), ChunkPos::new(0, 0)]
        );

        let mut reference = ShortOpenHashSet::default();
        for &pos in &section_coords {
            reference.add(pos.section_relative() as i16);
        }
        let expected_rel: Vec<i16> = reference.iter().collect();
        assert_eq!(expected_rel[0], 0);

        let mut observed = Vec::new();
        pending.for_each_holder(|chunk, sections| {
            let secs: Vec<(i32, Vec<i16>)> = sections
                .map(|(sy, set)| (sy, set.iter().collect()))
                .collect();
            observed.push((chunk, secs));
        });
        assert!(pending.is_empty());
        assert_eq!(observed.len(), 2);
        assert_eq!(observed[0].0, ChunkPos::new(2, -1));
        assert_eq!(observed[0].1.len(), 2);
        assert_eq!(observed[0].1[0].0, -3);
        assert_eq!(observed[0].1[1].0, 6);
        assert_eq!(observed[1].0, ChunkPos::new(0, 0));
        assert_eq!(observed[1].1, vec![(4, expected_rel)]);
    }

    #[test]
    fn block_packet_emits_single_update_or_section_update_in_short_open_set_order() {
        let world = World::new(sunrise_world::registry::BlockStateId(0), 0);
        let single = block_packet(&world, (0, 4, 0), &[(3, 66, 5)]);
        assert!(matches!(
            single,
            C::BlockUpdate(play::BlockUpdate {
                pos: [3, 66, 5],
                ..
            })
        ));

        let mut set = ShortOpenHashSet::default();
        let inputs = [
            BlockPos::new(15, 79, 15),
            BlockPos::new(0, 64, 0),
            BlockPos::new(2, 65, 7),
            BlockPos::new(9, 71, 3),
        ];
        for pos in inputs {
            set.add(pos.section_relative() as i16);
        }
        let section = SectionPos::new(0, 4, 0);
        let positions: Vec<Block> = set
            .iter()
            .map(|rel| {
                let p = section.relative_to_block(rel as u16);
                (p.x, p.y, p.z)
            })
            .collect();
        let C::SectionBlocksUpdate(packet) = block_packet(&world, (0, 4, 0), &positions) else {
            panic!("expected SectionBlocksUpdate");
        };
        let packet_rels: Vec<i16> = packet
            .changes
            .iter()
            .map(|&entry| (entry & 0xfff) as i16)
            .collect();
        let set_rels: Vec<i16> = set.iter().collect();
        assert_eq!(packet_rels, set_rels);
    }
}
