//! Entities for native server mods (docs/modding/src/how-to/native-mods.md, "Entities"): spawn
//! any entity from its compound as `/summon` does through [`LevelRef::summon`], and move, show or remove
//! the entities Sunrise keeps without simulating them (displays, markers,
//! interactions); `native_display_refs.rs` poses displays.
use super::commands::Target;
#[cfg(test)]
use super::commands::{data::summon_position_ok, place_summoned};
use crate::game::server_side::lan_entities::candidate_entity_id;
use mod_api::{EntityRef, LevelRef, LevelWriteError};
use sunrise_core::geometry::Vec3;
use sunrise_core::nbt::Compound;
#[cfg(test)]
use sunrise_core::nbt::Tag;
use sunrise_gameplay_common::game::commands_common::target_id;
use sunrise_gameplay_common::game::native_hooks::entity_leave_level::GameHooks as _;

/// The id of a summoned stack's root: its command target's, else `first`,
/// the first id handed out, when an entity no command target stands for
/// (`live`) holds it.
fn root_id(target: Option<Target>, first: u32, live: impl Fn(u32) -> bool) -> Option<u32> {
    match target {
        Some(t) => target_id(t),
        None => live(first).then_some(first),
    }
}

impl crate::game::ServerGame<'_> {
    /// Spawns an entity of `kind` (`minecraft:item_display`) at `pos` in the
    /// server level `level` names from `nbt` (its compound, as `/summon
    /// <kind> <pos> <nbt>` takes it; passengers included): its [`EntityRef`].
    /// Routes parked dimensions by handle; inside a Host transaction the summon
    /// into a parked level is journaled under that level. Returns `Ok(None)` for a position
    /// outside `/summon`'s bounds, a chunk that isn't loaded, a kind Sunrise
    /// can't load, one a mod kept out (`native_entity_join_level`), or with
    /// entity ids exhausted. Inside a transaction the handle comes back at
    /// once: a join a mod cancels at the root commit leaves its handle stale.
    pub fn level_summon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        kind: &str,
        pos: [f64; 3],
        nbt: Compound,
    ) -> Result<Option<EntityRef>, LevelWriteError> {
        self.in_handle_level(
            lp,
            level,
            LevelWriteError::Unavailable,
            LevelWriteError::Stale,
            |game, lp| {
                let epoch = game
                    .common
                    .native_lifecycle
                    .epoch()
                    .ok_or(LevelWriteError::Unavailable)?;
                if game.entity_ids_exhausted() {
                    return Ok(None);
                }
                let chunk = ((pos[0].floor() as i32) >> 4, (pos[2].floor() as i32) >> 4);
                if !lp.common.lv.world.chunks.contains_key(&chunk) {
                    return Ok(None);
                }
                let first = candidate_entity_id(game.server.next_entity);
                let deferred = (
                    lp.common.lv.entities.tnts.len(),
                    lp.common.lv.entities.falling.len(),
                    lp.common.lv.entities.rockets.len(),
                );
                let Ok(target) = game.summon_from_compound(lp, kind, pos, nbt) else {
                    return Ok(None);
                };
                // These roots take their id as they load, and a rocket has no command
                // Target variant. Select the newly appended root, never an older waiting entity.
                let root = match kind {
                    "minecraft:tnt" if deferred.0 < lp.common.lv.entities.tnts.len() => {
                        Some(super::entity_residency::assign_resident_core_id!(
                            lp.common.lv.entities.tnts,
                            deferred.0,
                            e,
                            &mut game.server.next_entity,
                            None
                        ))
                    }
                    "minecraft:falling_block"
                        if deferred.1 < lp.common.lv.entities.falling.len() =>
                    {
                        Some(super::entity_residency::assign_resident_core_id!(
                            lp.common.lv.entities.falling,
                            deferred.1,
                            f,
                            &mut game.server.next_entity,
                            Some(&f.attachment_lifetime)
                        ))
                    }
                    "minecraft:firework_rocket"
                        if deferred.2 < lp.common.lv.entities.rockets.len() =>
                    {
                        Some(super::entity_residency::assign_resident_core_id!(
                            lp.common.lv.entities.rockets,
                            deferred.2,
                            e,
                            &mut game.server.next_entity,
                            None
                        ))
                    }
                    _ => None,
                };
                // Otherwise the root is the first entity spawned, also for kinds no
                // command target stands for (experience orbs, end crystals, cushions). An id handed out to an
                // entity a mod then kept out is not given back, so the root must be
                // there.
                let id = root.or_else(|| {
                    root_id(target, first, |id| {
                        lp.common.lv.entities.orbs.iter().any(|o| o.core.id == id)
                            || lp.common.lv.entities.crystals.iter().any(|c| c.id == id)
                            || lp.common.lv.entities.cushions.iter().any(|c| c.id == id)
                    })
                });
                Ok(id.map(|id| EntityRef::new(epoch, id)))
            },
        )
    }
}

