//! Live Voxy-style octree pipeline: ingest (G1) -> mip propagation -> bakery -> 32³ greedy mesh ->
//! `render_bridge` upload queue. The server thread ingests chunk snapshots and marks sections dirty;
//! the client tick bakes block models and meshes the dirty sections into the GPU arena. Single
//! player shares this state between both sides; a remote client fills the same store from
//! `network::octree_sync`.

use crate::bakery::{
    BakeQuad, BakeRequest, BakedModel, BakedModelTable, BakedTint, BiomeTintTable, FluidKind,
    MODEL_TRANSLUCENT, SpriteError, SpritePixels, SpriteSource, default_translucent, pack_rgba,
};
use crate::gen_worker::GenOutcome;
use crate::gpu_arena::{BUCKETS, BuiltSection, MODEL_WORDS, SectionAabb};
use crate::lod::SectionPos;
use crate::mesh::{SectionQuads, mesh_octree_section};
use crate::network::octree_sync::{ClientEvent, MappingEntry, OctreeSectionDto, ServerSource};
use crate::octree::Voxel;
use crate::octree::{Face, NeighborBorders, OctreeSection, OctreeSectionPos};
use crate::octree_ingest::{
    DistantColumn, DistantSample, OctreeIngestStore, coarse_cell_covered, ingest_chunk_snapshot,
    ingest_saved_chunk,
};
use crate::render_bridge::{SectionKey, submit_built_section};
use crate::storage::{DEFAULT_OCTREE_COMPRESSION, LodIoWorker, OctreeLoaded, OctreeMapping};
use mod_api::{
    BlockKey, BlockState, ChunkSnapshot, ClientHost, Direction, Host, HostBlockStates, PlayerRef,
    ServerHost, TerrainColumn,
};
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::{LazyLock, Mutex};

/// Block models baked per client tick (each bake reads sprite pixels on the CPU).
const BAKES_PER_TICK: usize = 64;
/// Maximum dirty sections handed off to the background mesher thread per client tick.
const MESHES_PER_TICK: usize = 16;
/// Backpressure cap on the background mesher queue so RAM stays bounded while flying fast.
const MAX_PENDING_MESH_JOBS: usize = 64;

/// Octree voxel ids: `0` is air, `n` is `states[n - 1]`; biome ids index `biomes`.
#[derive(Default)]
pub struct Mapper {
    states: Vec<BlockState>,
    names: Vec<String>,
    by_state: HashMap<BlockState, u32>,
    biomes: Vec<String>,
    by_biome: HashMap<String, u16>,
}

impl Mapper {
    fn block(&mut self, host: &dyn Host, state: BlockState) -> u32 {
        if let Some(&id) = self.by_state.get(&state) {
            return id;
        }
        let name = state.block().id(host).unwrap_or("minecraft:stone");
        let id = if matches!(
            name,
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) {
            0
        } else {
            self.states.push(state);
            self.names.push(name.to_owned());
            self.states.len() as u32
        };
        self.by_state.insert(state, id);
        id
    }

    fn biome(&mut self, key: &str) -> u16 {
        if let Some(&id) = self.by_biome.get(key) {
            return id;
        }
        let id = self.biomes.len() as u16;
        self.biomes.push(key.to_owned());
        self.by_biome.insert(key.to_owned(), id);
        id
    }

    /// The octree id of `key`'s vanilla default state (`Block.defaultBlockState`, e.g.
    /// `grass_block[snowy=false]` rather than ordinal 0 `snowy=true`); air and unknown blocks
    /// are `0`.
    fn block_key(&mut self, host: &dyn Host, key: BlockKey) -> u32 {
        match host.block_state_default(key).or_else(|| {
            host.block_states()
                .states_of(key)
                .and_then(|r| r.iter().next())
        }) {
            Some(state) => self.block(host, state),
            None => 0,
        }
    }

    /// The octree id of the block called `name`. A file or a server names blocks, not states, so
    /// a block's default state stands for all of its states.
    fn block_named(&mut self, host: &dyn Host, name: &str) -> u32 {
        match host.block_key(name) {
            Some(key) => self.block_key(host, key),
            None => 0,
        }
    }

    /// Names of the ids `section` uses, for a save or a network message.
    fn mapping_of(&self, section: &OctreeSection) -> (Vec<MappingEntry>, OctreeMapping) {
        let mut entries = Vec::new();
        let mut mapping = OctreeMapping::default();
        for voxel in section.to_rle().palette {
            let (block, biome) = (voxel.block_id(), voxel.biome_id());
            if let Some(name) = block
                .checked_sub(1)
                .and_then(|i| self.names.get(i as usize))
                && mapping.blocks.insert(block, name.clone()).is_none()
            {
                entries.push(MappingEntry {
                    kind: 0,
                    id: block,
                    name: name.clone(),
                });
            }
            if let Some(name) = self.biomes.get(biome as usize)
                && mapping.biomes.insert(biome, name.clone()).is_none()
            {
                entries.push(MappingEntry {
                    kind: 1,
                    id: u32::from(biome),
                    name: name.clone(),
                });
            }
        }
        (entries, mapping)
    }

    /// Translate a section whose ids come from another mapping (a file, a server) into this
    /// session's ids by name.
    fn remap(
        &mut self,
        host: &dyn Host,
        section: &OctreeSection,
        blocks: &BTreeMap<u32, String>,
        biomes: &BTreeMap<u16, String>,
    ) -> OctreeSection {
        let mut block_ids: HashMap<u32, u32> = HashMap::new();
        let mut biome_ids: HashMap<u16, u16> = HashMap::new();
        let dense: Vec<Voxel> = section
            .to_dense()
            .into_iter()
            .map(|v| {
                let block = match v.block_id() {
                    0 => 0,
                    id => *block_ids.entry(id).or_insert_with(|| {
                        blocks.get(&id).map_or(0, |n| self.block_named(host, n))
                    }),
                };
                let biome = *biome_ids
                    .entry(v.biome_id())
                    .or_insert_with(|| biomes.get(&v.biome_id()).map_or(0, |n| self.biome(n)));
                if block == 0 {
                    Voxel::air_with_light(v.sky_light(), v.block_light())
                } else {
                    Voxel::new(block, biome, v.sky_light(), v.block_light())
                }
            })
            .collect();
        let mut out = OctreeSection::from_dense(section.pos, &dense);
        out.revision = section.revision;
        out
    }

    /// `Mapper.getBlockStateOpacity`: translucent blocks let light through, the rest block it.
    fn opacity(&self, id: u32) -> u8 {
        match id.checked_sub(1).and_then(|i| self.names.get(i as usize)) {
            Some(name) if default_translucent(name) => 1,
            Some(_) => 15,
            None => 0,
        }
    }
}

/// Compact immutable snapshot of `ModelMeta` by block id, shared with the background mesher
/// thread so meshing never blocks the main render thread or holds `PIPELINE`.
#[derive(Default)]
struct MetaTable {
    metas: Vec<crate::bakery::ModelMeta>,
    water_model_id: Option<u32>,
}

impl crate::bakery::ModelLookup for MetaTable {
    fn meta(&self, block_id: u32) -> crate::bakery::ModelMeta {
        self.metas
            .get(block_id as usize)
            .copied()
            .unwrap_or(crate::bakery::ModelMeta::EMPTY)
    }

    fn water_model_id(&self) -> Option<u32> {
        self.water_model_id
    }
}

/// Meshing pool size matching the old engine LOD (`lod.rs:70`, `meshing_threads(cores)`): half
/// the cores minus the sampling share `(cores / 4).clamp(1, 8)` and one coordinator slot, clamped
/// to `1..=16` (1 thread on ≤ 8 cores, 3 on 16 cores). Accounted for inside `gen_worker`'s preset
/// budget so total far-terrain threads stay within half the cores at `Balanced`.
pub fn meshing_threads(cores: usize) -> usize {
    let sampling = (cores / 4).clamp(1, 8);
    (cores / 2).saturating_sub(sampling + 1).clamp(1, 16)
}

/// Priority for mesh dispatch and worker pop: nearest 64-block horizontal band first, then
/// coarsest detail level first within each band, then newer epoch first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeshPriority {
    band: u32,
    detail: u8,
    epoch: u64,
}

impl MeshPriority {
    fn for_section(pos: OctreeSectionPos, camera: [f64; 3], epoch: u64) -> Self {
        let dist = crate::kept::horizontal_min_dist_sq(pos, camera[0], camera[2]).sqrt();
        let band = (dist / 64.0).floor().clamp(0.0, u32::MAX as f64) as u32;
        Self {
            band,
            detail: pos.detail,
            epoch,
        }
    }
}

impl Ord for MeshPriority {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Max-heap (`BinaryHeap`): smaller `band` is higher priority; within a band, larger
        // `detail` (coarser) is higher priority; then newer `epoch`.
        other
            .band
            .cmp(&self.band)
            .then_with(|| self.detail.cmp(&other.detail))
            .then_with(|| self.epoch.cmp(&other.epoch))
    }
}

impl PartialOrd for MeshPriority {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

struct MeshJob {
    dim_id: u32,
    dim: String,
    pos: OctreeSectionPos,
    epoch: u64,
    priority: MeshPriority,
    section: OctreeSection,
    complete: bool,
    borders: NeighborBorders,
    metas: Arc<MetaTable>,
}

impl PartialEq for MeshJob {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
    }
}

impl Eq for MeshJob {}

impl Ord for MeshJob {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority.cmp(&other.priority)
    }
}

impl PartialOrd for MeshJob {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct DispatchedMeshes {
    empty_submissions: Vec<(SectionKey, BuiltSection)>,
    jobs: Vec<MeshJob>,
}

type MeshDone = (String, OctreeSectionPos, u64, BuiltSection);

impl MeshJob {
    fn build(self) -> MeshDone {
        let quads = mesh_octree_section(&self.section, &self.borders, &*self.metas);
        (
            self.dim,
            self.pos,
            self.epoch,
            built_section(&quads, self.complete),
        )
    }
}

struct MeshWorker {
    queue: Arc<(
        Mutex<std::collections::BinaryHeap<MeshJob>>,
        std::sync::Condvar,
    )>,
    dim_ids: Mutex<HashMap<String, u32>>,
    /// Latest queued epoch per `(dim_id, pos)` so workers skip cancelled/superseded jobs before
    /// spending CPU meshing them, pruned on completion to keep memory bounded.
    latest_epoch: Arc<Mutex<HashMap<(u32, OctreeSectionPos), u64>>>,
    done: Arc<Mutex<Vec<MeshDone>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl MeshWorker {
    fn new() -> Self {
        let queue = Arc::new((
            Mutex::new(std::collections::BinaryHeap::<MeshJob>::new()),
            std::sync::Condvar::new(),
        ));
        let latest_epoch = Arc::new(Mutex::new(HashMap::<(u32, OctreeSectionPos), u64>::new()));
        let done = Arc::new(Mutex::new(Vec::<MeshDone>::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let threads = meshing_threads(crate::gen_worker::logical_cpus());
        for idx in 0..threads {
            let q_bg = Arc::clone(&queue);
            let e_bg = Arc::clone(&latest_epoch);
            let d_bg = Arc::clone(&done);
            let s_bg = Arc::clone(&stop);
            let _ = std::thread::Builder::new()
                .name(format!("ds-mesher-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*q_bg;
                            let mut q = lock.lock().unwrap();
                            while q.is_empty() && !s_bg.load(std::sync::atomic::Ordering::Acquire) {
                                q = cv.wait(q).unwrap();
                            }
                            if s_bg.load(std::sync::atomic::Ordering::Acquire) {
                                return;
                            }
                            q.pop().unwrap()
                        };
                        let key = (job.dim_id, job.pos);
                        let current = e_bg.lock().unwrap().get(&key).copied();
                        if current != Some(job.epoch) {
                            continue;
                        }
                        let epoch = job.epoch;
                        let done = job.build();
                        {
                            let mut map = e_bg.lock().unwrap();
                            if map.get(&key) == Some(&epoch) {
                                map.remove(&key);
                            }
                        }
                        d_bg.lock().unwrap().push(done);
                    }
                });
        }
        Self {
            queue,
            dim_ids: Mutex::new(HashMap::new()),
            latest_epoch,
            done,
            stop,
        }
    }

    fn dim_id(&self, dim: &str) -> u32 {
        let mut ids = self.dim_ids.lock().unwrap();
        if let Some(&id) = ids.get(dim) {
            return id;
        }
        let next = ids.len() as u32;
        ids.insert(dim.to_owned(), next);
        next
    }

    fn pending_len(&self) -> usize {
        self.queue.0.lock().unwrap().len()
    }

    fn push(&self, mut job: MeshJob) {
        let dim_id = self.dim_id(&job.dim);
        job.dim_id = dim_id;
        self.latest_epoch
            .lock()
            .unwrap()
            .insert((dim_id, job.pos), job.epoch);
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().push(job);
        cv.notify_one();
    }

    fn clear_dim(&self, dim: &str) {
        if let Some(&dim_id) = self.dim_ids.lock().unwrap().get(dim) {
            self.latest_epoch
                .lock()
                .unwrap()
                .retain(|&(d, _), _| d != dim_id);
        }
        self.queue.0.lock().unwrap().retain(|j| j.dim != dim);
        self.done.lock().unwrap().retain(|(d, _, _, _)| d != dim);
    }

    fn clear_all(&self) {
        self.latest_epoch.lock().unwrap().clear();
        self.queue.0.lock().unwrap().clear();
        self.done.lock().unwrap().clear();
    }

    fn drain_done(&self) -> Vec<MeshDone> {
        std::mem::take(&mut *self.done.lock().unwrap())
    }
}

impl Drop for MeshWorker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.queue.1.notify_all();
    }
}