/// The entities the walk does not hold: Sunrise keeps these in lists of their own.
#[derive(Clone, Copy)]
enum Apart {
    Crystal(usize),
    Cushion(usize),
    Painting(usize),
    Frame(usize),
    Other(usize),
    Dragon,
}

/// One entity a mod is told of: in the walk, or apart from it.
#[derive(Clone, Copy)]
enum Slot {
    Walk(super::entity::EntityHandle),
    Apart(Apart),
}

/// Entities joining and leaving the level (`native_entity_join_level`,
/// `native_entity_leave_level`), for every kind in the entity walk and the
/// families kept apart from it. Kept out of `native_hooks.rs`, whose lines may not hold macros.
impl crate::game::ServerGame<'_> {
    /// Whether an entity may have joined since the last announcement. A join
    /// in another level may cause one harmless walk of this level.
    fn joins_pending(&self, lp: &crate::game::server_side::ServerTurn) -> bool {
        sunrise_sim::join_seq::JoinSeq::latest() > lp.common.lv.persist.joined_seq
    }
    /// Tells `native_entity_join_level` once for every entity added since the
    /// last call, of any kind, in insertion order. A mod that cancels takes
    /// the entity back out here,
    /// before it ticks again, and `/summon` of it fails (`joins_canceled`).
    /// `loaded_from_disk` is for the entities that came with a chunk. Returns
    /// whether `watch` (an id, or 0) is still in the level. Walks the lists
    /// with static dispatch and allocates nothing but the kind name of an
    /// entity it announces; nothing runs when no mod is loaded, on a client
    /// of a server (which tells nothing), or when nothing is new.
    /// Inside a transaction open in this level, construction is still told now, and the join
    /// at its root commit (`transactions/entities.rs`), with this call's `loaded_from_disk`, in
    /// insertion order and before the transaction's removals take effect; the entity is kept
    /// until then. The same holds for a call a listener makes while that commit is told: its
    /// joins are told after the batch being told. A `through` is the commit's own flush of one
    /// batch, never held.
    pub fn native_joins_flush(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        loaded_from_disk: bool,
        watch: u32,
    ) -> bool {
        self.flush_joins(lp, loaded_from_disk, watch, &[], None)
    }

    /// `addFreshEntity` at a call site that has a specific new row. It does not wait
    /// for an unrelated item still being decided by `item_toss`. The level's journal
    /// can hold the join, but construction still happens at the call.
    pub(in crate::game) fn announce_fresh_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        handle: super::entity::EntityHandle,
        id: u32,
    ) -> bool {
        if !self.common.is_logical_server() || mod_api::__private::mods().is_empty() {
            return true;
        }
        if self.common.hold_announcement(
            &mut lp.common,
            sunrise_gameplay_common::game::transactions::entities::Announcement::FreshJoin {
                handle,
                id,
            },
        ) {
            let kind = self
                .slot_kind_and_position(lp, Slot::Walk(handle))
                .0
                .into_owned();
            self.construct_joining(lp, id, &kind);
            return true;
        }
        self.admit_fresh_join(lp, handle, id)
    }

    /// Admit one fresh row now, either synchronously or when its journal is told.
    pub(in crate::game) fn admit_fresh_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        handle: super::entity::EntityHandle,
        id: u32,
    ) -> bool {
        if self.join_was_announced(lp, id) {
            return true;
        }
        let Some(handle) = self.refresh_entity_handle(lp, id, handle) else {
            return false;
        };
        use sunrise_sim::join_seq::Joined as _;
        let seq = super::entity::with_entity!(lp.common, handle, e => e.join_seq());
        if seq > lp.common.lv.persist.joined_seq {
            lp.common.lv.persist.admitted_joins.push((seq, id));
        }
        self.common.native_lifecycle.admitting_joins.push(id);
        let kept = self.admit_join(lp, Slot::Walk(handle), id, false);
        self.common.native_lifecycle.admitting_joins.pop();
        kept
    }
    /// [`Self::native_joins_flush`], never announcing the entities `removed` names and, with a
    /// `through`, none that joined after it: a root commit's, for the entities its transaction
    /// added and removed, each held flush keeping its own `loaded_from_disk`.
    pub(in crate::game::server_side) fn flush_joins(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        loaded_from_disk: bool,
        watch: u32,
        removed: &[u32],
        through: Option<sunrise_sim::join_seq::JoinSeq>,
    ) -> bool {
        if !self.common.is_logical_server()
            || mod_api::__private::mods().is_empty()
            || !self.joins_pending(lp)
        {
            return true;
        }
        self.assign_pending_join_ids(lp);
        // Read before this call's own announcement is held: it reaches the entities to construct.
        let held_before = self.common.held_joins_through(&lp.common);
        if through.is_none()
            && self.common.hold_announcement(
                &mut lp.common,
                sunrise_gameplay_common::game::transactions::entities::Announcement::Joins {
                    loaded_from_disk,
                    through: sunrise_sim::join_seq::JoinSeq::latest(),
                },
            )
        {
            self.construct_held_join_batch(lp, held_before);
            return true;
        }
        let latest = sunrise_sim::join_seq::JoinSeq::latest();
        let observed = through.map_or(latest, |through| through.min(latest));
        let mut kept = true;
        while let Some((slot, id, seq)) =
            self.next_unannounced(lp, lp.common.lv.persist.joined_seq, removed, through)
        {
            lp.common.lv.persist.joined_seq = seq;
            if !self.admit_join(lp, slot, id, loaded_from_disk) && id == watch {
                kept = false;
            }
        }
        // A held toss is not past yet: the mark stays before it.
        if self.common.native_lifecycle.held_joins.is_empty() {
            lp.common.lv.persist.joined_seq = lp.common.lv.persist.joined_seq.max(observed);
        }
        lp.common
            .lv
            .persist
            .admitted_joins
            .retain(|&(seq, _)| seq > lp.common.lv.persist.joined_seq);
        kept
    }

    /// Files the joins of a commit that unwound before it told them: membership only, no admission hook.
    pub(in crate::game::server_side) fn file_unwound_joins(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        removed: &[u32],
    ) {
        if !self.common.is_logical_server()
            || mod_api::__private::mods().is_empty()
            || !self.joins_pending(lp)
        {
            return;
        }
        self.assign_pending_join_ids(lp);
        let latest = sunrise_sim::join_seq::JoinSeq::latest();
        while let Some((slot, id, seq)) =
            self.next_unannounced(lp, lp.common.lv.persist.joined_seq, removed, Some(latest))
        {
            lp.common.lv.persist.joined_seq = seq;
            let (kind, at) = self.slot_kind_and_position(lp, slot);
            let kind = kind.into_owned();
            if self.refresh_join_slot(lp, id, slot).is_some() {
                self.file_admitted_join(lp, id, kind, at);
            }
        }
        if self.common.native_lifecycle.held_joins.is_empty() {
            lp.common.lv.persist.joined_seq = lp.common.lv.persist.joined_seq.max(latest);
        }
        lp.common
            .lv
            .persist
            .admitted_joins
            .retain(|&(seq, _)| seq > lp.common.lv.persist.joined_seq);
    }

    #[inline(always)]
    fn construct_held_join_batch(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        held_before: sunrise_sim::join_seq::JoinSeq,
    ) {
        // A held toss may have stopped construction before the prior batch ceiling.
        let mut mark = lp.common.lv.persist.joined_seq;
        if self.common.native_lifecycle.held_joins.is_empty() {
            mark = mark.max(held_before);
        }
        while let Some((slot, id, seq)) = self.next_unannounced(lp, mark, &[], None) {
            mark = seq;
            let kind = self.slot_kind_and_position(lp, slot).0.into_owned();
            self.construct_joining(lp, id, &kind);
        }
    }

    /// The shared `PersistentEntitySectionManager.addEntity` boundary, for a fresh
    /// row or for a row waiting in a batch. NeoForge asks `EntityJoinLevelEvent`
    /// before filing the entity in its section.
    fn admit_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        slot: Slot,
        id: u32,
        loaded_from_disk: bool,
    ) -> bool {
        let (kind, at) = self.slot_kind_and_position(lp, slot);
        let kind = kind.into_owned();
        let mut canceled = false;
        let dimension = lp.common.lv.dim().id();
        #[cfg(any(test, feature = "state-digest"))]
        self.common.native_lifecycle.membership_admissions.push(id);
        let admission = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.construct_joining(lp, id, &kind);
            #[cfg(test)]
            super::resident_walk_tests::probe_batch_admission(self, lp, id);
            // No lifecycle epoch means no mod is loaded to hear it.
            if let Some(epoch) = self.common.native_lifecycle.epoch() {
                self.native_entity_join_level(
                    lp,
                    dimension,
                    &kind,
                    [at.x, at.y, at.z],
                    loaded_from_disk,
                    mod_api::EntityRef::new(epoch, id),
                    &mut canceled,
                );
            }
            #[cfg(any(test, feature = "test-support"))]
            {
                use super::pending_births::escaping_fault::{self, At};
                escaping_fault::reach(At::Admission, id);
            }
        }));
        #[cfg(any(test, feature = "state-digest"))]
        self.common.native_lifecycle.membership_admissions.pop();
        let spawn = self
            .common
            .native_lifecycle
            .pending_item_spawns
            .iter()
            .position(|entry| entry.0 == id)
            .map(|index| {
                self.common
                    .native_lifecycle
                    .pending_item_spawns
                    .remove(index)
            });
        if canceled || admission.is_err() {
            self.retire_refused_join(lp, slot, id, &admission);
            if let Err(payload) = admission {
                std::panic::resume_unwind(payload);
            }
            lp.common.lv.persist.joins_canceled += 1;
            return false;
        }
        if self.refresh_join_slot(lp, id, slot).is_some() {
            // A teleported candidate already went through admission in its destination.
            self.file_admitted_join(lp, id, kind, at);
            if let Some((id, item, count, position)) = spawn {
                self.native_item_spawn(lp, id, &item, count, position);
            }
        }
        true
    }

    #[inline(always)]
    fn file_admitted_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        kind: String,
        at: Vec3,
    ) {
        self.remember_join(lp, id, kind);
        self.entity_section_joined(lp, id, [at.x, at.y, at.z]);
    }

    /// `Entity.<init>` comes before `addFreshEntity`: an entity that started on a path that
    /// doesn't tell it (`entity_initialization.rs`) is told here.
    fn construct_joining(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        kind: &str,
    ) {
        self.initialize_entity(lp, mod_api::Holder::Entity(id), kind);
        // Constructor writes were canonical but unbound before insertion.
        // The real lifetime is now resident, before join listeners query it.
        if self
            .common
            .entity_attachments
            .get(&id)
            .is_some_and(|map| map.has_index_entries())
            && let Err(error) = self.bind_resident_entity_attachments(lp, id)
        {
            log::warn!("constructor attachment binding failed for entity {id}: {error:?}");
        }
    }

    pub fn assign_pending_join_ids(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        self.assign_dragon_and_crystal_ids(lp);
        use super::entity_residency::assign_resident_core_ids;
        assign_resident_core_ids!(
            lp.common.lv.entities.tnts,
            t,
            &mut self.server.next_entity,
            None
        );
        assign_resident_core_ids!(
            lp.common.lv.entities.falling,
            f,
            &mut self.server.next_entity,
            Some(&f.attachment_lifetime)
        );
        assign_resident_core_ids!(
            lp.common.lv.entities.projectiles,
            p,
            &mut self.server.next_entity,
            Some(&p.attachment_lifetime)
        );
        assign_resident_core_ids!(
            lp.common.lv.entities.tridents,
            t,
            &mut self.server.next_entity,
            None
        );
        assign_resident_core_ids!(
            lp.common.lv.entities.rockets,
            r,
            &mut self.server.next_entity,
            None
        );
    }
    /// The entity inserted earliest after `mark` (and, with a `through`, no later than it), but
    /// the `skipped`.
    fn next_unannounced(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        mark: sunrise_sim::join_seq::JoinSeq,
        skipped: &[u32],
        through: Option<sunrise_sim::join_seq::JoinSeq>,
    ) -> Option<(Slot, u32, sunrise_sim::join_seq::JoinSeq)> {
        use super::entity::Entity;
        use sunrise_sim::join_seq::{JoinSeq, Joined};
        let mut best: Option<(Slot, u32, JoinSeq)> = None;
        let mut offer = |slot: Slot, id: u32, seq: JoinSeq| {
            if skipped.contains(&id)
                || lp
                    .common
                    .lv
                    .persist
                    .removals
                    .iter()
                    .chain(lp.common.lv.persist.destroying_vehicles.iter())
                    .any(|target| target_id(*target) == Some(id))
            {
                return;
            }
            if seq > mark
                && through.is_none_or(|through| seq <= through)
                && best.is_none_or(|(_, _, previous)| seq < previous)
                && !self.common.native_lifecycle.admitting_joins.contains(&id)
                && !self.join_was_announced(lp, id)
            {
                best = Some((slot, id, seq));
            }
        };
        for handle in self.entity_handles(&lp.common) {
            let (id, seq) =
                super::entity::with_entity!(lp.common, handle, e => (e.id(), e.join_seq()));
            offer(Slot::Walk(handle), id, seq);
        }
        for (i, c) in lp.common.lv.entities.crystals.iter().enumerate() {
            offer(Slot::Apart(Apart::Crystal(i)), c.id, c.join);
        }
        for (i, c) in lp.common.lv.entities.cushions.iter().enumerate() {
            offer(Slot::Apart(Apart::Cushion(i)), c.id, c.join);
        }
        for (i, p) in lp.common.lv.entities.paintings.iter().enumerate() {
            offer(Slot::Apart(Apart::Painting(i)), p.id, p.join);
        }
        for (i, f) in lp.common.lv.entities.item_frames.iter().enumerate() {
            offer(Slot::Apart(Apart::Frame(i)), f.id, f.join);
        }
        if let Some(d) = lp.common.lv.entities.dragon.as_ref() {
            offer(Slot::Apart(Apart::Dragon), d.id, d.join);
        }
        for (i, other) in lp
            .lv
            .others
            .0
            .iter()
            .enumerate()
            .filter(|(_, e)| !super::general::quarantined_kind(&e.kind))
        {
            offer(Slot::Apart(Apart::Other(i)), other.id, other.join);
        }
        // A toss still being asked (`item_toss`) ends the flush: it and what joined after wait.
        best.filter(|&(_, id, _)| !self.common.native_lifecycle.held_joins.contains(&id))
    }

    fn join_was_announced(&self, lp: &crate::game::server_side::ServerTurn, id: u32) -> bool {
        lp.common
            .lv
            .persist
            .live
            .binary_search_by_key(&id, |entry| entry.0)
            .is_ok()
            || lp
                .common
                .lv
                .persist
                .admitted_joins
                .iter()
                .any(|&(_, admitted)| admitted == id)
    }

    fn remember_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        kind: String,
    ) {
        let index = lp
            .common
            .lv
            .persist
            .live
            .binary_search_by_key(&id, |entry| entry.0)
            .unwrap_or_else(|i| i);
        lp.common.lv.persist.live.insert(index, (id, kind, true));
    }
    /// The type id and position a mod is told of.
    fn slot_kind_and_position<'a>(
        &self,
        lp: &'a crate::game::server_side::ServerTurn,
        slot: Slot,
    ) -> (std::borrow::Cow<'a, str>, Vec3) {
        use super::entity::Entity;
        let block = |p: [i32; 3]| {
            Vec3::new(
                f64::from(p[0]) + 0.5,
                f64::from(p[1]) + 0.5,
                f64::from(p[2]) + 0.5,
            )
        };
        match slot {
            Slot::Walk(h) => {
                super::entity::with_entity!(lp.common, h, e => (e.native_type(), e.position()))
            }
            Slot::Apart(Apart::Crystal(i)) => (
                "minecraft:end_crystal".into(),
                lp.common.lv.entities.crystals[i].position,
            ),
            Slot::Apart(Apart::Cushion(i)) => (
                "minecraft:cushion".into(),
                lp.common.lv.entities.cushions[i].position,
            ),
            Slot::Apart(Apart::Painting(i)) => (
                "minecraft:painting".into(),
                block(lp.common.lv.entities.paintings[i].pos),
            ),
            Slot::Apart(Apart::Frame(i)) => {
                let f = &lp.common.lv.entities.item_frames[i];
                let kind = if f.glow {
                    "minecraft:glow_item_frame"
                } else {
                    "minecraft:item_frame"
                };
                (kind.into(), block(f.pos))
            }
            Slot::Apart(Apart::Other(i)) => (
                lp.lv.others.0[i].kind.as_str().into(),
                lp.lv.others.0[i].position,
            ),
            Slot::Apart(Apart::Dragon) => (
                "minecraft:ender_dragon".into(),
                lp.common
                    .lv
                    .entities
                    .dragon
                    .as_ref()
                    .map_or(Vec3::ZERO, |d| d.position),
            ),
        }
    }

    fn refresh_join_slot(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
        slot: Slot,
    ) -> Option<Slot> {
        let apart = match slot {
            Slot::Walk(handle) => {
                return self.refresh_entity_handle(lp, id, handle).map(Slot::Walk);
            }
            Slot::Apart(Apart::Crystal(_)) => lp
                .common
                .lv
                .entities
                .crystals
                .iter()
                .position(|e| e.id == id)
                .map(Apart::Crystal),
            Slot::Apart(Apart::Cushion(_)) => lp
                .common
                .lv
                .entities
                .cushions
                .iter()
                .position(|e| e.id == id)
                .map(Apart::Cushion),
            Slot::Apart(Apart::Painting(_)) => lp
                .common
                .lv
                .entities
                .paintings
                .iter()
                .position(|e| e.id == id)
                .map(Apart::Painting),
            Slot::Apart(Apart::Frame(_)) => lp
                .common
                .lv
                .entities
                .item_frames
                .iter()
                .position(|e| e.id == id)
                .map(Apart::Frame),
            Slot::Apart(Apart::Other(_)) => lp
                .lv
                .others
                .0
                .iter()
                .position(|e| e.id == id)
                .map(Apart::Other),
            Slot::Apart(Apart::Dragon) => lp
                .common
                .lv
                .entities
                .dragon
                .as_ref()
                .filter(|e| e.id == id)
                .map(|_| Apart::Dragon),
        };
        apart.map(Slot::Apart)
    }
    #[inline(always)]
    fn retire_refused_join(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        slot: Slot,
        id: u32,
        admission: &std::thread::Result<()>,
    ) {
        // A listener may have changed which row occupies the original index.
        if let Some(slot) = self.refresh_join_slot(lp, id, slot) {
            let retained = admission.is_ok()
                && matches!(slot, Slot::Walk(super::entity::EntityHandle::Mob(index))
                    if self.detach_natural_candidate(lp, id, index));
            if !retained {
                self.discard_slot(lp, slot, id);
            }
        }
        self.forget_entity(lp, id);
    }

    /// Takes the entity out of the level, before it ever ticked.
    fn discard_slot(&mut self, lp: &mut crate::game::server_side::ServerTurn, slot: Slot, id: u32) {
        match slot {
            // A listener can cause another join or a removal; resolve by id
            // rather than discarding whatever now occupies the old index.
            Slot::Walk(hint) => {
                if let Some(handle) = self.refresh_entity_handle(lp, id, hint) {
                    self.discard_entity(lp, handle);
                }
            }
            Slot::Apart(Apart::Crystal(i)) => drop(lp.common.lv.entities.crystals.remove(i)),
            Slot::Apart(Apart::Cushion(i)) => drop(lp.common.lv.entities.cushions.remove(i)),
            Slot::Apart(Apart::Painting(i)) => drop(lp.common.lv.entities.paintings.remove(i)),
            Slot::Apart(Apart::Frame(i)) => drop(lp.common.lv.entities.item_frames.remove(i)),
            Slot::Apart(Apart::Dragon) => self.discard_resident_dragon(lp),
            Slot::Apart(Apart::Other(i)) => drop(lp.lv.others.0.remove(i)),
        }
    }
    /// Entities that were moved, not added (a portal's arrival keeps being
    /// silent): everything now in the level counts as announced, and will
    /// be told when it leaves.
    pub fn native_joins_skip(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let observed = sunrise_sim::join_seq::JoinSeq::latest();
        if self.common.is_logical_server() && !mod_api::__private::mods().is_empty() {
            self.assign_pending_join_ids(lp);
            while let Some((slot, id, seq)) =
                self.next_unannounced(lp, lp.common.lv.persist.joined_seq, &[], None)
            {
                lp.common.lv.persist.joined_seq = seq;
                let kind = self.slot_kind_and_position(lp, slot).0.into_owned();
                self.remember_join(lp, id, kind);
            }
        }
        lp.common.lv.persist.joined_seq = lp.common.lv.persist.joined_seq.max(observed);
        lp.common
            .lv
            .persist
            .admitted_joins
            .retain(|&(seq, _)| seq > lp.common.lv.persist.joined_seq);
    }
    /// An entity taken out of the level without leaving it (an item through
    /// an End gateway): forgotten, not told of.
    pub(in crate::game::server_side) fn native_leave_skip(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        self.entity_section_forget(lp, id);
        if let Ok(i) = lp.common.lv.persist.live.binary_search_by_key(&id, |l| l.0) {
            lp.common.lv.persist.live.remove(i);
        }
    }
    /// Entity `id` has left the level: told once, if mods were told it joined.
    pub fn native_entity_left(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        if self.common.hold_announcement(
            &mut lp.common,
            sunrise_gameplay_common::game::transactions::entities::Announcement::Left(id),
        ) {
            return;
        }
        self.entity_left_now(lp, id);
    }
    /// [`Self::native_entity_left`] told now, though a transaction or a commit holds the rest:
    /// the root commit's own telling.
    pub(in crate::game::server_side) fn entity_left_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        self.entity_section_forget(lp, id);
        if let Ok(i) = lp.common.lv.persist.live.binary_search_by_key(&id, |l| l.0) {
            let (id, kind, _) = lp.common.lv.persist.live.remove(i);
            let dimension = lp.common.lv.dim().id();
            self.native_entity_leave_level(lp, dimension, id, &kind);
        }
    }
    /// Tells `native_entity_leave_level` for every announced entity that is
    /// no longer in any list (died, despawned, picked up, burnt, blown up, gone
    /// through a portal, unloaded), lowest id first. Marks the entities still
    /// there in the registry and tells the rest: no allocation, and nothing
    /// runs when no mod is loaded or none was announced.
    pub fn native_leaves_flush(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        self.native_removals_flush(lp);
        if lp.common.lv.persist.live.is_empty()
            || self.common.hold_announcement(
                &mut lp.common,
                sunrise_gameplay_common::game::transactions::entities::Announcement::Leaves,
            )
        {
            return;
        }
        self.leaves_now(lp);
    }
    /// [`Self::native_leaves_flush`] past its guards and told now, though a transaction or a
    /// commit holds the rest: the root commit's own telling.
    pub(in crate::game::server_side) fn leaves_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        use super::entity::Entity;
        for l in &mut lp.common.lv.persist.live {
            l.2 = false;
        }
        let live = &mut lp.common.lv.persist.live;
        let mut seen = |id: u32| {
            if let Ok(i) = live.binary_search_by_key(&id, |l| l.0) {
                live[i].2 = true;
            }
        };
        super::entity::for_each_entity!(super::entity::entity_lists_of!(lp.common), e => {
            seen(e.id());
        });
        lp.common
            .lv
            .entities
            .crystals
            .iter()
            .for_each(|c| seen(c.id));
        lp.common
            .lv
            .entities
            .cushions
            .iter()
            .for_each(|c| seen(c.id));
        lp.common
            .lv
            .entities
            .paintings
            .iter()
            .for_each(|p| seen(p.id));
        lp.common
            .lv
            .entities
            .item_frames
            .iter()
            .for_each(|f| seen(f.id));
        lp.lv.others.0.iter().for_each(|e| seen(e.id));
        if let Some(d) = lp.common.lv.entities.dragon.as_ref() {
            seen(d.id);
        }
        while let Some(i) = lp.common.lv.persist.live.iter().position(|l| !l.2) {
            let (id, kind, _) = lp.common.lv.persist.live.remove(i);
            self.entity_section_forget(lp, id);
            let dimension = lp.common.lv.dim().id();
            self.native_entity_leave_level(lp, dimension, id, &kind);
        }
    }
}