static MESH_WORKER: LazyLock<MeshWorker> = LazyLock::new(MeshWorker::new);

#[derive(Default)]
struct Pipeline {
    stores: HashMap<String, OctreeIngestStore>,
    mapper: Mapper,
    models: BakedModelTable,
    meta_snapshot: Arc<MetaTable>,
    baked: usize,
    /// `(dimension, mapper.biomes.len())` last uploaded to `BiomeTintBuffer`.
    uploaded_biomes: Option<(String, usize)>,
    models_dirty: bool,
    dirty: HashMap<String, VecDeque<OctreeSectionPos>>,
    queued: HashMap<String, HashSet<OctreeSectionPos>>,
    /// Monotonic epoch per `(dim, pos)` so stale off-thread mesh results are dropped before upload.
    next_epoch: u64,
    section_epoch: HashMap<(String, OctreeSectionPos), u64>,
    /// Sections meshed with border inputs, including empty results. Changes to adjacent
    /// sections can expose faces and invalidate a previously empty mesh.
    meshed: HashMap<String, HashSet<OctreeSectionPos>>,
    /// Sections changed since their last save.
    unsaved: HashMap<String, HashSet<OctreeSectionPos>>,
    /// Sections already asked of disk or of the server, per dimension.
    requested: HashMap<String, HashSet<OctreeSectionPos>>,
    /// Bounded RLE cache of sections evicted beyond render distance, restored coarsest-first.
    kept: HashMap<String, crate::kept::KeptSections>,
}

static PIPELINE: LazyLock<Mutex<Pipeline>> = LazyLock::new(Default::default);

impl Pipeline {
    fn clear_dimension(&mut self, dim: &str) {
        self.stores.remove(dim);
        self.forget_gpu_residency(dim);
        self.unsaved.remove(dim);
        self.requested.remove(dim);
        self.kept.remove(dim);
    }

    fn forget_gpu_residency(&mut self, dim: &str) {
        self.dirty.remove(dim);
        self.queued.remove(dim);
        self.meshed.remove(dim);
        // Keep next_epoch so a job already popped by the worker cannot match on return.
        self.section_epoch.retain(|(d, _), _| d != dim);
    }

    fn clear_all(&mut self) {
        self.stores.clear();
        self.dirty.clear();
        self.queued.clear();
        self.section_epoch.clear();
        self.meshed.clear();
        self.unsaved.clear();
        self.requested.clear();
        self.kept.clear();
        self.uploaded_biomes = None;
        // Keep next_epoch so a mesh still in flight cannot match a reopened world's section.
    }

    fn flush_saves(&mut self, io: &LodIoWorker, world_dir: &Path, limit: usize) -> usize {
        let mut queued = 0;
        for (dim, set) in self.unsaved.iter_mut() {
            let Some(store) = self.stores.get(dim) else {
                set.clear();
                continue;
            };
            while queued < limit {
                let Some(&pos) = set.iter().next() else { break };
                set.remove(&pos);
                let complete = store.is_section_complete(pos);
                let (section, mapping) = match store.section(pos) {
                    Some(section) => (section.clone(), self.mapper.mapping_of(section).1),
                    None if complete => (OctreeSection::new(pos), OctreeMapping::default()),
                    None => continue,
                };
                io.save_octree_section(
                    world_dir.to_owned(),
                    dim.clone(),
                    section,
                    mapping,
                    complete,
                );
                queued += 1;
            }
        }
        queued
    }

    /// Collect up to `budget` unrequested octree disk loads in desired-leaf order, probing
    /// missing leaves and their coarser ancestor chain through `MAX_OCTREE_DETAIL` so saved
    /// coarser sections survive movement or quality increases. Advance `cursor` only after
    /// every cell and ancestor probe of the current leaf is stored or requested.
    #[cfg(test)]
    fn collect_stored_requests_for_leaves(
        &mut self,
        dim: &str,
        leaves: &[SectionPos],
        cursor: &mut usize,
        budget: usize,
    ) -> Vec<OctreeSectionPos> {
        self.collect_stored_requests_for_leaves_filtered(dim, leaves, cursor, budget, |_| true)
    }

    fn collect_stored_requests_for_leaves_filtered(
        &mut self,
        dim: &str,
        leaves: &[SectionPos],
        cursor: &mut usize,
        budget: usize,
        mut region_exists: impl FnMut(OctreeSectionPos) -> bool,
    ) -> Vec<OctreeSectionPos> {
        if budget == 0 || *cursor >= leaves.len() {
            return Vec::new();
        }
        const Y_SECTIONS: std::ops::RangeInclusive<i32> = -2..=9;
        let requested = self.requested.entry(dim.to_owned()).or_default();
        let store = self.stores.get(dim);
        let mut out = Vec::new();
        while let Some(leaf) = leaves.get(*cursor) {
            let level = leaf.detail.min(crate::octree::MAX_OCTREE_DETAIL);
            let span = 2i32 << (leaf.detail - level);
            let (sx0, sz0) = (leaf.x * span, leaf.z * span);
            for sx in sx0..sx0 + span {
                for sz in sz0..sz0 + span {
                    for sy in (Y_SECTIONS.start() >> level)..=(Y_SECTIONS.end() >> level) {
                        let mut cur = Some(OctreeSectionPos::new(level, sx, sy, sz));
                        while let Some(candidate) = cur {
                            if store.is_some_and(|s| {
                                s.section(candidate).is_some() || s.is_section_complete(candidate)
                            }) {
                                break;
                            }
                            if !requested.contains(&candidate) {
                                if !region_exists(candidate) {
                                    requested.insert(candidate);
                                    cur = candidate.parent();
                                    continue;
                                }
                                if out.len() >= budget {
                                    return out;
                                }
                                requested.insert(candidate);
                                out.push(candidate);
                            }
                            cur = candidate.parent();
                        }
                    }
                }
            }
            *cursor += 1;
        }
        out
    }

    fn adopt_loaded_entries(
        &mut self,
        loaded: Vec<OctreeLoaded>,
        is_loaded: impl Fn(&str) -> bool,
        mut remap: impl FnMut(&mut Mapper, &OctreeSection, &OctreeMapping) -> OctreeSection,
    ) {
        for l in loaded {
            if !is_loaded(&l.dimension) {
                continue;
            }
            let section = remap(&mut self.mapper, &l.section, &l.mapping);
            let pos = section.pos;
            let store = self.stores.entry(l.dimension.clone()).or_default();
            if store.adopt_section(section, l.complete) {
                self.queue(&l.dimension, [pos]);
            }
        }
    }

    fn requeue_dimension(&mut self, dim: &str) -> usize {
        let Some(positions) = self
            .stores
            .get(dim)
            .map(OctreeIngestStore::section_positions)
        else {
            return 0;
        };
        let count = positions.len();
        self.queue(dim, positions);
        count
    }

    /// Queues every stored section of every dimension; returns how many.
    fn queue_all(&mut self) -> usize {
        let dims: Vec<String> = self.stores.keys().cloned().collect();
        dims.into_iter()
            .map(|dim| self.requeue_dimension(&dim))
            .sum()
    }

    /// The GPU arena is gone, so nothing counts as uploaded: drop residency and pre-reset worker
    /// epochs (their results are discarded), then mesh every stored section again.
    fn reset_arena_state(&mut self) -> usize {
        self.meshed.clear();
        self.section_epoch.clear();
        self.dirty.clear();
        self.queued.clear();
        self.models_dirty = true;
        self.uploaded_biomes = None;
        self.queue_all()
    }

    fn queue(&mut self, dim: &str, positions: impl IntoIterator<Item = OctreeSectionPos>) {
        let meshed = self.meshed.get(dim);
        let set = self.queued.entry(dim.to_owned()).or_default();
        let queue = self.dirty.entry(dim.to_owned()).or_default();
        let mut push = |pos: OctreeSectionPos| {
            if set.insert(pos) {
                queue.push_back(pos);
            }
        };
        for pos in positions {
            push(pos);
            // Re-mesh same-detail neighbours so touching border walls are culled or exposed.
            if let Some(live) = meshed {
                for face in Face::ALL {
                    let nb = pos.neighbor(face);
                    if live.contains(&nb) {
                        push(nb);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn dispatch_meshes(&mut self, dim: &str, pending: usize) -> DispatchedMeshes {
        self.dispatch_meshes_for_camera(dim, pending, [0.0, 64.0, 0.0])
    }

    fn dispatch_meshes_for_camera(
        &mut self,
        dim: &str,
        pending: usize,
        camera: [f64; 3],
    ) -> DispatchedMeshes {
        let mut dispatched = DispatchedMeshes::default();
        let metas = Arc::clone(&self.meta_snapshot);
        if let Some(dirty) = self.dirty.get_mut(dim)
            && dirty.len() > 1
        {
            // Partially select only the top `MESHES_PER_TICK` items in O(N) instead of sorting the
            // whole dirty queue every tick (nearest 64-block band first, coarsest first in band).
            let slice = dirty.make_contiguous();
            let cmp = |a: &OctreeSectionPos, b: &OctreeSectionPos| {
                MeshPriority::for_section(*b, camera, 0)
                    .cmp(&MeshPriority::for_section(*a, camera, 0))
            };
            let k = MESHES_PER_TICK.min(slice.len());
            if k < slice.len() {
                slice.select_nth_unstable_by(k - 1, cmp);
                slice[..k].sort_unstable_by(cmp);
            } else {
                slice.sort_unstable_by(cmp);
            }
        }
        for _ in 0..MESHES_PER_TICK {
            if pending + dispatched.jobs.len() >= MAX_PENDING_MESH_JOBS {
                break;
            }
            let Some(pos) = self.dirty.get_mut(dim).and_then(VecDeque::pop_front) else {
                break;
            };
            if let Some(set) = self.queued.get_mut(dim) {
                set.remove(&pos);
            }
            let Some(store) = self.stores.get(dim) else {
                continue;
            };
            let complete = store.is_section_complete(pos);
            let Some(terrain) = store.section(pos).filter(|s| !s.is_empty()) else {
                self.section_epoch.remove(&(dim.to_owned(), pos));
                if let Some(live) = self.meshed.get_mut(dim) {
                    live.remove(&pos);
                }
                let key = (dim.to_owned(), pos.detail, [pos.x, pos.y, pos.z]);
                // Incomplete air withdraws any previous empty proof for this position.
                dispatched
                    .empty_submissions
                    .push((key, empty_section(pos, complete)));
                continue;
            };
            let neighbors: [Option<&OctreeSection>; 6] =
                Face::ALL.map(|face| store.section(pos.neighbor(face)));
            let borders = NeighborBorders::from_neighbors(neighbors);
            let section = terrain.clone();
            self.next_epoch = self.next_epoch.wrapping_add(1);
            let epoch = self.next_epoch;
            self.section_epoch.insert((dim.to_owned(), pos), epoch);
            let priority = MeshPriority::for_section(pos, camera, epoch);
            dispatched.jobs.push(MeshJob {
                dim_id: 0,
                dim: dim.to_owned(),
                pos,
                epoch,
                priority,
                section,
                complete,
                borders,
                metas: Arc::clone(&metas),
            });
        }
        dispatched
    }

    fn apply_mesh_completions(
        &mut self,
        active_dim: Option<&str>,
        completions: Vec<MeshDone>,
        mut submit: impl FnMut(crate::render_bridge::SectionKey, BuiltSection),
    ) {
        for (done_dim, pos, epoch, built) in completions {
            if self.section_epoch.get(&(done_dim.clone(), pos)).copied() != Some(epoch) {
                continue;
            }
            if active_dim != Some(done_dim.as_str()) {
                self.section_epoch.remove(&(done_dim, pos));
                continue;
            }
            let empty = built.is_empty();
            let key = (done_dim.clone(), pos.detail, [pos.x, pos.y, pos.z]);
            submit(key, built);
            if empty {
                self.section_epoch.remove(&(done_dim.clone(), pos));
            }
            self.meshed.entry(done_dim).or_default().insert(pos);
        }
    }
}

/// Which source a snapshot came from: G1 (live chunk), G3 (saved Anvil chunk), or G4 (detached
/// full-chunk generation with trees/features).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotSource {
    Loaded,
    Saved,
    Distant,
}

/// Writes one chunk snapshot into `dim`'s store without propagating mips or queueing meshes.
/// Returns whether the chunk was accepted; the caller runs [`propagate_and_queue`] afterwards.
fn ingest_unpropagated(
    p: &mut Pipeline,
    host: &dyn ServerHost,
    dim: &str,
    chunk: [i32; 2],
    snapshot: &ChunkSnapshot,
    source: SnapshotSource,
) -> bool {
    let store = p.stores.entry(dim.to_owned()).or_default();
    let mapper = std::cell::RefCell::new(&mut p.mapper);
    match source {
        SnapshotSource::Loaded => ingest_chunk_snapshot(
            store,
            chunk,
            snapshot,
            &mut |state| mapper.borrow_mut().block(host, state),
            &mut |biome| mapper.borrow_mut().biome(biome),
        ),
        SnapshotSource::Saved => ingest_saved_chunk(
            store,
            chunk,
            snapshot,
            &mut |state| mapper.borrow_mut().block(host, state),
            &mut |biome| mapper.borrow_mut().biome(biome),
        ),
        SnapshotSource::Distant => crate::octree_ingest::ingest_chunk_culled(
            store,
            chunk,
            snapshot,
            crate::octree_ingest::IngestSource::Distant,
            dim != "minecraft:the_nether", // Cull underground only for non-Nether distant chunks.
            &mut |state| mapper.borrow_mut().block(host, state),
            &mut |biome| mapper.borrow_mut().biome(biome),
        ),
    }
}

/// Propagates every dirty section of `dim`'s store up the octree once, then marks the touched
/// sections unsaved and queues them for meshing.
fn propagate_and_queue(p: &mut Pipeline, dim: &str) {
    let mapper = &p.mapper;
    let touched = p
        .stores
        .get_mut(dim)
        .expect("store inserted by ingest")
        .propagate_dirty(&|id| mapper.opacity(id));
    p.unsaved
        .entry(dim.to_owned())
        .or_default()
        .extend(touched.iter().copied());
    p.queue(dim, touched);
}

/// Ingest one chunk snapshot into `dim`'s octree store (server thread) and queue the touched
/// sections for meshing. Returns whether the chunk was accepted (a higher-priority source owns it
/// otherwise).
pub fn ingest_chunk(
    host: &dyn ServerHost,
    dim: &str,
    chunk: [i32; 2],
    snapshot: &ChunkSnapshot,
    source: SnapshotSource,
) -> bool {
    let mut guard = PIPELINE.lock().unwrap();
    let p = &mut *guard;
    let accepted = ingest_unpropagated(p, host, dim, chunk, snapshot, source);
    if accepted {
        propagate_and_queue(p, dim);
    }
    accepted
}

/// Ingest several chunk snapshots (one finished distant job) under a single `PIPELINE` lock and
/// run `propagate_dirty` once for all accepted chunks instead of once per chunk. Returns how many
/// chunks were accepted.
pub fn ingest_chunks_batch(
    host: &dyn ServerHost,
    dim: &str,
    chunks: &[([i32; 2], &ChunkSnapshot)],
    source: SnapshotSource,
) -> usize {
    let mut guard = PIPELINE.lock().unwrap();
    let p = &mut *guard;
    let mut accepted = 0;
    for &(chunk, snapshot) in chunks {
        if ingest_unpropagated(p, host, dim, chunk, snapshot, source) {
            accepted += 1;
        }
    }
    if accepted > 0 {
        propagate_and_queue(p, dim);
    }
    accepted
}

/// Drops every section of `dim` (level unload).
pub fn clear_dimension(dim: &str) {
    let mut p = PIPELINE.lock().unwrap();
    p.clear_dimension(dim);
    MESH_WORKER.clear_dim(dim);
}

/// Retires a departing client's meshes while keeping the integrated server's octree and disk state.
pub fn forget_gpu_residency(dim: &str) {
    let mut p = PIPELINE.lock().unwrap();
    p.forget_gpu_residency(dim);
    MESH_WORKER.clear_dim(dim);
}

/// Queues the entering dimension's retained sections for upload; returns how many.
pub fn requeue_dimension(dim: &str) -> usize {
    PIPELINE.lock().unwrap().requeue_dimension(dim)
}

/// Drops the closed world's sections, player positions and queued mesh work.
pub fn clear_all() {
    {
        let mut p = PIPELINE.lock().unwrap();
        p.clear_all();
        MESH_WORKER.clear_all();
    }
    PLAYER_XZ.lock().unwrap().clear();
}

/// A resource reload, shader-pack change or `/ds remesh` invalidates every baked model: bake them
/// all again and mesh everything once the models exist. Returns how many sections were queued.
pub fn invalidate_models() -> usize {
    let mut p = PIPELINE.lock().unwrap();
    p.models.clear();
    p.baked = 0;
    p.models_dirty = true;
    p.queue_all()
}

/// The GPU arena was lost and its sections are gone: forget what was uploaded and mesh every
/// stored section again. Returns how many sections were queued.
pub(crate) fn reset_arena_state() -> usize {
    PIPELINE.lock().unwrap().reset_arena_state()
}

/// A new arena has empty model, tint and atlas tables: send them again without re-baking.
pub(crate) fn mark_models_dirty() {
    PIPELINE.lock().unwrap().models_dirty = true;
}

const fn face_of(direction: Direction) -> Face {
    match direction {
        Direction::Down => Face::NegY,
        Direction::Up => Face::PosY,
        Direction::North => Face::NegZ,
        Direction::South => Face::PosZ,
        Direction::West => Face::NegX,
        Direction::East => Face::PosX,
    }
}

/// `RenderAssets::atlas_sprite_pixels` behind the bakery's by-name sprite lookup.
struct AtlasSprites<'a> {
    host: &'a dyn ClientHost,
}

impl SpriteSource for AtlasSprites<'_> {
    fn sprite_pixels(&self, sprite: &str) -> Result<SpritePixels, SpriteError> {
        let sprite_ref = self
            .host
            .texture_sprites(&[sprite])
            .pop()
            .flatten()
            .ok_or(SpriteError::NoSuchSprite)?;
        let pixels = self
            .host
            .render_assets()
            .atlas_sprite_pixels(sprite_ref)
            .map_err(|_| SpriteError::NoSuchSprite)?;
        Ok(SpritePixels {
            width: pixels.width,
            height: pixels.height,
            rgba: pixels.rgba,
        })
    }
}

fn bake_request(
    host: &dyn ClientHost,
    block_id: u32,
    name: &str,
    state: BlockState,
) -> BakeRequest {
    let assets = host.render_assets();
    let fluid = match name {
        "minecraft:water" => Some(FluidKind::Water),
        "minecraft:lava" => Some(FluidKind::Lava),
        _ => None,
    };
    let mut quads = Vec::new();
    let mut light_emission = 0;
    if fluid.is_none()
        && let Some(key) = assets
            .block_state_models(state)
            .ok()
            .and_then(|keys| keys.iter().next())
        && let Ok(view) = assets.baked_model(key)
    {
        for q in view.quads() {
            light_emission = light_emission.max(q.light_emission);
            quads.push(BakeQuad {
                positions: *q.positions,
                uvs: *q.uvs,
                sprite: q.sprite.to_owned(),
                facing: face_of(q.facing),
                tint_index: q.tint_index,
            });
        }
    }
    BakeRequest {
        block_id,
        name: name.to_owned(),
        quads,
        fluid,
        translucent: default_translucent(name),
        mc_entity: assets.shader_pack_block_id(state),
        light_emission,
    }
}

/// Side of the baked face atlas: one 1024² dynamic texture (the mod's whole 4 MiB budget).
pub const ATLAS_SIDE: usize = 1024;
/// Texels per face side (`bakery::FACE_GRID`).
const TILE: usize = crate::bakery::FACE_GRID;
/// Faces the atlas holds; later models draw with the flat per-face colour (tile size 0).
const ATLAS_FACES: usize = (ATLAS_SIDE / TILE) * (ATLAS_SIDE / TILE);

/// One model as the 16 words `voxy_quads.vsh/fsh` read: `[0..6]` atlas tile origins (`x | y << 16`
/// in atlas pixels), `[6..12]` per-face average colour, `[12]` flags (bit 0 translucent, bit 1 face
/// shading, bit 2 cutout, bits 4..8 tint kind), `[13]` constant tint, `[14]` tile size
/// (`w | h << 16`, 0 = flat colour), `[15]` block light emission. Faces of model `index` are
/// painted into `atlas` (RGBA8, `ATLAS_SIDE²`) when they fit.
fn model_words(index: usize, m: &BakedModel, atlas: &mut [u8]) -> [u32; MODEL_WORDS as usize] {
    let mut w = [0u32; MODEL_WORDS as usize];
    let textured = (index + 1) * 6 <= ATLAS_FACES;
    for (i, face) in m.faces.iter().enumerate() {
        w[6 + i] = pack_rgba(face.avg);
        if textured {
            let slot = index * 6 + i;
            let (tx, ty) = (
                (slot % (ATLAS_SIDE / TILE)) * TILE,
                (slot / (ATLAS_SIDE / TILE)) * TILE,
            );
            w[i] = (tx as u32) | ((ty as u32) << 16);
            for (n, texel) in face.texels.iter().enumerate() {
                let (x, y) = (tx + n % TILE, ty + n / TILE);
                let at = (y * ATLAS_SIDE + x) * 4;
                atlas[at..at + 4].copy_from_slice(&texel.to_le_bytes());
            }
        }
    }
    if textured {
        w[14] = (TILE as u32) | ((TILE as u32) << 16);
    }
    let tint_kind = match m.tint {
        BakedTint::None => 0,
        BakedTint::Grass => 1,
        BakedTint::Foliage => 2,
        BakedTint::Water => 3,
    };
    let cutout = m.faces.iter().any(|f| f.cutout);
    let mut face_tints = 0u32;
    for (i, face) in m.faces.iter().enumerate() {
        face_tints |= (u32::from(face.tint_state) & 3) << (16 + i * 2);
    }
    w[12] = u32::from(m.flags & MODEL_TRANSLUCENT != 0)
        | 2
        | (u32::from(cutout) << 2)
        | (tint_kind << 4)
        | (u32::from(m.dh_material_id & 0xF) << 8)
        | face_tints
        | (u32::from(m.flags & crate::bakery::MODEL_PACK_SKIP_PLANT != 0) << 28);
    w[15] = m.mc_entity as u32;
    w
}

/// Buckets a mesh for the arena: bucket 0 translucent, 1 double-sided (unused), `2 + face` opaque.
fn built_section(quads: &SectionQuads, complete: bool) -> BuiltSection {
    let mut by_bucket: [Vec<_>; BUCKETS] = Default::default();
    by_bucket[0] = quads.translucent.clone();
    for q in &quads.opaque {
        by_bucket[2 + q.face() as usize].push(*q);
    }
    let mut counts = [0u16; BUCKETS];
    let mut all = Vec::with_capacity(quads.quad_count() as usize);
    for (i, mut bucket) in by_bucket.into_iter().enumerate() {
        if bucket.len() > u16::MAX as usize {
            bucket.truncate(u16::MAX as usize);
        }
        counts[i] = bucket.len() as u16;
        all.extend(bucket);
    }
    let size = |i: usize| {
        quads.aabb_max[i]
            .saturating_sub(quads.aabb_min[i])
            .clamp(1, 32)
    };
    BuiltSection {
        level: quads.pos.detail,
        pos: [quads.pos.x, quads.pos.y, quads.pos.z],
        aabb: SectionAabb {
            offset: quads.aabb_min.map(|v| v.min(31)),
            size: [size(0), size(1), size(2)],
        },
        quads: all,
        counts,
        complete,
    }
}

/// Client tick: bake pending block models, upload the model and biome tables when they grew, then
/// mesh dirty sections of the active level into the GPU arena queue.
pub fn client_tick(host: &mut dyn ClientHost, active_dim: Option<&str>) {
    // Non-blocking lock: if the server thread is ingesting a distant batch, skip this tick rather
    // than stalling the main render thread.
    let Ok(mut guard) = PIPELINE.try_lock() else {
        return;
    };
    let p = &mut *guard;
    let Some(dim) = active_dim else {
        p.apply_mesh_completions(None, MESH_WORKER.drain_done(), |_, _| {});
        drop(guard);
        crate::render_bridge::upload_pending(host, None, None);
        return;
    };

    let store = p.stores.entry(dim.to_owned()).or_default();
    if store.y_bounds().is_none()
        && let Some((min_y, height)) = host.level(dim).and_then(|level| level.height(host))
    {
        store.set_y_bounds((min_y, min_y + height));
        propagate_and_queue(p, dim);
    }
    let y_bounds = p.stores[dim].y_bounds();

    let sprites = AtlasSprites { host };
    let mut baked_now = 0;
    while p.baked < p.mapper.states.len() && baked_now < BAKES_PER_TICK {
        let (state, id) = (p.mapper.states[p.baked], p.baked as u32 + 1);
        let request = bake_request(host, id, &p.mapper.names[p.baked], state);
        p.models.bake(&request, &sprites);
        p.baked += 1;
        baked_now += 1;
        p.models_dirty = true;
    }
    let tint_words_for = |host: &dyn ClientHost, biomes: &[String]| -> Vec<u32> {
        let level = host.level(dim);
        let names: Vec<&str> = biomes.iter().map(String::as_str).collect();
        BiomeTintTable::build(&names, |b| {
            level.and_then(|lv| lv.biome_effects(host, b).map(|e| e.water))
        })
        .gpu_rows()
        .iter()
        .flat_map(|t| [t.grass, t.foliage, t.water])
        .collect()
    };
    let biome_key = (dim.to_owned(), p.mapper.biomes.len());
    if p.models_dirty && p.baked == p.mapper.states.len() {
        p.models_dirty = false;
        p.uploaded_biomes = Some(biome_key);
        let mut atlas = vec![0u8; ATLAS_SIDE * ATLAS_SIDE * 4];
        let words: Vec<u32> = (0..p.models.len())
            .filter_map(|i| p.models.model(i as u32).map(|m| (i, m)))
            .flat_map(|(i, m)| model_words(i, m, &mut atlas))
            .collect();
        let tint_words = tint_words_for(host, &p.mapper.biomes);
        let mut metas = Vec::with_capacity(p.mapper.states.len() + 1);
        for id in 0..=p.mapper.states.len() {
            metas.push(p.models.meta_for(id as u32));
        }
        let water_model_id = p
            .mapper
            .names
            .iter()
            .position(|n| n == "minecraft:water")
            .map(|i| p.models.meta_for((i + 1) as u32).model_id)
            .filter(|&id| id != 0);
        p.meta_snapshot = Arc::new(MetaTable {
            metas,
            water_model_id,
        });
        crate::render_bridge::queue_model_tables(words, tint_words, atlas);
    } else if p.uploaded_biomes.as_ref() != Some(&biome_key) && p.baked == p.mapper.states.len() {
        p.uploaded_biomes = Some(biome_key);
        let tint_words = tint_words_for(host, &p.mapper.biomes);
        crate::render_bridge::queue_biome_tints(tint_words);
    }
    if p.baked == p.mapper.states.len() {
        let camera = host.camera().map_or([0.0, 64.0, 0.0], |c| c.position);
        p.apply_mesh_completions(Some(dim), MESH_WORKER.drain_done(), submit_built_section);
        let dispatched = p.dispatch_meshes_for_camera(dim, MESH_WORKER.pending_len(), camera);
        for (key, built) in dispatched.empty_submissions {
            submit_built_section(key, built);
        }
        for job in dispatched.jobs {
            MESH_WORKER.push(job);
        }
    }
    drop(guard);
    crate::render_bridge::upload_pending(host, active_dim, y_bounds);
}

/// Per-detail live section counts (`[d0, d1, d2, d3, d4]`) and kept-cache section count for `dim`,
/// reported in `/ds status` for fill-time and kept-cache telemetry. Returns `None` when the
/// pipeline lock is busy so callers report unknown instead of misleading zeros.
pub fn detail_section_counts(dim: &str) -> Option<([usize; 5], usize)> {
    let guard = PIPELINE.try_lock().ok()?;
    let mut by_detail = [0usize; 5];
    if let Some(store) = guard.stores.get(dim) {
        for pos in store.section_positions() {
            let idx = (pos.detail as usize).min(4);
            by_detail[idx] += 1;
        }
    }
    let kept = guard
        .kept
        .get(dim)
        .map_or(0, crate::kept::KeptSections::len);
    Some((by_detail, kept))
}

/// Evict clean out-of-range sections beyond `max_dist_blocks * 20/19 + 128` into the bounded
/// `KeptSections` cache (retiring their GPU arena slots), and restore any kept sections that are
/// back in range **coarsest detail level first** when the mesh worker backlog is low.
pub fn maintain_kept_and_bring_back(
    dim: &str,
    cam: [f64; 3],
    max_dist_blocks: f64,
    rd_chunks: u32,
) {
    const EVICT_PER_TICK: usize = 64;
    const BRING_BACK_PER_TICK: usize = 16;
    const BRING_BACK_BACKLOG_CAP: usize = 32;

    let evict_dist = max_dist_blocks
        * (crate::lod::SPLIT_HYSTERESIS_NUM / crate::lod::SPLIT_HYSTERESIS_DEN)
        + 128.0;

    let mut retire_gpu = Vec::new();
    {
        let mut guard = PIPELINE.lock().unwrap();
        let p = &mut *guard;

        // 1. Evict clean out-of-range sections from `OctreeIngestStore` into `KeptSections`.
        let evicted = if let Some(store) = p.stores.get_mut(dim) {
            let unsaved = p.unsaved.get(dim);
            store.take_evictable_out_of_range(cam[0], cam[2], evict_dist, EVICT_PER_TICK, |pos| {
                unsaved.is_some_and(|u| u.contains(&pos))
            })
        } else {
            Vec::new()
        };
        if !evicted.is_empty() {
            let kept = p.kept.entry(dim.to_owned()).or_default();
            kept.fit_to_render_distance(rd_chunks);
            for (section, complete) in evicted {
                let pos = section.pos;
                kept.keep(&section, complete);
                if let Some(m) = p.meshed.get_mut(dim) {
                    m.remove(&pos);
                }
                if let Some(r) = p.requested.get_mut(dim) {
                    r.remove(&pos);
                }
                p.next_epoch = p.next_epoch.wrapping_add(1);
                p.section_epoch.insert((dim.to_owned(), pos), p.next_epoch);
                retire_gpu.push(pos);
            }
            kept.trim();
        } else if let Some(kept) = p.kept.get_mut(dim) {
            kept.fit_to_render_distance(rd_chunks);
            if kept.trim_due() {
                kept.trim();
            }
        }

        // 2. Bring back in-range kept sections coarsest-first when mesh backlog is low.
        if MESH_WORKER.pending_len() <= BRING_BACK_BACKLOG_CAP
            && let Some(kept) = p.kept.get_mut(dim)
        {
            let returning =
                kept.take_coarsest_in_range(cam[0], cam[2], max_dist_blocks, BRING_BACK_PER_TICK);
            if !returning.is_empty() {
                let mut adopted = Vec::with_capacity(returning.len());
                {
                    let store = p.stores.entry(dim.to_owned()).or_default();
                    for (section, complete) in returning {
                        let pos = section.pos;
                        if store.adopt_section(section, complete) {
                            adopted.push(pos);
                        }
                    }
                }
                if !adopted.is_empty() {
                    p.queue(dim, adopted);
                }
            }
        }
    }

    for pos in retire_gpu {
        submit_built_section(
            (dim.to_owned(), pos.detail, [pos.x, pos.y, pos.z]),
            empty_section(pos, false),
        );
    }
}

fn empty_section(pos: OctreeSectionPos, complete: bool) -> BuiltSection {
    BuiltSection {
        level: pos.detail,
        pos: [pos.x, pos.y, pos.z],
        aabb: SectionAabb::FULL,
        quads: Vec::new(),
        counts: [0; BUCKETS],
        complete,
    }
}

/// Whether a finished job leaves more schedulable work at its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DistantCoverage {
    Complete,
    /// At least one column has no surface sample or usable authoritative reduction.
    Unavailable,
    Incomplete,
}

impl Pipeline {
    fn ingest_coarse_job<'a, B>(
        &mut self,
        dim: &str,
        pos: SectionPos,
        columns: impl IntoIterator<Item = DistantSample<'a, B>>,
        materials: (u32, u32),
        outcome: GenOutcome,
        mut resolve_block: impl FnMut(&mut Mapper, B) -> u32,
    ) -> DistantCoverage {
        let store = self.stores.entry(dim.to_owned()).or_default();
        let coverage =
            (pos.detail <= crate::octree::MAX_OCTREE_DETAIL).then(|| store.coarse_coverage(pos));
        // Disk adoption or live ingestion may have covered cells since dispatch.
        let columns = columns.into_iter().filter(|column| {
            coverage.as_ref().is_none_or(|bits| {
                let (x, z) = match column {
                    DistantSample::Surface(col) => (col.x, col.z),
                    DistantSample::NoSurface(x, z) => (*x, *z),
                };
                let (cx, cz) = pos.local_cell(x, z);
                !coarse_cell_covered(bits, cx, cz)
            })
        });
        let mapper = std::cell::RefCell::new(&mut self.mapper);
        let unavailable = store.ingest_coarse_columns(
            pos.detail,
            columns,
            materials,
            &mut |key| resolve_block(&mut mapper.borrow_mut(), key),
            &mut |name| mapper.borrow_mut().biome(name),
            &|id| mapper.borrow().opacity(id),
        );
        let complete = coverage.is_none() || store.coarse_coverage(pos) == [[u64::MAX; 16]; 4];
        if !complete && unavailable && outcome == GenOutcome::Complete {
            store.mark_coarse_target_unavailable(pos);
        }
        propagate_and_queue(self, dim);
        if complete {
            DistantCoverage::Complete
        } else if unavailable {
            DistantCoverage::Unavailable
        } else {
            DistantCoverage::Incomplete
        }
    }
}