use sunrise_gameplay_common::game::entity_initialization_common::EntityInitializationCommonGameExt1 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_gameplay_common::game::SideGame as _;
    use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
    use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

    // NBT loads assign ids; reinstall an unbound payload as a pending owner.

    #[test]
    fn a_passenger_without_a_position_stands_where_the_stack_is_summoned() {
        let mut rider = Compound::new();
        rider.insert("id".into(), Tag::String("minecraft:pig".into()));
        let mut root = Compound::new();
        root.insert("id".into(), Tag::String("minecraft:pig".into()));
        root.insert("Passengers".into(), Tag::List(vec![Tag::Compound(rider)]));
        let mut tag = Tag::Compound(root);
        place_summoned(&mut tag, [1.5, 70.0, -2.5]);
        let pos = Tag::List(
            [1.5, 70.0, -2.5]
                .map(|v: f64| Tag::Double(v.to_bits()))
                .to_vec(),
        );
        let Tag::Compound(root) = &tag else { panic!() };
        assert_eq!(root.get(&"Pos".into()), Some(&pos));
        let Some(Tag::List(riders)) = root.get(&"Passengers".into()) else {
            panic!("no passengers");
        };
        let Tag::Compound(rider) = &riders[0] else {
            panic!()
        };
        assert_eq!(rider.get(&"Pos".into()), Some(&pos));
    }

    #[test]
    fn an_orb_root_has_an_id_only_while_it_is_in_the_level() {
        // Spawned: the orb holds the first id.
        assert_eq!(root_id(None, 36, |id| id == 36), Some(36));
        // A mod kept it out: id 36 was handed out, but no entity holds it.
        assert_eq!(root_id(None, 36, |_| false), None);
        // A command target answers for itself.
        assert_eq!(root_id(Some(Target::Mob(40)), 36, |_| false), Some(40));
        assert_eq!(root_id(Some(Target::Player), 36, |_| true), None);
    }

    #[test]
    fn summon_positions_are_summons() {
        assert!(summon_position_ok([0.5, 64.0, 0.5]));
        assert!(summon_position_ok([-3.0e7, 64.0, 0.5]));
        assert!(!summon_position_ok([3.0e7, 64.0, 0.5]));
        assert!(!summon_position_ok([0.5, f64::NAN, 0.5]));
    }

    #[test]
    #[ignore = "daily"]
    fn receiver_summon_refuses_a_tree_with_a_resident_passenger_uuid() {
        use sunrise_core::nbt::parse_snbt;
        use sunrise_level::chunk::Chunk;

        crate::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
            lp.common.lv
                .world
                .chunks
                .insert((0, 0), std::sync::Arc::new(Chunk::empty(0, 0)));
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            let compound = |s| match parse_snbt(s).unwrap().0 {
                Tag::Compound(c) => c,
                _ => panic!("expected a compound"),
            };
            let existing = level
                .summon(
                    &mut game.at(lp),
                    "minecraft:pig",
                    [1.5, 70.0, 1.5],
                    compound("{UUID:[I;22,33,44,55]}"),
                )
                .unwrap()
                .unwrap();
            let next = game.server.next_entity;
            let tree = compound(
                r#"{UUID:[I;11,22,33,44],Passengers:[{id:"minecraft:pig",UUID:[I;22,33,44,55]}]}"#,
            );
            assert_eq!(
                level.summon(&mut game.at(lp), "minecraft:pig", [2.5, 70.0, 1.5], tree),
                Ok(None)
            );
            assert_eq!(
                lp.common.lv
                    .entities
                    .mobs
                    .iter()
                    .map(|mob| mob.core.id)
                    .collect::<Vec<_>>(),
                [existing.id()]
            );
            assert_eq!(
                game.server.next_entity, next,
                "not even the root entered construction"
            );
        })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn summon_into_parked_level_uses_level_handle_and_refuses_in_transaction() {
        use sunrise_gameplay_common::game::Dim;
        use sunrise_level::chunk::Chunk;

        crate::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((0, 0), std::sync::Arc::new(Chunk::empty(0, 0)));
                let overworld = game.level(lp, "minecraft:overworld").unwrap();
                let nether = Dim::Nether;
                (lp.common.lv.dim() != nether && !game.common.options.execution_role.is_client())
                    .then_some(lp.common.lv.dim())
                    .filter(|_| game.set_root_dim(lp, nether).is_ok())
                    .expect("entered nether");
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((0, 0), std::sync::Arc::new(Chunk::empty(0, 0)));

                game.storage_scope(lp, |game, lp, _| {
                    assert!(
                        overworld
                            .summon(
                                &mut game.at(lp),
                                "minecraft:pig",
                                [1.5, 70.0, 1.5],
                                Compound::new()
                            )
                            .unwrap()
                            .is_some()
                    );
                    ((), false)
                });

                let pig = overworld
                    .summon(
                        &mut game.at(lp),
                        "minecraft:pig",
                        [1.5, 70.0, 1.5],
                        Compound::new(),
                    )
                    .unwrap()
                    .expect("summoned in parked overworld");
                assert_eq!(lp.common.lv.dim(), nether);
                assert!(lp.common.lv.entities.mobs.is_empty());
                assert!(
                    game.server
                        .levels
                        .0
                        .home(Dim::Overworld)
                        .map(|l| &*l.common.entities.mobs)
                        .unwrap()
                        .iter()
                        .any(|mob| mob.core.id == pig.id())
                );

                let stale_epoch = mod_api::WorldEpoch::new(
                    game.common
                        .native_lifecycle
                        .epoch()
                        .unwrap()
                        .get()
                        .wrapping_add(1),
                );
                let stale = LevelRef::new(stale_epoch, mod_api::DimensionKey::OVERWORLD);
                assert_eq!(
                    stale.summon(
                        &mut game.at(lp),
                        "minecraft:pig",
                        [1.5, 70.0, 1.5],
                        Compound::new()
                    ),
                    Err(LevelWriteError::Stale)
                );

                (lp.common.lv.dim() != Dim::Overworld
                    && !game.common.options.execution_role.is_client())
                .then_some(lp.common.lv.dim())
                .filter(|_| game.set_root_dim(lp, Dim::Overworld).is_ok())
                .expect("entered Overworld");
                assert_eq!(game.entity(lp, pig.id()), Some(pig));
            })
        });
    }
}