pub(crate) fn pick_distant_target(
    dim: &str,
    cache: &mut crate::render_bridge::DesiredCache,
    legacy: &crate::lod::DimensionLodStore,
    custom: Option<(
        &Arc<dyn crate::api::LodWorldGenerator>,
        std::ops::RangeInclusive<u8>,
    )>,
    in_flight: &HashSet<SectionPos>,
    disk_probed_limit: usize,
) -> Option<(SectionPos, crate::DistantTarget)> {
    let p = PIPELINE.lock().unwrap();
    crate::pick_distant_target_within(
        cache,
        legacy,
        custom,
        in_flight,
        p.stores.get(dim),
        disk_probed_limit,
    )
}

pub(crate) fn invalidate_coarse_target(dim: &str, pos: SectionPos) {
    if let Some(store) = PIPELINE.lock().unwrap().stores.get_mut(dim) {
        store.invalidate_coarse_target(pos);
    }
}

pub(crate) fn set_y_bounds(dim: &str, bounds: (i32, i32)) {
    let mut p = PIPELINE.lock().unwrap();
    let store = p.stores.entry(dim.to_owned()).or_default();
    if store.y_bounds().is_none() {
        store.set_y_bounds(bounds);
        propagate_and_queue(&mut p, dim);
    }
}

/// G4: ingest the returned prefix of one finished distant-generation job. Each cell covers
/// `2^detail` blocks and maps to one octree voxel at that detail.
pub(crate) fn ingest_distant(
    host: &dyn ServerHost,
    dim: &str,
    pos: SectionPos,
    cells: &[(usize, usize)],
    samples: &[Option<TerrainColumn>],
    outcome: GenOutcome,
) -> DistantCoverage {
    // Detail 0 retains its existing snapshot/surface scheduler and completion behavior.
    if pos.detail == 0 && !samples.iter().any(Option::is_some) {
        return DistantCoverage::Complete;
    }

    let mut guard = PIPELINE.lock().unwrap();
    let p = &mut *guard;
    let origin = pos.block_origin();
    let step = pos.cell_size();
    let columns = cells.iter().zip(samples).map(|(&(cx, cz), sample)| {
        let x = origin.0 + cx as i32 * step;
        let z = origin.1 + cz as i32 * step;
        match sample {
            Some(col) => DistantSample::Surface(DistantColumn {
                x,
                z,
                height: col.height,
                water: col.water,
                block: col.block,
                biome: &col.biome,
            }),
            None => DistantSample::NoSurface(x, z),
        }
    });
    let water = p.mapper.block_named(host, "minecraft:water");
    let stone = p.mapper.block_named(host, "minecraft:stone");
    let store = p.stores.entry(dim.to_owned()).or_default();
    if store.y_bounds().is_none()
        && let Some((min_y, height)) = host.level(dim).and_then(|level| level.height(host))
    {
        store.set_y_bounds((min_y, min_y + height));
    }
    if pos.detail > 0 {
        return p.ingest_coarse_job(dim, pos, columns, (water, stone), outcome, |mapper, key| {
            mapper.block_key(host, key)
        });
    }

    let columns: Vec<_> = columns
        .filter_map(|column| match column {
            DistantSample::Surface(col) => Some(col),
            DistantSample::NoSurface(..) => None,
        })
        .collect();
    let mapper = std::cell::RefCell::new(&mut p.mapper);
    crate::octree_ingest::ingest_distant_columns(
        store,
        &columns,
        water,
        stone,
        &mut |key| mapper.borrow_mut().block_key(host, key),
        &mut |name| mapper.borrow_mut().biome(name),
    );
    propagate_and_queue(p, dim);
    DistantCoverage::Complete
}

/// Hand up to `limit` changed sections of every dimension to the I/O worker (it coalesces newer
/// saves of one section). Returns how many were queued.
pub fn flush_saves(io: &LodIoWorker, world_dir: &Path, limit: usize) -> usize {
    PIPELINE.lock().unwrap().flush_saves(io, world_dir, limit)
}

/// Ask disk for stored octree sections covering the desired leaves across the full configured
/// render distance, paced by `cursor` and bounded by `budget`.
pub fn request_stored_sections_for_leaves(
    io: &LodIoWorker,
    world_dir: &Path,
    dim: &str,
    leaves: &[SectionPos],
    cursor: &mut usize,
    budget: usize,
) -> usize {
    if budget == 0 {
        return 0;
    }
    let mut region_exists_cache: HashMap<std::path::PathBuf, bool> = HashMap::new();
    let positions = PIPELINE
        .lock()
        .unwrap()
        .collect_stored_requests_for_leaves_filtered(dim, leaves, cursor, budget, |pos| {
            let path = crate::storage::octree_region_path(world_dir, dim, pos);
            *region_exists_cache
                .entry(path)
                .or_insert_with_key(|p| p.exists())
        });
    let count = positions.len();
    for pos in positions {
        io.load_octree_section(world_dir.to_owned(), dim.to_owned(), pos);
    }
    count
}

/// Adopt sections the I/O worker finished loading, translating their ids to this session's.
pub fn adopt_loaded(host: &dyn ServerHost, io: &LodIoWorker) {
    let loaded = io.drain_octree_responses();
    if loaded.is_empty() {
        return;
    }
    PIPELINE.lock().unwrap().adopt_loaded_entries(
        loaded,
        |dim| host.level(dim).is_some(),
        |mapper, section, mapping| mapper.remap(host, section, &mapping.blocks, &mapping.biomes),
    );
}

/// Client side of `octree_sync`: adopt what the server sent and ask for sections around `center`
/// that the store lacks (at most `budget` new requests; a cached timestamp is not tracked).
pub fn client_sync(
    host: &mut dyn ClientHost,
    dim: &str,
    center: [f64; 3],
    radius: i32,
    budget: usize,
) {
    let events = crate::network::octree_sync::drain_client_events();
    {
        let mut guard = PIPELINE.lock().unwrap();
        let p = &mut *guard;
        for event in events {
            let (level, section, mapping) = match event {
                ClientEvent::Section {
                    level,
                    section,
                    mapping,
                }
                | ClientEvent::PartialUpdate {
                    level,
                    section,
                    mapping,
                } => (level, section, mapping),
                ClientEvent::Lost { level, pos } | ClientEvent::Failed { level, pos, .. } => {
                    // Ask again later.
                    if let Some(r) = p.requested.get_mut(&level) {
                        r.remove(&pos);
                    }
                    continue;
                }
                ClientEvent::Config(_) | ClientEvent::UpToDate { .. } => continue,
            };
            let blocks = mapping
                .iter()
                .filter(|e| e.kind == 0)
                .map(|e| (e.id, e.name.clone()))
                .collect();
            let biomes = mapping
                .iter()
                .filter(|e| e.kind == 1)
                .map(|e| (e.id as u16, e.name.clone()))
                .collect();
            let section = p.mapper.remap(host, &section, &blocks, &biomes);
            let pos = section.pos;
            let store = p.stores.entry(level.clone()).or_default();
            // A newer server copy replaces ours.
            store.replace_section(section);
            p.queue(&level, [pos]);
        }
    }
    let mut want = Vec::new();
    {
        let mut guard = PIPELINE.lock().unwrap();
        let p = &mut *guard;
        let requested = p.requested.entry(dim.to_owned()).or_default();
        let store = p.stores.get(dim);
        let edge = crate::octree::SECTION_EDGE as f64;
        let (cx, cz) = (
            (center[0] / edge).floor() as i32,
            (center[2] / edge).floor() as i32,
        );
        'scan: for sx in cx - radius..=cx + radius {
            for sz in cz - radius..=cz + radius {
                for sy in -2..=9 {
                    let pos = OctreeSectionPos::new(0, sx, sy, sz);
                    if store.is_some_and(|s| s.section(pos).is_some()) || !requested.insert(pos) {
                        continue;
                    }
                    want.push(pos);
                    if want.len() >= budget {
                        break 'scan;
                    }
                }
            }
        }
    }
    for pos in want {
        crate::network::octree_sync::client_send_request(host, dim, pos, None);
    }
}

static PLAYER_XZ: Mutex<Vec<(PlayerRef, (i32, i32))>> = Mutex::new(Vec::new());

/// The server tick records where each player is, for the sync distance checks.
pub fn set_player_positions(positions: Vec<(PlayerRef, (i32, i32))>) {
    *PLAYER_XZ.lock().unwrap() = positions;
}

/// What `octree_sync` serves from: the pipeline's own sections, named by block and biome.
struct PipelineSource;

impl ServerSource<PlayerRef> for PipelineSource {
    fn section_timestamp(&self, level: &str, pos: OctreeSectionPos) -> Option<i64> {
        let p = PIPELINE.lock().unwrap();
        p.stores.get(level)?.section(pos).map(|s| s.revision as i64)
    }

    fn section_dto(&self, level: &str, pos: OctreeSectionPos) -> Option<OctreeSectionDto> {
        let p = PIPELINE.lock().unwrap();
        let section = p.stores.get(level)?.section(pos)?;
        let (entries, _) = p.mapper.mapping_of(section);
        OctreeSectionDto::from_section(section, &entries, DEFAULT_OCTREE_COMPRESSION, 0).ok()
    }

    fn player_block_xz(&self, player: PlayerRef) -> Option<(i32, i32)> {
        PLAYER_XZ
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == player)
            .map(|(_, xz)| *xz)
    }
}