#[cfg(test)]
mod departure_order_tests {
    use super::*;
    use crate::game::{
        native_entity_refs::tests::with_resident_game, natural_spawning::NaturalAdmission,
    };
    use sunrise_sim::mobs::Mob;

    #[test]
    #[ignore = "daily"]
    fn refused_join_detaches_a_vetoed_candidate_before_forgetting_and_drops_a_panicking_one() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                for admission in [
                    Ok(()),
                    Err(Box::new("join panicked") as Box<dyn std::any::Any + Send>),
                ] {
                    let id = game.take_entity_id();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind.clone(), Vec3::ZERO, 0.0));
                    game.server.natural_admission = Some(NaturalAdmission::Placed {
                        level: lp.common.lv.dim(),
                        id,
                        join: lp.common.lv.entities.mobs[0].core.join,
                    });
                    lp.common.lv.persist.raw.insert(
                        id,
                        Tag::compound([("Tags", Tag::List(vec![Tag::String("candidate".into())]))]),
                    );

                    game.retire_refused_join(
                        lp,
                        Slot::Walk(super::super::entity::EntityHandle::Mob(0)),
                        id,
                        &admission,
                    );

                    match &game.server.natural_admission {
                        Some(NaturalAdmission::Detached(mob)) if admission.is_ok() => {
                            assert_eq!(mob.extra.spawn_tags, ["candidate"]);
                        }
                        Some(NaturalAdmission::Placed { id: candidate, .. })
                            if admission.is_err() =>
                        {
                            assert_eq!(*candidate, id);
                        }
                        _ => panic!("wrong natural candidate ownership after refusal"),
                    }
                    assert!(lp.common.lv.entities.mobs.is_empty());
                    assert!(!lp.common.lv.persist.raw.contains_key(&id));
                }
            })
        });
    }
}