/// Serve octree sections to connected players (call once when the server starts).
pub fn install_sync_source() {
    crate::network::octree_sync::install_server_source(Arc::new(PipelineSource));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DhConfig;
    use crate::gpu_arena::{GpuNode, test_node_tree, unpack_section_pos};
    use crate::lod::{DimensionLodStore, SECTION_SIZE};
    use crate::octree::MAX_OCTREE_DETAIL;
    use crate::octree_ingest::{ChunkVoxelSource, IngestSource};

    struct FixtureChunk {
        sections: usize,
        bottom_block: u32,
        edit_at_origin: Option<u32>,
    }

    impl ChunkVoxelSource for FixtureChunk {
        type Block = u32;

        fn min_y(&self) -> i32 {
            0
        }
        fn section_count(&self) -> usize {
            self.sections
        }
        fn section_uniform_block(&self, index: usize) -> Option<u32> {
            match index {
                0 if self.edit_at_origin.is_some() => None,
                0 => Some(self.bottom_block),
                _ => Some(0),
            }
        }
        fn block(&self, x: usize, y: i32, z: usize) -> Option<u32> {
            Some(if (x, y, z) == (0, 0, 0) {
                self.edit_at_origin.unwrap_or(self.bottom_block)
            } else {
                self.bottom_block
            })
        }
        fn biome(&self, _: usize, _: i32, _: usize) -> Option<&str> {
            None
        }
        fn light(&self, _: usize, _: i32, _: usize) -> (u8, u8) {
            (15, 0)
        }
    }

    fn coarse_job_columns(leaf: SectionPos) -> Vec<DistantColumn<'static, u32>> {
        let (x, z) = leaf.block_origin();
        let step = leaf.cell_size();
        (0..SECTION_SIZE as i32)
            .flat_map(|cz| {
                (0..SECTION_SIZE as i32).map(move |cx| DistantColumn {
                    x: x + cx * step,
                    z: z + cz * step,
                    height: 6,
                    water: None,
                    block: 1,
                    biome: "minecraft:plains",
                })
            })
            .collect()
    }

    fn fixture_node(nodes: &[GpuNode], pos: OctreeSectionPos) -> &GpuNode {
        nodes
            .iter()
            .find(|n| unpack_section_pos([n.pos0, n.pos1]) == (pos.detail, [pos.x, pos.y, pos.z]))
            .unwrap()
    }

    #[test]
    fn leaf_disk_reload_covers_full_render_distance_with_cursor_and_backpressure() {
        let dim = "minecraft:overworld";
        let mut leaves =
            DimensionLodStore::desired_sections_coarse_to_fine(0.0, 0.0, DhConfig::default());
        leaves.extend([SectionPos::new(5, -3, 2), SectionPos::new(6, 3, -3)]);
        let mut p = Pipeline::default();
        let mut cursor = 0;
        assert!(
            p.collect_stored_requests_for_leaves(dim, &leaves, &mut cursor, 0)
                .is_empty()
        );
        assert_eq!(cursor, 0);
        assert!(p.requested.is_empty());

        let mut expected = HashSet::new();
        for &leaf in &leaves {
            let (x, z) = leaf.block_origin();
            let width = leaf.block_span();
            for detail in leaf.detail.min(MAX_OCTREE_DETAIL)..=MAX_OCTREE_DETAIL {
                let edge = OctreeSectionPos::new(detail, 0, 0, 0).block_span();
                for sx in x.div_euclid(edge)..=(x + width - 1).div_euclid(edge) {
                    for sz in z.div_euclid(edge)..=(z + width - 1).div_euclid(edge) {
                        for sy in (-64i32).div_euclid(edge)..=319i32.div_euclid(edge) {
                            expected.insert(OctreeSectionPos::new(detail, sx, sy, sz));
                        }
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        while cursor < leaves.len() {
            let previous = cursor;
            let batch = p.collect_stored_requests_for_leaves(dim, &leaves, &mut cursor, 20);
            assert!(batch.len() <= 20);
            assert!(cursor > previous || !batch.is_empty());
            if seen.is_empty() {
                let (x, z) = leaves[0].block_origin();
                assert_eq!(batch.len(), 20);
                assert_eq!(batch[0], OctreeSectionPos::new(0, x / 32, -2, z / 32));
                assert_eq!(cursor, 0, "the first leaf is still being drained");
            }
            for pos in batch {
                assert!(seen.insert(pos), "duplicate request for {pos:?}");
            }
        }
        assert_eq!(cursor, leaves.len());
        assert!(
            seen.iter()
                .any(|p| p.detail == 0 && p.x.abs().max(p.z.abs()) > 8)
        );
        assert_eq!(seen, expected);

        // Isolate one fine cell's chain: every other fine cell of this leaf is resident.
        let leaf = [SectionPos::new(0, 0, 0)];
        let fine = OctreeSectionPos::new(0, 0, -2, 0);
        for (resident, want) in [(fine, vec![]), (fine.parent().unwrap(), vec![fine])] {
            let mut p = Pipeline::default();
            let store = p.stores.entry(dim.to_owned()).or_default();
            for &pos in &expected {
                if pos.detail == 0
                    && (0..2).contains(&pos.x)
                    && (0..2).contains(&pos.z)
                    && pos != fine
                {
                    store.adopt_section(OctreeSection::new(pos), true);
                }
            }
            store.adopt_section(OctreeSection::new(resident), true);
            let mut cursor = 0;
            assert_eq!(
                p.collect_stored_requests_for_leaves(dim, &leaf, &mut cursor, 20),
                want
            );
            assert_eq!(cursor, leaf.len());
        }
    }

    #[test]
    fn leaf_disk_reload_recovers_saved_coarse_d1_section_under_high_quality_d0_leaves() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let cfg = DhConfig::default();
        let (x, z) = (384, 0);
        let desired = |config| DimensionLodStore::desired_sections_coarse_to_fine(0.0, 0.0, config);
        assert!(desired(cfg).contains(&SectionPos::from_block(1, x, z)));
        let leaves = desired(DhConfig {
            horizontal_quality: 2,
            ..cfg
        });
        assert!(leaves.contains(&SectionPos::from_block(0, x, z)));

        let dim = "minecraft:overworld";
        let dir = fresh_tmp_dir("reload-coarse-section");
        let saved = OctreeSectionPos::new(1, 6, 1, 0);
        let voxel = Voxel::new(1, 0, 15, 0);
        let section = OctreeSection::filled(saved, voxel);
        RegionCache::default()
            .save_octree_section(
                &dir,
                dim,
                &section,
                &OctreeMapping::default(),
                true,
                DEFAULT_OCTREE_COMPRESSION,
            )
            .unwrap();
        let mut p = Pipeline::default();
        let mut cache = RegionCache::default();
        let mut cursor = 0;
        let found: Vec<_> = p
            .collect_stored_requests_for_leaves(dim, &leaves, &mut cursor, usize::MAX)
            .into_iter()
            .filter_map(|pos| cache.load_octree_section(&dir, dim, pos))
            .map(|(section, _, _)| (section.pos, section.get(0, 0, 0)))
            .collect();
        drop(cache);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(cursor, leaves.len());
        assert_eq!(found, [(saved, voxel)]);
    }

    #[test]
    fn flush_saves_before_clear_dimension_persists_dirty_octree_section() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let dir = fresh_tmp_dir("unload-flush");
        let io = LodIoWorker::spawn();
        let mut p = Pipeline::default();
        let pos = OctreeSectionPos::new(0, 1, 2, 3);
        let voxel = Voxel::new(1, 0, 15, 0);
        let mut section = OctreeSection::new(pos);
        section.set(0, 0, 0, voxel);
        let (saved, discarded) = ("test:saved", "test:discarded");
        for dim in [saved, discarded] {
            let store = p.stores.entry(dim.into()).or_default();
            store.adopt_section(section.clone(), dim == saved);
            p.unsaved.insert(dim.into(), HashSet::from([pos]));
        }
        p.clear_dimension(discarded);
        let queued = p.flush_saves(&io, &dir, usize::MAX);
        p.clear_dimension(saved);
        io.flush();
        drop(io);
        let [kept, lost] = [saved, discarded]
            .map(|dim| RegionCache::default().load_octree_section(&dir, dim, pos));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(queued, 1);
        let (kept, _, complete) = kept.unwrap();
        assert_eq!(kept.get(0, 0, 0), voxel);
        assert!(complete);
        assert!(lost.is_none());
    }

    #[test]
    fn flush_saves_replaces_complete_terrain_with_partially_sampled_air() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let dim = "test:partial-air";
        let pos = OctreeSectionPos::new(0, 0, 0, 0);
        let dir = fresh_tmp_dir("partial-air-overwrite");
        let mut cache = RegionCache::default();
        cache
            .save_octree_section(
                &dir,
                dim,
                &mesh_fixture(pos),
                &OctreeMapping::default(),
                true,
                DEFAULT_OCTREE_COMPRESSION,
            )
            .unwrap();
        let (old, _, complete) = cache.load_octree_section(&dir, dim, pos).unwrap();
        drop(cache);
        let mut p = Pipeline::default();
        let store = p.stores.entry(dim.into()).or_default();
        assert!(store.adopt_section(old.clone(), complete));
        assert!(store.is_section_complete(pos));
        store.replace_section(old); // An unproven server copy supersedes the proof on disk.
        assert!(crate::octree_ingest::ingest_chunk_snapshot(
            store,
            [0, 0],
            &FixtureChunk {
                sections: 1,
                bottom_block: 0,
                edit_at_origin: None,
            },
            &mut |b| b,
            &mut |_| 0,
        ));
        let air = Voxel::air_with_light(15, 0);
        assert!(store.section(pos).unwrap().is_empty());
        assert_eq!(store.section(pos).unwrap().get(3, 3, 3), air);
        assert!(!store.is_section_complete(pos));
        propagate_and_queue(&mut p, dim);
        let io = LodIoWorker::spawn();
        assert!(p.flush_saves(&io, &dir, usize::MAX) > 0);
        io.flush();
        drop(io);
        let (saved, _, complete) = RegionCache::default()
            .load_octree_section(&dir, dim, pos)
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let mut reopened = OctreeIngestStore::new();
        assert!(reopened.adopt_section(saved, complete));
        assert!(reopened.section(pos).unwrap().is_empty());
        assert_eq!(reopened.section(pos).unwrap().get(3, 3, 3), air);
        assert!(!reopened.is_section_complete(pos));
    }

    #[test]
    fn reingesting_one_loaded_chunk_keeps_complete_tile_for_save_and_handoff() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let dim = "test:complete-chunk-reingest";
        let pos = OctreeSectionPos::new(0, 0, 0, 0);
        let mut p = Pipeline::default();
        let ingest = |p: &mut Pipeline, chunk, bottom_block, edit_at_origin| {
            assert!(ingest_chunk_snapshot(
                p.stores.entry(dim.into()).or_default(),
                chunk,
                &FixtureChunk {
                    sections: 2,
                    bottom_block,
                    edit_at_origin,
                },
                &mut |b| b,
                &mut |_| 0,
            ));
        };
        for chunk in [[0, 0], [1, 0], [0, 1], [1, 1]] {
            ingest(&mut p, chunk, 1, None);
        }
        assert!(p.stores[dim].is_section_complete(pos));
        propagate_and_queue(&mut p, dim);
        let before = p.stores[dim].section(pos).unwrap().revision;
        p.unsaved.get_mut(dim).unwrap().clear();
        drain_fixture_meshes(&mut p, dim);

        ingest(&mut p, [0, 0], 1, None);
        assert!(p.stores[dim].is_section_complete(pos));
        assert_eq!(p.stores[dim].section(pos).unwrap().revision, before);
        propagate_and_queue(&mut p, dim);
        assert!(p.unsaved[dim].is_empty());

        for (bottom_block, edit, expected) in [(1, Some(2), 2), (0, None, 0)] {
            ingest(&mut p, [0, 0], bottom_block, edit);
            let store = &p.stores[dim];
            assert!(store.is_section_complete(pos));
            assert_eq!(store.voxel_at(0, 0, 0).block_id(), expected);
            assert_eq!(store.voxel_at(1, 0, 0).block_id(), bottom_block);
            for (x, z) in [(16, 0), (0, 16), (16, 16)] {
                assert_eq!(store.voxel_at(x, 0, z).block_id(), 1);
            }
            propagate_and_queue(&mut p, dim);
            let meshes = drain_fixture_meshes(&mut p, dim);
            let leaf = meshes
                .iter()
                .find(|m| m.level == 0 && m.pos == [0; 3])
                .unwrap();
            assert!(leaf.complete && !leaf.is_empty());
        }

        let dir = fresh_tmp_dir("complete-chunk-reingest");
        let io = LodIoWorker::spawn();
        assert!(p.flush_saves(&io, &dir, usize::MAX) > 0);
        io.flush();
        drop(io);
        let (saved, _, complete) = RegionCache::default()
            .load_octree_section(&dir, dim, pos)
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(complete);
        assert_eq!(
            saved.to_dense(),
            p.stores[dim].section(pos).unwrap().to_dense()
        );
    }

    fn mesh_fixture(pos: OctreeSectionPos) -> OctreeSection {
        let mut terrain = OctreeSection::new(pos);
        terrain.set(3, 3, 3, Voxel::new(1, 0, 15, 0));
        terrain
    }

    fn drain_fixture_meshes(p: &mut Pipeline, dim: &str) -> Vec<BuiltSection> {
        use crate::bakery::ModelMeta;
        p.meta_snapshot = Arc::new(MetaTable {
            water_model_id: None,
            metas: vec![
                ModelMeta::EMPTY,
                ModelMeta {
                    model_id: 1,
                    face_exists: 0x3f,
                    face_occludes: 0x3f,
                    ..ModelMeta::EMPTY
                },
                ModelMeta {
                    model_id: 2,
                    face_exists: 0x3f,
                    face_occludes: 0x3f,
                    ..ModelMeta::EMPTY
                },
            ],
        });
        let mut submitted = Vec::new();
        while !p.dirty[dim].is_empty() {
            let dispatched = p.dispatch_meshes(dim, 0);
            submitted.extend(
                dispatched
                    .empty_submissions
                    .into_iter()
                    .map(|(_, built)| built),
            );
            let done = dispatched.jobs.into_iter().map(MeshJob::build).collect();
            p.apply_mesh_completions(Some(dim), done, |_, built| submitted.push(built));
        }
        submitted
    }

    #[test]
    fn cache_only_reopen_hands_off_to_terrain_child_with_seven_air_siblings() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let dim = "test:cache-only";
        let parent = OctreeSectionPos::new(1, 0, 0, 0);
        let kids = parent.children().unwrap();
        let terrain = kids[0];
        let positions = [parent].into_iter().chain(kids);
        let dir = fresh_tmp_dir("cache-only-handoff");

        // Represent air replacing a previous nonempty slot as well as new empty records.
        RegionCache::default()
            .save_octree_section(
                &dir,
                dim,
                &mesh_fixture(kids[7]),
                &OctreeMapping::default(),
                true,
                DEFAULT_OCTREE_COMPRESSION,
            )
            .unwrap();
        let mut p = Pipeline::default();
        let store = p.stores.entry(dim.into()).or_default();
        for pos in positions.clone() {
            let section = if pos == parent || pos == terrain {
                mesh_fixture(pos)
            } else {
                OctreeSection::new(pos)
            };
            assert!(store.adopt_section(section, true));
        }
        p.unsaved.insert(dim.into(), positions.clone().collect());
        {
            let io = LodIoWorker::spawn();
            assert_eq!(p.flush_saves(&io, &dir, usize::MAX), 9);
            io.flush();
        }

        let mut reopened = Pipeline::default();
        let io = LodIoWorker::spawn();
        for pos in positions {
            io.load_octree_section(dir.clone(), dim.into(), pos);
        }
        io.flush();
        let loaded = io.drain_octree_responses();
        drop(io);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(loaded.len(), 9);
        let overwritten = loaded.iter().find(|l| l.section.pos == kids[7]).unwrap();
        assert!(overwritten.complete && overwritten.section.is_empty());
        reopened.adopt_loaded_entries(loaded, |_| true, |_, section, _| section.clone());
        assert_eq!(reopened.dirty[dim].len(), 9);
        let sections = drain_fixture_meshes(&mut reopened, dim);
        assert_eq!(
            sections
                .iter()
                .filter(|s| s.is_empty() && s.complete)
                .count(),
            7
        );
        let nodes = test_node_tree(&sections, None);
        let node = nodes
            .iter()
            .find(|n| unpack_section_pos([n.pos0, n.pos1]) == (1, [0; 3]))
            .unwrap();
        assert_ne!(node.section_id, GpuNode::NONE);
        assert_eq!(node.child_mask, 1);
        let child = nodes[node.child_base as usize];
        assert_ne!(child.section_id, GpuNode::NONE);
        assert_eq!(unpack_section_pos([child.pos0, child.pos1]), (0, [0; 3]));
    }

    #[test]
    fn coarse_children_do_not_certify_stale_parent_bytes() {
        use crate::storage::{RegionCache, fresh_tmp_dir};

        let dim = "test:stale-parent";
        let bounds = (0, 192);
        let parent = OctreeSectionPos::new(2, 0, 0, 0);
        let upper_air = OctreeSectionPos::new(1, 0, 2, 0);
        let mut p = Pipeline::default();
        let store = p.stores.entry(dim.into()).or_default();
        assert!(crate::octree_ingest::ingest_chunk(
            store,
            [0, 0],
            &FixtureChunk {
                sections: 12,
                bottom_block: 1,
                edit_at_origin: None,
            },
            IngestSource::Distant,
            &mut |b| b,
            &mut |_| 0,
        ));
        propagate_and_queue(&mut p, dim);
        assert!(p.unsaved[dim].contains(&parent));
        assert!(p.queued[dim].contains(&parent));
        let earlier = p.stores[dim].section(parent).unwrap().clone();
        assert!(!earlier.is_empty());
        assert!(!p.stores[dim].is_section_complete(parent));

        let target = SectionPos::from_block(1, 0, 0);
        let store = p.stores.get_mut(dim).unwrap();
        store.ingest_coarse_columns(
            1,
            coarse_job_columns(target)
                .into_iter()
                .map(DistantSample::Surface),
            (0, 1),
            &mut |b| b,
            &mut |_| 0,
            &|_| 15,
        );
        assert_eq!(store.y_bounds(), Some(bounds));
        for child in parent.children().unwrap() {
            assert!(store.is_section_complete(child));
        }
        assert!(store.section(upper_air).is_none());
        assert!(store.is_section_complete(upper_air));
        assert!(!store.is_section_complete(parent));
        assert_eq!(store.section(parent).unwrap().revision, earlier.revision);
        propagate_and_queue(&mut p, dim);

        let dir = fresh_tmp_dir("stale-parent");
        let io = LodIoWorker::spawn();
        p.flush_saves(&io, &dir, usize::MAX);
        io.flush();
        drop(io);
        let mut cache = RegionCache::default();
        let (saved, _, complete) = cache.load_octree_section(&dir, dim, parent).unwrap();
        assert_eq!(saved.to_dense(), earlier.to_dense());
        assert!(!complete);
        let (air, _, complete) = cache.load_octree_section(&dir, dim, upper_air).unwrap();
        assert!(air.is_empty() && complete);
        drop(cache);
        std::fs::remove_dir_all(dir).unwrap();

        let sections = drain_fixture_meshes(&mut p, dim);
        let stale = sections
            .iter()
            .find(|s| s.level == 2 && s.pos == [0; 3])
            .unwrap();
        assert!(!stale.is_empty() && !stale.complete);
        let nodes = test_node_tree(&sections, Some(bounds));
        let node = fixture_node(&nodes, parent);
        assert_ne!(node.section_id, GpuNode::NONE);
        assert_ne!(node.child_base, GpuNode::NONE);
        assert_eq!(node.child_mask, 0x0f);
    }

    fn adopted_d1_leaf(dim: &str, target: SectionPos) -> Pipeline {
        let mut p = Pipeline::default();
        let store = p.stores.entry(dim.to_owned()).or_default();
        store.set_y_bounds((0, 64));
        for dz in 0..2 {
            for dx in 0..2 {
                let pos = OctreeSectionPos::new(1, target.x * 2 + dx, 0, target.z * 2 + dz);
                assert!(store.adopt_section(mesh_fixture(pos), true));
            }
        }
        assert_eq!(p.stores[dim].coarse_coverage(target), [[u64::MAX; 16]; 4]);
        p
    }

    fn single_distant_target(target: SectionPos) -> crate::DesiredCache {
        crate::DesiredCache {
            center: [0; 2],
            config: DhConfig::default(),
            vanilla_rd_chunks: 0,
            zoom: None,
            split: HashSet::new(),
            list: Arc::from([target]),
            disk_cursor: 0,
            octree_disk_cursor: 0,
            sample_cursor: 0,
        }
    }

    #[test]
    fn scheduler_skips_a_complete_d1_octree_without_a_legacy_row() {
        let dim = "test:invalidated-legacy";
        let target = SectionPos::from_block(1, 384, 0);
        let mut p = adopted_d1_leaf(dim, target);
        let legacy = DimensionLodStore::default();
        let pos = OctreeSectionPos::new(1, 6, 0, 0);
        let before = p.stores[dim].section(pos).unwrap().to_dense();
        assert!(
            crate::pick_distant_target(
                &mut single_distant_target(target),
                &legacy,
                None,
                &HashSet::new(),
                p.stores.get(dim),
            )
            .is_none()
        );

        // A job dispatched before disk adoption must not overwrite the now-complete octree.
        let samples = coarse_job_columns(target)
            .into_iter()
            .map(DistantSample::Surface);
        assert_eq!(
            p.ingest_coarse_job(dim, target, samples, (0, 1), GenOutcome::Complete, |_, b| b),
            DistantCoverage::Complete
        );
        assert_eq!(p.stores[dim].section(pos).unwrap().to_dense(), before);
        assert!(legacy.sections.is_empty());
    }

    #[test]
    fn scheduler_checks_only_the_legacy_row_for_a_builtin_d5_target() {
        use crate::DistantTarget;
        use crate::lod::{LodColumn, SECTION_CELLS, SOURCE_DISTANT_SURFACE};

        let target = SectionPos::from_block(5, 6144, 0);
        let mut legacy = DimensionLodStore::default();
        let pick = |legacy: &DimensionLodStore| {
            crate::pick_distant_target(
                &mut single_distant_target(target),
                legacy,
                None,
                &HashSet::new(),
                None,
            )
        };
        let Some((pos, DistantTarget::Builtin(cells))) = pick(&legacy) else {
            panic!("expected a D5 legacy row to be sampled");
        };
        assert_eq!(pos, target);
        assert_eq!(cells.len(), SECTION_CELLS);
        for (i, &cell) in cells.iter().enumerate() {
            assert_eq!(cell, (i % SECTION_SIZE, i / SECTION_SIZE));
        }
        legacy.legacy_terminal_targets.insert(target);
        assert!(pick(&legacy).is_none());
        assert!(legacy.legacy_terminal_targets.remove(&target));

        let row = legacy.get_or_create_mut(target);
        let column = LodColumn {
            solid_top_y: 12,
            solid_bottom_y: 0,
            source: SOURCE_DISTANT_SURFACE,
            ..LodColumn::EMPTY
        };
        for (cx, cz) in cells {
            assert!(row.set_cell(cx, cz, column));
        }
        assert!(pick(&legacy).is_none());
    }

    #[test]
    fn scheduler_checks_only_the_legacy_row_for_an_eligible_custom_generator() {
        use crate::lod::{LodColumn, SOURCE_DISTANT_SURFACE};
        use crate::{
            DistantTarget,
            api::{LodGenOutput, LodGenRequest, LodWorldGenerator},
        };

        struct D1Generator;
        impl LodWorldGenerator for D1Generator {
            fn detail_range(&self) -> std::ops::RangeInclusive<u8> {
                1..=1
            }

            fn generate(&self, _: &LodGenRequest, _: &mut dyn FnMut(LodGenOutput)) {}
        }

        let dim = "test:custom-generator";
        let target = SectionPos::from_block(1, 384, 0);
        let p = adopted_d1_leaf(dim, target);
        let mut state = crate::DhState::default();
        state
            .world_generators
            .insert(dim.into(), Arc::new(D1Generator));
        let generator = &state.world_generators[dim];
        let custom = || Some((generator, generator.detail_range()));
        let mut cache = single_distant_target(target);
        let mut legacy = DimensionLodStore::default();
        let Some((pos, DistantTarget::Custom(selected))) = crate::pick_distant_target(
            &mut cache,
            &legacy,
            custom(),
            &HashSet::new(),
            p.stores.get(dim),
        ) else {
            panic!("octree coverage must not satisfy the registered generator");
        };
        assert_eq!(pos, target);
        assert!(Arc::ptr_eq(&selected, generator));

        let row = legacy.get_or_create_mut(target);
        let column = LodColumn {
            solid_top_y: 12,
            solid_bottom_y: 0,
            source: SOURCE_DISTANT_SURFACE,
            ..LodColumn::EMPTY
        };
        for cz in 0..SECTION_SIZE {
            for cx in 0..SECTION_SIZE {
                assert!(row.set_cell(cx, cz, column));
            }
        }
        assert!(
            crate::pick_distant_target(&mut cache, &legacy, custom(), &HashSet::new(), None,)
                .is_none()
        );
    }

    #[test]
    fn scheduler_completes_mixed_ring_despite_partial_or_full_legacy_row() {
        use crate::lod::{LodColumn, SOURCE_DISTANT_SURFACE};

        let dim = "test:mixed-ring";
        let bounds = (0, 64);
        let parent = OctreeSectionPos::new(3, 1, 0, 0);
        let [fine, coarse, ..] = parent.children().unwrap();
        let target = SectionPos::from_block(1, 384, 0);
        let cached_cell = target.local_cell(400, 0);

        for full_legacy_row in [false, true] {
            let mut state = crate::DhState::default();
            let cache = crate::ensure_desired_cache(
                &mut state,
                (dim.into(), 0),
                [0.0, 64.0, 0.0],
                DhConfig::default(),
            );
            let leaves = &cache.list;
            cache.sample_cursor = leaves.iter().position(|&pos| pos == target).unwrap();
            assert!(!leaves.contains(&SectionPos::from_block(1, 256, 0)));

            let mut legacy = DimensionLodStore::default();
            let row = legacy.get_or_create_mut(target);
            let legacy_voxel = LodColumn {
                solid_top_y: 12,
                solid_bottom_y: 0,
                source: SOURCE_DISTANT_SURFACE,
                ..LodColumn::EMPTY
            };
            for z in 0..SECTION_SIZE {
                for x in 0..SECTION_SIZE {
                    if full_legacy_row || (x, z) == cached_cell {
                        assert!(row.set_cell(x, z, legacy_voxel));
                    }
                }
            }
            assert_eq!(row.get(cached_cell.0, cached_cell.1), legacy_voxel);
            assert_eq!(
                row.populated as usize,
                if full_legacy_row { 4096 } else { 1 }
            );

            let mut p = Pipeline::default();
            let store = p.stores.entry(dim.into()).or_default();
            assert!(store.adopt_section(mesh_fixture(parent), true));
            for sibling in &parent.children().unwrap()[2..4] {
                assert!(store.adopt_section(OctreeSection::new(*sibling), true));
            }
            // Populate the fine leaves chosen by the scheduler, not D1 stand-ins. Only one
            // contains terrain; the air leaves still prove their part of the branch.
            for x in [256, 320] {
                for z in [0, 64] {
                    let leaf = SectionPos::from_block(0, x, z);
                    assert!(leaves.contains(&leaf));
                    for dx in 0..2 {
                        for dz in 0..2 {
                            for sy in 0..2 {
                                let pos = OctreeSectionPos::new(0, x / 32 + dx, sy, z / 32 + dz);
                                let section = if (x, z, dx, dz, sy) == (256, 0, 0, 0, 0) {
                                    mesh_fixture(pos)
                                } else {
                                    OctreeSection::new(pos)
                                };
                                assert!(store.adopt_section(section, true));
                            }
                        }
                    }
                }
            }
            assert!(crate::octree_ingest::ingest_chunk_snapshot(
                store,
                [24, 0],
                &FixtureChunk {
                    sections: 4,
                    bottom_block: 2,
                    edit_at_origin: None,
                },
                &mut |b| b,
                &mut |_| 0,
            ));
            assert_eq!(store.y_bounds(), Some(bounds));
            propagate_and_queue(&mut p, dim);
            let overlap = coarse.children().unwrap()[0];
            let at_live = |store: &OctreeIngestStore| store.section(overlap).unwrap().get(0, 0, 0);
            let live_voxel = at_live(&p.stores[dim]);
            assert_eq!(live_voxel.block_id(), 2);
            p.requeue_dimension(dim);
            let nodes = test_node_tree(&drain_fixture_meshes(&mut p, dim), Some(bounds));
            let node = fixture_node(&nodes, parent);
            assert_ne!(node.section_id, GpuNode::NONE);
            assert_eq!((node.child_base, node.child_mask), (GpuNode::NONE, 0));

            let (pos, crate::DistantTarget::Builtin(cells)) = crate::pick_distant_target(
                cache,
                &legacy,
                None,
                &HashSet::new(),
                p.stores.get(dim),
            )
            .unwrap() else {
                panic!("expected a built-in job");
            };
            assert_eq!(pos, target);
            assert_eq!(cells.len(), SECTION_SIZE * SECTION_SIZE);
            assert!(cells.contains(&cached_cell));

            // Deliver the whole scheduled job normally. Dev 2 can return None even for
            // cells intersecting loaded terrain; the octree must resolve them from D0.
            let columns = coarse_job_columns(pos);
            let samples = cells.into_iter().map(|(cx, cz)| {
                let col = columns[cx + cz * SECTION_SIZE];
                if [col.x >> 4, col.z >> 4] == [24, 0] {
                    DistantSample::NoSurface(col.x, col.z)
                } else {
                    DistantSample::Surface(col)
                }
            });
            let coverage =
                p.ingest_coarse_job(dim, pos, samples, (0, 1), GenOutcome::Complete, |_, b| b);
            assert_eq!(coverage, DistantCoverage::Complete);
            let store = &p.stores[dim];
            assert_eq!(store.voxel_at(384, 0, 0).block_id(), 2, "authoritative D0");
            assert_eq!(at_live(store), live_voxel, "authoritative D1 reduction");
            assert_eq!(
                store.section(overlap).unwrap().get(8, 3, 0).block_id(),
                1,
                "existing legacy cell did not suppress sampling"
            );
            assert_eq!(store.coarse_coverage(pos), [[u64::MAX; 16]; 4]);
            for child in &coarse.children().unwrap()[..4] {
                assert!(
                    store.is_section_complete(*child),
                    "all 1024 columns at {child:?}"
                );
            }

            p.requeue_dimension(dim);
            let nodes = test_node_tree(&drain_fixture_meshes(&mut p, dim), Some(bounds));
            let node = fixture_node(&nodes, parent);
            assert_ne!(node.section_id, GpuNode::NONE);
            assert_ne!(node.child_base, GpuNode::NONE);
            assert_eq!(node.child_mask, 0b11);
            let [fine_branch, coarse_branch] = &nodes[node.child_base as usize..][..2] else {
                unreachable!()
            };
            assert_eq!(fine_branch, fixture_node(&nodes, fine));
            assert_eq!(fine_branch.section_id, GpuNode::NONE);
            assert_ne!(fine_branch.child_base, GpuNode::NONE);
            assert_ne!(
                nodes[fine_branch.child_base as usize].child_base,
                GpuNode::NONE
            );
            assert_eq!(coarse_branch, fixture_node(&nodes, coarse));
            assert_ne!(coarse_branch.child_base, GpuNode::NONE);
            assert_ne!(fixture_node(&nodes, overlap).section_id, GpuNode::NONE);
        }
    }

    #[test]
    fn incomplete_coarse_jobs_retry_missing_cells_but_no_surface_is_terminal() {
        let dim = "test:no-surface";
        let target = SectionPos::from_block(1, 384, 0);
        let overlap = OctreeSectionPos::new(1, 6, 0, 0);
        let cached = Voxel::new(2, 0, 15, 0);
        let mut p = Pipeline::default();
        let store = p.stores.entry(dim.into()).or_default();
        store.set_y_bounds((0, 64));
        assert!(store.adopt_section(OctreeSection::filled(overlap, cached), false));

        let mut state = crate::DhState::default();
        let cache = crate::ensure_desired_cache(
            &mut state,
            (dim.into(), 0),
            [0.0, 64.0, 0.0],
            DhConfig::default(),
        );
        cache.sample_cursor = cache.list.iter().position(|&pos| pos == target).unwrap();
        let legacy = DimensionLodStore::default();
        assert!(
            crate::pick_distant_target(
                &mut single_distant_target(target),
                &legacy,
                None,
                &HashSet::from([target]),
                p.stores.get(dim),
            )
            .is_none()
        );
        let pick = |cache: &mut crate::DesiredCache, p: &Pipeline| {
            crate::pick_distant_target(cache, &legacy, None, &HashSet::new(), p.stores.get(dim))
        };

        let (pos, crate::DistantTarget::Builtin(cells)) = pick(cache, &p).unwrap() else {
            panic!("expected a built-in job");
        };
        assert_eq!(pos, target);
        let columns = coarse_job_columns(pos);
        let (x, z) = cells[0];
        let first = columns[x + z * SECTION_SIZE];
        let missing = columns[8];
        for outcome in [GenOutcome::Error, GenOutcome::Cancelled] {
            assert_eq!(
                p.ingest_coarse_job(
                    dim,
                    pos,
                    [DistantSample::NoSurface(missing.x, missing.z)],
                    (0, 1),
                    outcome,
                    |_, b: u32| b
                ),
                DistantCoverage::Unavailable
            );
            assert_eq!(p.stores[dim].coarse_cells_needed(pos), cells);
        }
        assert_eq!(
            p.ingest_coarse_job(
                dim,
                pos,
                [DistantSample::Surface(first)],
                (0, 1),
                GenOutcome::Error,
                |_, b| b
            ),
            DistantCoverage::Incomplete
        );
        let (retry, crate::DistantTarget::Builtin(remaining)) = pick(cache, &p).unwrap() else {
            panic!("expected a built-in retry");
        };
        assert_eq!(retry, target);
        assert_eq!(remaining.as_slice(), &cells[1..]);
        let samples = remaining.into_iter().map(|(cx, cz)| {
            let col = columns[cx + cz * SECTION_SIZE];
            if (col.x, col.z) == (400, 0) {
                DistantSample::NoSurface(col.x, col.z)
            } else {
                DistantSample::Surface(col)
            }
        });
        let coverage =
            p.ingest_coarse_job(dim, retry, samples, (0, 1), GenOutcome::Complete, |_, b| b);
        assert_eq!(coverage, DistantCoverage::Unavailable);
        let store = p.stores.get_mut(dim).unwrap();
        assert_eq!(store.section(overlap).unwrap().get(8, 3, 0), cached);
        assert!(!store.is_section_complete(overlap));
        assert!(store.coarse_cells_needed(retry).is_empty());
        assert!(store.invalidate_coarse_target(retry));
        assert_eq!(store.coarse_cells_needed(retry), [(8, 0)]);
        assert_eq!(store.section(overlap).unwrap().get(8, 3, 0), cached);
        store.mark_coarse_target_unavailable(retry);
        p.clear_dimension(dim);
        assert!(!p.stores.contains_key(dim));
        assert_eq!(
            pick(&mut single_distant_target(retry), &p).map(|(pos, _)| pos),
            Some(retry)
        );
    }

    #[test]
    fn clear_all_retires_all_world_maps_and_keeps_process_state() {
        let mut p = Pipeline {
            next_epoch: 7,
            baked: 2,
            models_dirty: true,
            ..Default::default()
        };
        let pos = OctreeSectionPos::new(0, 1, 2, 3);
        for dim in ["test:a", "test:b"] {
            p.stores.insert(dim.into(), OctreeIngestStore::default());
            p.queue(dim, [pos]);
            p.section_epoch.insert((dim.into(), pos), 7);
            p.meshed.insert(dim.into(), HashSet::from([pos]));
            p.unsaved.insert(dim.into(), HashSet::from([pos]));
            p.requested.insert(dim.into(), HashSet::from([pos]));
        }
        p.clear_all();
        assert!(p.stores.is_empty());
        assert!(p.dirty.is_empty());
        assert!(p.queued.is_empty());
        assert!(p.section_epoch.is_empty());
        assert!(p.meshed.is_empty());
        assert!(p.unsaved.is_empty());
        assert!(p.requested.is_empty());
        assert_eq!((p.next_epoch, p.baked, p.models_dirty), (7, 2, true));
    }

    #[test]
    fn adopt_loaded_entries_drops_unloaded_dimension_without_recreating_store() {
        let (unloaded, loaded) = ("test:unloaded", "test:loaded");
        let pos = OctreeSectionPos::new(0, 1, 2, 3);
        let entries = [unloaded, loaded].map(|dim| OctreeLoaded {
            dimension: dim.into(),
            section: OctreeSection::new(pos),
            mapping: OctreeMapping::default(),
            complete: dim == unloaded,
        });
        let mut p = Pipeline::default();
        let mut remaps = 0;
        p.adopt_loaded_entries(
            entries.into(),
            |dim| dim == loaded,
            |_, section, _| {
                remaps += 1;
                section.clone()
            },
        );
        assert_eq!(remaps, 1);
        assert!(!p.stores.contains_key(unloaded));
        assert!(!p.dirty.contains_key(unloaded));
        assert!(!p.queued.contains_key(unloaded));
        assert!(p.stores[loaded].section(pos).is_some());
        assert!(!p.stores[loaded].is_section_complete(pos));
        assert_eq!(p.dirty[loaded], VecDeque::from([pos]));
        assert_eq!(p.queued[loaded], HashSet::from([pos]));
    }

    #[test]
    fn forget_gpu_residency_and_requeue_dimension_preserve_store_and_requeue() {
        let (overworld, nether) = ("minecraft:overworld", "minecraft:the_nether");
        let parent = OctreeSectionPos::new(1, 0, 2, 0);
        let child = parent.children().unwrap()[0];
        let nether_pos = OctreeSectionPos::new(0, 1, 2, 3);
        let missing = OctreeSectionPos::new(0, 6, 7, 8);
        let voxel = Voxel::new(1, 0, 15, 0);
        let mut p = Pipeline {
            next_epoch: 10,
            ..Default::default()
        };
        for (dim, positions, live, epoch) in [
            (overworld, &[child, parent][..], child, 9),
            (nether, &[nether_pos][..], nether_pos, 10),
        ] {
            let store = p.stores.entry(dim.to_owned()).or_default();
            for &pos in positions {
                store.adopt_section(OctreeSection::filled(pos, voxel), true);
            }
            p.queue(dim, positions.iter().copied());
            p.unsaved
                .insert(dim.to_owned(), positions.iter().copied().collect());
            p.requested.insert(dim.to_owned(), HashSet::from([missing]));
            p.meshed.insert(dim.to_owned(), HashSet::from([live]));
            p.section_epoch.insert((dim.to_owned(), live), epoch);
        }

        p.forget_gpu_residency(overworld);

        assert!(!p.dirty.contains_key(overworld));
        assert!(!p.queued.contains_key(overworld));
        assert!(!p.meshed.contains_key(overworld));
        assert_eq!(
            p.section_epoch,
            HashMap::from([((nether.to_owned(), nether_pos), 10)])
        );
        assert_eq!(p.next_epoch, 10);
        for (dim, expected) in [
            (overworld, HashSet::from([child, parent])),
            (nether, HashSet::from([nether_pos])),
        ] {
            let store = &p.stores[dim];
            assert_eq!(
                store
                    .section_positions()
                    .into_iter()
                    .collect::<HashSet<_>>(),
                expected
            );
            for &pos in &expected {
                assert_eq!(store.section(pos).unwrap().get(0, 0, 0), voxel);
            }
            assert_eq!(p.unsaved[dim], expected);
            assert_eq!(p.requested[dim], HashSet::from([missing]));
        }
        assert_eq!(p.dirty[nether], VecDeque::from([nether_pos]));
        assert_eq!(p.queued[nether], HashSet::from([nether_pos]));
        assert_eq!(p.meshed[nether], HashSet::from([nether_pos]));

        assert_eq!(p.requeue_dimension(overworld), 2);
        assert_eq!(p.dirty[overworld].len(), 2);
        assert_eq!(
            p.dirty[overworld].iter().copied().collect::<HashSet<_>>(),
            HashSet::from([child, parent])
        );
        assert_eq!(p.queued[overworld], HashSet::from([child, parent]));
        assert!(!p.meshed.contains_key(overworld));
        assert_eq!(p.requeue_dimension("minecraft:the_end"), 0);
    }

    fn nonempty_mesh_done(dim: &str, pos: OctreeSectionPos, epoch: u64) -> MeshDone {
        let mut built = empty_section(pos, false);
        built.quads.push(crate::gpu_arena::PackedQuad::default());
        built.counts[0] = 1;
        (dim.to_owned(), pos, epoch, built)
    }

    #[test]
    fn apply_mesh_completions_keeps_parent_and_child_without_requeue() {
        let overworld = "minecraft:overworld";
        let parent = OctreeSectionPos::new(1, 0, 2, 0);
        let child = parent.children().unwrap()[0];
        let key = |pos: OctreeSectionPos| (overworld.to_owned(), pos.detail, [pos.x, pos.y, pos.z]);
        let voxel = Voxel::new(1, 0, 15, 0);

        for separate_ticks in [true, false] {
            let mut p = Pipeline {
                next_epoch: 2,
                section_epoch: HashMap::from([
                    ((overworld.to_owned(), child), 1),
                    ((overworld.to_owned(), parent), 2),
                ]),
                ..Pipeline::default()
            };
            let store = p.stores.entry(overworld.to_owned()).or_default();
            for pos in [child, parent] {
                assert!(store.adopt_section(OctreeSection::filled(pos, voxel), true));
            }
            let child_done = nonempty_mesh_done(overworld, child, 1);
            let parent_done = nonempty_mesh_done(overworld, parent, 2);
            let mut submitted = Vec::new();
            if separate_ticks {
                p.apply_mesh_completions(Some(overworld), vec![child_done], |key, _| {
                    submitted.push(key)
                });
                assert_eq!(submitted, [key(child)]);
                assert_eq!(p.meshed[overworld], HashSet::from([child]));
                assert!(p.dirty.is_empty());
                assert!(p.queued.is_empty());

                p.apply_mesh_completions(Some(overworld), vec![parent_done], |key, _| {
                    submitted.push(key)
                });
            } else {
                p.apply_mesh_completions(
                    Some(overworld),
                    vec![child_done, parent_done],
                    |key, _| submitted.push(key),
                );
            }
            assert_eq!(submitted, [key(child), key(parent)]);
            assert_eq!(p.meshed[overworld], HashSet::from([child, parent]));
            assert!(p.dirty.is_empty());
            assert!(p.queued.is_empty());
        }
    }

    #[test]
    fn apply_mesh_completions_drops_inactive_dimension_and_no_active_level() {
        let (overworld, nether, end) = (
            "minecraft:overworld",
            "minecraft:the_nether",
            "minecraft:the_end",
        );
        let [pos_ow, pos_ne, pos_end, pos_stale] =
            [1, 2, 3, 4].map(|x| OctreeSectionPos::new(0, x, 0, 0));
        let mut p = Pipeline {
            section_epoch: HashMap::from([
                ((overworld.to_owned(), pos_ow), 1),
                ((nether.to_owned(), pos_ne), 2),
                ((end.to_owned(), pos_end), 3),
                ((nether.to_owned(), pos_stale), 9),
            ]),
            ..Default::default()
        };
        let mut submitted = Vec::new();
        p.apply_mesh_completions(
            Some(nether),
            vec![
                nonempty_mesh_done(overworld, pos_ow, 1),
                nonempty_mesh_done(nether, pos_ne, 2),
                nonempty_mesh_done(nether, pos_stale, 8),
            ],
            |key, _| submitted.push(key),
        );
        assert_eq!(
            submitted,
            [(
                nether.to_owned(),
                pos_ne.detail,
                [pos_ne.x, pos_ne.y, pos_ne.z]
            )]
        );
        let meshed = HashMap::from([(nether.to_owned(), HashSet::from([pos_ne]))]);
        assert_eq!(p.meshed, meshed);
        assert!(
            !p.section_epoch
                .contains_key(&(overworld.to_owned(), pos_ow))
        );
        assert_eq!(p.section_epoch.get(&(nether.to_owned(), pos_ne)), Some(&2));
        assert_eq!(
            p.section_epoch.get(&(nether.to_owned(), pos_stale)),
            Some(&9)
        );

        p.apply_mesh_completions(None, vec![nonempty_mesh_done(end, pos_end, 3)], |key, _| {
            submitted.push(key)
        });
        assert_eq!(submitted.len(), 1);
        assert_eq!(p.meshed, meshed);
        assert!(!p.section_epoch.contains_key(&(end.to_owned(), pos_end)));
    }

    #[test]
    fn arena_reset_clears_meshed_and_epochs_before_requeuing() {
        let dim = "minecraft:overworld";
        let parent_pos = OctreeSectionPos::new(1, 0, 2, 0);
        let child_pos = parent_pos.children().unwrap()[0];
        let mut store = OctreeIngestStore::new();
        for pos in [child_pos, parent_pos] {
            let mut section = OctreeSection::new(pos);
            section.set(0, 0, 0, Voxel::new(1, 0, 15, 0));
            store.adopt_section(section, true);
        }
        let mut p = Pipeline::default();
        p.stores.insert(dim.to_owned(), store);
        p.meshed
            .entry(dim.to_owned())
            .or_default()
            .insert(child_pos);
        p.section_epoch.insert((dim.to_owned(), parent_pos), 7);
        p.dirty
            .entry(dim.to_owned())
            .or_default()
            .push_back(child_pos);

        assert_eq!(p.reset_arena_state(), 2);

        assert!(p.meshed.is_empty());
        assert!(p.section_epoch.is_empty());
        assert!(p.models_dirty);
        let queued = &p.queued[dim];
        assert!(queued.contains(&child_pos) && queued.contains(&parent_pos));
        assert_eq!(p.dirty[dim].len(), 2);
    }

    #[test]
    fn reopened_world_loads_stored_dhoct_without_scheduling_generation() {
        let dim = "minecraft:overworld";
        let dir = std::env::temp_dir().join(format!(
            "ds-reopen-dhoct-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let d0_leaf = SectionPos::new(0, 0, 0);
        let d1_leaf = SectionPos::from_block(1, 384, 0);
        let y_bounds: (i32, i32) = (-64, 320);

        // Session 1: write complete detail-0 and detail-1 `.dhoct` stacks to disk and flush.
        {
            let io = LodIoWorker::spawn();
            let mapping = OctreeMapping {
                blocks: std::collections::BTreeMap::from([(1u32, "minecraft:stone".to_owned())]),
                biomes: std::collections::BTreeMap::from([(0u16, "minecraft:plains".to_owned())]),
            };
            let stone = Voxel::new(1, 0, 15, 0);
            for leaf in [d0_leaf, d1_leaf] {
                let level = leaf.detail;
                let span = (crate::octree::SECTION_EDGE as i32) << level;
                let y_lo = y_bounds.0.div_euclid(span);
                let y_hi = (y_bounds.1 - 1).div_euclid(span);
                for qz in 0..2 {
                    for qx in 0..2 {
                        for sy in y_lo..=y_hi {
                            let pos =
                                OctreeSectionPos::new(level, leaf.x * 2 + qx, sy, leaf.z * 2 + qz);
                            let sec = OctreeSection::filled(pos, stone);
                            io.save_octree_section(
                                dir.clone(),
                                dim.to_owned(),
                                sec,
                                mapping.clone(),
                                true,
                            );
                        }
                    }
                }
            }
            io.flush();
        }

        // Session 2 (reopened world): empty `Pipeline` + fresh `LodIoWorker`, reload from disk.
        let mut p = Pipeline::default();
        p.stores
            .entry(dim.to_owned())
            .or_default()
            .set_y_bounds(y_bounds);
        let io = LodIoWorker::spawn();
        let mut cache = crate::DesiredCache {
            center: [0, 0],
            config: DhConfig::default(),
            vanilla_rd_chunks: 8,
            zoom: None,
            split: HashSet::new(),
            list: Arc::from([d0_leaf, d1_leaf]),
            disk_cursor: 0,
            octree_disk_cursor: 0,
            sample_cursor: 0,
        };
        let legacy = DimensionLodStore::default();

        // Before disk probing advances `octree_disk_cursor`, nothing is scheduled for generation.
        let disk_limit = cache.octree_disk_cursor;
        assert!(
            crate::pick_distant_target_within(
                &mut cache,
                &legacy,
                None,
                &HashSet::new(),
                p.stores.get(dim),
                disk_limit,
            )
            .is_none()
        );

        let mut cursor = 0;
        let requested = p.collect_stored_requests_for_leaves(dim, &cache.list, &mut cursor, 512);
        assert!(!requested.is_empty());
        cache.octree_disk_cursor = cursor;
        for pos in requested {
            io.load_octree_section(dir.clone(), dim.to_owned(), pos);
        }
        io.flush();
        let loaded = io.drain_octree_responses();
        assert!(!loaded.is_empty());
        p.adopt_loaded_entries(loaded, |d| d == dim, |_, sec, _| sec.clone());

        // After `.dhoct` adoption, both detail-0 and detail-1 leaves are complete: ZERO generation
        // jobs are scheduled.
        let disk_limit = cache.octree_disk_cursor;
        assert!(
            crate::pick_distant_target_within(
                &mut cache,
                &legacy,
                None,
                &HashSet::new(),
                p.stores.get(dim),
                disk_limit,
            )
            .is_none(),
            "reopened world must not schedule generation for sections already stored in .dhoct"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_dhoct_region_skips_io_queue_and_advances_cursor_immediately() {
        let dim = "minecraft:overworld";
        let mut p = Pipeline::default();
        let leaves = [
            SectionPos::new(0, 10, 10),
            SectionPos::new(0, 11, 10),
            SectionPos::new(1, 6, 6),
        ];
        let mut cursor = 0;
        let queued =
            p.collect_stored_requests_for_leaves_filtered(dim, &leaves, &mut cursor, 16, |_| false);
        assert!(
            queued.is_empty(),
            "missing .dhoct regions must not enqueue disk loads"
        );
        assert_eq!(
            cursor,
            leaves.len(),
            "missing .dhoct regions must advance cursor immediately so generation starts at once"
        );
    }

    #[test]
    fn mesh_priority_orders_nearest_band_then_coarsest_and_sizes_pool() {
        assert_eq!(meshing_threads(4), 1);
        assert_eq!(meshing_threads(8), 1);
        assert_eq!(meshing_threads(16), 3);

        let cam = [0.0, 64.0, 0.0];
        let near_d0 = MeshPriority::for_section(OctreeSectionPos::new(0, 0, 2, 0), cam, 1);
        let near_d2 = MeshPriority::for_section(OctreeSectionPos::new(2, 0, 0, 0), cam, 1);
        let far_d4 = MeshPriority::for_section(OctreeSectionPos::new(4, 2, 0, 0), cam, 1);
        // Same distance band (band 0): coarsest (d2) outranks finest (d0).
        assert!(near_d2 > near_d0);
        // Closer band (band 0) outranks far band even when far is coarser (d4).
        assert!(near_d0 > far_d4);
    }
}
