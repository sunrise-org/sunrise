//! Entity and level handles for native server mods (docs/modding/src/how-to/native-mods.md,
//! "Entity and level handles", #7387): `entity(id)` turns an event's
//! entity id into an `EntityRef`, and each `native_entity_*` helper reads the
//! entity a handle names. They read where the world is simulated: on a client,
//! with no world open, or for a handle of an earlier open, they return `None`,
//! except the reads marked side `both` (`entity`, `level`, `entity_position`,
//! `entity_rotation`, `entity_delta_movement`), which on a client answer from its own
//! copy: the local player and the entities the server told it of, in the level
//! it shows. The entities are those of the level in place (the one a hook runs
//! in) and the server's players, whatever their level.
use sunrise_gameplay_common::game::GameGameExt3;
#[path = "native_entity_refs/death_loot.rs"]
pub(in crate::game) mod death_loot;
#[path = "native_entity_refs/dragon_query.rs"]
pub(in crate::game) mod dragon_query;
#[path = "native_entity_refs/save_lending.rs"]
pub(in crate::game) mod save_lending;
#[allow(unused_imports)]
use super::{commands::Target, entity::Entity, pick_entity_common::aabb_extents};
#[allow(unused_imports)]
use core::ops::ControlFlow;
#[allow(unused_imports)]
use mod_api::{
    BlockFace, BlockShapeKind, BlockUpdateFlags, ClipBlock, ClipFluid, ClipHit, DimensionKey,
    EntityRayHit, EntityRef, LevelReadError, LevelRef, LevelWriteError, NeighbourUpdate,
};
#[allow(unused_imports)]
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::commands_common::target_id;
#[allow(unused_imports)]
use sunrise_gameplay_common::game::transactions::After;
#[allow(unused_imports)]
use sunrise_items::items::ItemStack;
use sunrise_level::chunk::{CellAppearance, CellEdit};
#[allow(unused_imports)]
use sunrise_sim::join_seq::{
    JoinList, JoinSeq, Joined,
    residency::table::{EntityLookup, Location, SectionSearch},
};
#[allow(unused_imports)]
use sunrise_world::registry::BlockStateId;

pub(in crate::game) fn entity_section_accessible(
    chunks: &sunrise_level::chunk_map::ChunkMap,
    [x, _, z]: [f64; 3],
) -> bool {
    x.is_finite()
        && z.is_finite()
        && chunks.contains_key(&(
            sunrise_core::mth::floor(x) >> 4,
            sunrise_core::mth::floor(z) >> 4,
        ))
}

pub(in crate::game::server_side) fn list_query_body<T: Entity + Joined, const DIRECT: bool>(
    list: &JoinList<T, DIRECT>,
    join: JoinSeq,
) -> Option<Aabb> {
    let entity = list.get(list.locate(join)?)?;
    (!entity.is_removed()).then(|| entity.bounds())
}

impl crate::game::ServerGame<'_> {
    /// `ServerLevel.getEntity(UUID)` for [`LevelRef::entity_by_uuid`]: the level's UUID index,
    /// in place or parked, then the same resolution and visibility as any handle of that level.
    pub fn level_entity_by_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        uuid: mod_api::EntityUuid,
    ) -> Option<EntityRef> {
        self.native_level_world(lp, level)?;
        let dimension = level.dimension();
        let uuid = sunrise_sim::lan::playerdata::uuid_ints(uuid.0);
        let mut after = None;
        loop {
            let id = self
                .common
                .resident_entities
                .table
                .borrow_mut()
                .level_uuid_candidate(dimension, uuid, after)?;
            let entity = EntityRef::new(level.epoch(), id.get());
            // The level in place asks that the entity's section is accessible, as `entity` does;
            // a parked level's sections are not read here.
            if let Ok((target, _)) = self.resolve_server_entity_in(lp, entity, dimension)
                && self.resident_source_target_visible(lp, dimension, target)
                && (dimension != lp.common.lv.dim().key()
                    || self.entity_target_accessible(lp, target))
            {
                return Some(entity);
            }
            // A queued departure can overlap a replacement with the same UUID.
            after = Some(id);
        }
    }
    pub(in crate::game::server_side) fn level_entity_candidates<'a>(
        &'a self,
        lp: &'a crate::game::server_side::ServerTurn,
        level: LevelRef,
    ) -> impl Iterator<Item = EntityRef> + 'a {
        let mut after = None;
        std::iter::from_fn(move || {
            // Copy the key and release the residency borrow before resolution or a visitor.
            let key = self
                .common
                .resident_entities
                .table
                .borrow_mut()
                .level_entity_candidate_after(level.dimension(), after)?;
            after = Some(key);
            Some(key.1.get())
        })
        .filter(move |id| {
            !lp.common
                .lv
                .persist
                .removals
                .iter()
                .chain(lp.common.lv.persist.destroying_vehicles.iter())
                .any(|target| target_id(*target) == Some(*id))
        })
        .map(move |id| EntityRef::new(level.epoch(), id))
    }

    /// Visit lookup members of the active server level, without spatial filtering.
    pub(in crate::game) fn level_visit_all_entities(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        visit: &mut dyn FnMut(EntityRef) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, LevelReadError> {
        if !self.common.is_logical_server() {
            return Err(LevelReadError::Unavailable);
        }
        if !self.level_handle_current(lp, level) {
            return Err(LevelReadError::Stale);
        }
        if level.dimension() != lp.common.lv.dim().key() {
            return Err(LevelReadError::Unavailable);
        }

        for entity in self.level_entity_candidates(lp, level) {
            if self
                .native_entity_target(lp, entity)
                .is_some_and(|target| self.entity_target_accessible(lp, target))
                && visit(entity).is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }
    /// Engine callers that mutate after querying need a snapshot of the matching handles.
    pub(in crate::game::server_side) fn level_entities_in(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        min: [f64; 3],
        max: [f64; 3],
    ) -> Option<Vec<EntityRef>> {
        let mut entities = Vec::new();
        let _ = self
            .level_visit_entities_in(lp, level, min, max, &mut |entity| {
                entities.push(entity);
                ControlFlow::Continue(())
            })
            .ok()?;
        Some(entities)
    }

    /// Where `entity` is resident on the server (`EntityPartState` / `EntityResidency`).
    pub(in crate::game) fn server_entity_residency(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> mod_api::EntityResidency {
        use mod_api::EntityResidency;
        if self.common.native_lifecycle.epoch() != Some(entity.epoch()) {
            return EntityResidency::Gone;
        }
        match self.server_resident_entity(lp, entity.id()) {
            EntityLookup::Found { location, .. } => {
                if location.owner.dimension == lp.common.lv.dim().key() {
                    EntityResidency::InPlace
                } else {
                    EntityResidency::OtherLevel
                }
            }
            EntityLookup::Taken => EntityResidency::Busy,
            EntityLookup::Missing => EntityResidency::Gone,
        }
    }

    pub(in crate::game) fn entity_position_accessible(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        pos: [f64; 3],
    ) -> bool {
        entity_section_accessible(&lp.common.lv.world.chunks, pos)
    }

    /// Whether `target` is discoverable through `LevelEntityGetter`
    /// (`PersistentEntitySectionManager.visibleEntityStorage` /
    /// `EntitySectionStorage.getEntities`): players are always ticking
    /// (`Player.isAlwaysTicking`), while other entities require an accessible
    /// section.
    pub(in crate::game) fn entity_target_accessible(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        target: Target,
    ) -> bool {
        match target {
            Target::Player | Target::Guest(_) => true,
            Target::DragonPart(_) => lp.common.lv.entities.dragon.as_ref().is_some_and(|d| {
                self.entity_position_accessible(lp, [d.position.x, d.position.y, d.position.z])
            }),
            _ => self
                .target_position(lp, target)
                .is_some_and(|pos| self.entity_position_accessible(lp, pos)),
        }
    }

    /// Visit intersecting, readable entities in `ServerLevel.getEntities` query order.
    pub(in crate::game) fn server_level_visit_entities_in(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        min: [f64; 3],
        max: [f64; 3],
        visit: &mut dyn FnMut(EntityRef) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, LevelReadError> {
        if !self.level_handle_current(lp, level) {
            return Err(LevelReadError::Stale);
        }
        if !min.iter().chain(&max).all(|v| v.is_finite())
            || level.dimension() != lp.common.lv.dim().key()
        {
            return Err(LevelReadError::Unavailable);
        }
        let bounds = Aabb::new(
            Vec3::new(min[0], min[1], min[2]),
            Vec3::new(max[0], max[1], max[2]),
        );
        let search = SectionSearch::new(bounds);
        self.file_server_section_members(lp, level);
        let mut after = None;
        loop {
            let candidate = self
                .common
                .resident_entities
                .table
                .borrow()
                .level_section_candidate_after(level.dimension(), search, after);
            let Some(key) = candidate else { break };
            after = Some(key);
            let (_, (_, id)) = key;
            let entity = EntityRef::new(level.epoch(), id.get());
            if let Some((target, Some(at))) = self.native_entity_target_with_location(lp, entity)
                && self.entity_target_accessible(lp, target)
                && self
                    .query_body(lp, target, at.join, true)
                    .is_some_and(|body| bounds.intersects(body))
                && visit(entity).is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(self.visit_dragon_query_parts(lp, bounds, &mut |id| {
            let entity = EntityRef::new(level.epoch(), id);
            if self
                .native_entity_target(lp, entity)
                .is_some_and(|target| self.entity_target_accessible(lp, target))
            {
                visit(entity)
            } else {
                ControlFlow::Continue(())
            }
        }))
    }

    /// [`LevelRef::visit_entities_in_parked`]: `server_level_visit_entities_in` with `level` in
    /// place for the visit, each entity given with its position (`Entity.position`). A level
    /// other than the one in place is entered and left as `/execute in` enters it
    /// (`server.getLevel(key).getEntities`); a transaction does not refuse it.
    #[inline(always)]
    pub fn level_visit_entities_in_parked(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        min: [f64; 3],
        max: [f64; 3],
        visit: &mut dyn FnMut(EntityRef, [f64; 3]) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, LevelReadError> {
        self.in_handle_level(
            lp,
            level,
            LevelReadError::Unavailable,
            LevelReadError::Stale,
            |game, lp| {
                let game = &*game;
                let lp = &*lp;
                game.server_level_visit_entities_in(lp, level, min, max, &mut |entity| match game
                    .entity_position(lp, entity)
                {
                    Some(position) => visit(entity, position),
                    None => ControlFlow::Continue(()),
                })
            },
        )
    }

    /// What `entity` names in a parked level: a visible, non-player entity admitted to a loaded
    /// level other than the one in place. None for an entity of the level in place, a player
    /// (players are server-wide), a dragon part, a stale handle or on a client.
    #[inline(always)]
    pub(in crate::game) fn parked_entity_target(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<Target> {
        if !self.common.is_logical_server()
            || self.common.native_lifecycle.epoch() != Some(entity.epoch())
            || self.server.held_out.contains(&entity.id())
        {
            return None;
        }
        let EntityLookup::Found { location, value } = self.server_resident_entity(lp, entity.id())
        else {
            return None;
        };
        (!matches!(
            value,
            Target::Player | Target::Guest(_) | Target::DragonPart(_)
        ) && location.owner.dimension != lp.common.lv.dim().key()
            && self.resident_source_target_visible(lp, location.owner.dimension, value))
        .then_some(value)
    }

    /// File the rows admitted since the last query. One walk over the families files every
    /// member they hold at its position; only the rows no family walk reaches resolve one by one.
    pub(in crate::game::server_side) fn file_server_section_members(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
    ) {
        let table = &self.common.resident_entities.table;
        if !table
            .borrow_mut()
            .has_unfiled_section_members(level.dimension())
        {
            return;
        }
        {
            let mut table = table.borrow_mut();
            crate::game::server_side::pick_entity_server::visit_server_section_members(
                lp,
                self,
                &mut |_, _, id, position| {
                    if let Some(id) = std::num::NonZeroU32::new(id) {
                        table.file_section_member(id, position);
                    }
                },
            );
        }
        let mut after = None;
        loop {
            let next = table
                .borrow_mut()
                .unfiled_section_candidate_after(level.dimension(), after);
            let Some(id) = next else { break };
            after = Some(id);
            let entity = EntityRef::new(level.epoch(), id.get());
            if let Some(target) = self.native_entity_target(lp, entity)
                && let Some(position) = self.target_position(lp, target)
            {
                table.borrow_mut().file_section_member(id, position);
            }
        }
    }

    pub(in crate::game::server_side) fn query_body(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        target: Target,
        join: JoinSeq,
        server: bool,
    ) -> Option<Aabb> {
        match target {
            Target::Player if self.common.mode_id(&lp.common) != 3 => {
                let guest = self.native_target_guest(lp, target)?;
                if !guest.participates_in_player_simulation() || !guest.placed {
                    return None;
                }
                lp.common.pl.player.as_ref().map(|p| p.bounds())
            }
            Target::Guest(conn) => self
                .command_guest_read(lp, conn)
                .filter(|guest| {
                    guest.participates_in_player_simulation() && guest.placed && !guest.spectator()
                })
                .map(|guest| guest.bounds()),
            Target::Other(_) if server => lp
                .lv
                .others
                .0
                .get(lp.lv.others.0.locate(join)?)?
                .display_marker_or_interaction_bounds(),
            Target::Hook(id) if server => self
                .fishing_hooks_here(lp)
                .find_map(|(hook, _)| (hook.id() == id).then(|| hook.bounds())),
            Target::Dragon(_) => lp
                .common
                .lv
                .entities
                .dragon
                .as_ref()
                .map(|d| d.body_bounds()),
            Target::Frame(_) => lp
                .common
                .lv
                .entities
                .item_frames
                .get(lp.common.lv.entities.item_frames.locate(join)?)
                .map(|f| aabb_extents(f.bounds())),
            Target::Painting(_) => lp
                .common
                .lv
                .entities
                .paintings
                .get(lp.common.lv.entities.paintings.locate(join)?)
                .map(|p| aabb_extents(p.bounds())),
            Target::Mob(_) => list_query_body(&lp.common.lv.entities.mobs, join),
            Target::Item(_) => list_query_body(&lp.common.lv.entities.dropped, join),
            Target::Orb(_) => list_query_body(&lp.common.lv.entities.orbs, join),
            Target::Boat(_) => list_query_body(&lp.common.lv.entities.boats, join),
            Target::Cart(_) => list_query_body(&lp.common.lv.entities.carts, join),
            Target::Stand(_) => list_query_body(&lp.common.lv.entities.armor_stands, join),
            Target::Tnt(_) => list_query_body(&lp.common.lv.entities.tnts, join),
            Target::Falling(_) => list_query_body(&lp.common.lv.entities.falling, join),
            Target::Projectile(_) => list_query_body(&lp.common.lv.entities.projectiles, join),
            Target::Rocket(_) => list_query_body(&lp.common.lv.entities.rockets, join),
            Target::Trident(_) => list_query_body(&lp.common.lv.entities.tridents, join),
            Target::General(_) => list_query_body(&lp.common.lv.entities.general.rows, join),
            _ => None,
        }
    }
    /// Every geometric hit, stably sorted nearest first. None for a refused walk.
    pub(in crate::game) fn level_ray_trace_entities(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        from: [f64; 3],
        to: [f64; 3],
        margin: f64,
        exclude: Option<EntityRef>,
    ) -> Option<Vec<EntityRayHit>> {
        let mut hits = Vec::new();
        self.visit_entity_ray_hits(
            lp,
            level,
            from,
            to,
            margin,
            exclude,
            |_| true,
            |hit, _| hits.push(hit),
        )
        .ok()?;
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        Some(hits)
    }

    /// What the block at `pos` would drop (`Block.getDrops`) with `tool` and `entity` as the
    /// breaker, without breaking it: the level's `block_drops_of`, which draws from the random
    /// as vanilla's roll does. None for a refused write, a stale or parked handle, a client, an
    /// unloaded or out-of-height position, and an `entity` that names nothing.
    pub(in crate::game) fn level_block_drops(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        tool: Option<&ItemStack>,
        entity: Option<EntityRef>,
    ) -> Option<Vec<ItemStack>> {
        if self.entity_ids_exhausted() {
            return None;
        }
        if !self.native_level_write_allowed(lp, level, pos)
            || lp.common.lv.dim().key() != level.dimension()
        {
            return None;
        }
        if let Some(entity) = entity {
            self.native_entity_target(lp, entity)?;
        }
        let state = lp.common.lv.world.block(pos[0], pos[1], pos[2]);
        let at = sunrise_core::position::BlockPos::new(pos[0], pos[1], pos[2]);
        Some(self.with_level(lp, |_, level, _| {
            crate::game::server_side::spill::block_drops_of(level, at, state, tool, entity)
        }))
    }
    /// One roll of the world's loot table `table` (`LootTable.getRandomItems`) with `origin` as
    /// ORIGIN, `tool` as TOOL and `entity` as THIS_ENTITY when given: the context
    /// `/loot … fish <table> <pos> <tool>` gives. It draws from the table's random sequence,
    /// else the level random, and the stacks come split to their stack sizes. None for a
    /// missing table, a stale handle or one of a parked level, a client, and an `entity` that
    /// names nothing.
    pub fn level_roll_loot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        table: &str,
        origin: [f64; 3],
        tool: Option<&ItemStack>,
        entity: Option<EntityRef>,
    ) -> Option<Vec<ItemStack>> {
        if !self.common.is_logical_server()
            || !self.level_handle_current(lp, level)
            || lp.common.lv.dim().key() != level.dimension()
            || !world_items!(self).has_loot_table(table)
        {
            return None;
        }
        let this = match entity {
            Some(entity) => {
                let target = self.native_entity_target(lp, entity)?;
                Some(self.target_loot_entity(lp, target))
            }
            None => None,
        };
        self.roll_table_at(lp, table, Some(origin), tool, this.as_ref())
    }
    /// Set a block through Level.setBlock. Typed errors distinguish stale/unavailable
    /// levels; Ok(false) preserves vanilla's position/no-change refusal.
    pub fn level_set_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        state: BlockStateId,
        flags: BlockUpdateFlags,
    ) -> Result<bool, mod_api::LevelWriteError> {
        self.in_handle_level(
            lp,
            level,
            mod_api::LevelWriteError::Unavailable,
            mod_api::LevelWriteError::Stale,
            |game, lp| {
                if !game.native_level_write_position(lp, level, pos)? {
                    return Ok(false);
                }
                if let Some(mut host) =
                    super::journal_level_write::JournalLevelWrite::new(lp, game, level)
                {
                    return Ok(host.write_block(pos, state, flags.bits()));
                }
                Ok(game.native_set_block(lp, level.dimension_id(), pos, state, flags.bits()))
            },
        )
    }
    /// Set or clear the mod-published connection group at `pos`.
    /// Returns `Ok(true)` if changed, `Ok(false)` if unchanged, unloaded, out of height, or
    /// fenced, and `Err(LevelWriteError::Stale | Unavailable)` for stale or non-writable levels.
    pub(in crate::game) fn level_set_connection_group(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        group: Option<u64>,
    ) -> Result<bool, mod_api::LevelWriteError> {
        self.in_handle_level(
            lp,
            level,
            mod_api::LevelWriteError::Unavailable,
            mod_api::LevelWriteError::Stale,
            |game, lp| {
                if !game.native_level_write_position(lp, level, pos)? {
                    return Ok(false);
                }
                Ok(game.journal_edit_connection_cell(lp, pos, CellEdit::Group(group)))
            },
        )
    }
    /// Set or clear the mod-published appearance at `pos`, in the cell the connection group
    /// lives in. Returns as [`Self::level_set_connection_group`]; a state the game does not
    /// know is refused with `Ok(false)`.
    pub(in crate::game) fn level_set_appearance(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        appearance: Option<mod_api::Appearance>,
    ) -> Result<bool, mod_api::LevelWriteError> {
        use sunrise_gameplay_common::game::api_values::TryIntoEngine as _;
        self.in_handle_level(
            lp,
            level,
            mod_api::LevelWriteError::Unavailable,
            mod_api::LevelWriteError::Stale,
            |game, lp| {
                if !game.native_level_write_position(lp, level, pos)? {
                    return Ok(false);
                }
                let appearance = match appearance {
                    Some(appearance) => {
                        let Ok(state) = appearance.state.try_into_engine(&()) else {
                            return Ok(false);
                        };
                        Some(CellAppearance {
                            state: state.0,
                            faces: appearance.faces,
                        })
                    }
                    None => None,
                };
                Ok(game.journal_edit_connection_cell(lp, pos, CellEdit::Appearance(appearance)))
            },
        )
    }

    pub(in crate::game) fn level_set_block_property(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        key: &str,
        value: &str,
        flags: BlockUpdateFlags,
    ) -> Result<bool, LevelWriteError> {
        self.in_handle_level(
            lp,
            level,
            LevelWriteError::Unavailable,
            LevelWriteError::Stale,
            |game, lp| {
                if !game.native_level_write_position(lp, level, pos)? {
                    return Ok(false);
                }
                let [x, y, z] = pos;
                let state = lp.common.lv.world.block(x, y, z);
                let Some(id) = sunrise_gameplay_common::game::native_hooks::property_change(
                    game.pack.assets.registry,
                    state,
                    key,
                    value,
                ) else {
                    return Ok(false);
                };
                game.level_set_block(lp, level, pos, id, flags)
            },
        )
    }
    /// `Block.updateFromNeighbourShapes` for `state` at `pos`, nothing written: the state
    /// fitted to the loaded blocks around it. A position that is not loaded or outside the
    /// world gives `state` back.
    pub fn level_update_from_neighbour_shapes(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        state: BlockStateId,
    ) -> Result<BlockStateId, mod_api::LevelWriteError> {
        if !self.native_level_write_position(lp, level, pos)? {
            return Ok(state);
        }
        let at = sunrise_core::position::BlockPos::new(pos[0], pos[1], pos[2]);
        let fitted = self.with_level(lp, |b, level, ticks| {
            b.update_from_neighbour_shapes(level, ticks, at, state)
        });
        let _ = self.server_process_level_events(lp);
        Ok(fitted)
    }
    /// Remove a block in place (`Level.removeBlock`), preserving its fluid.
    pub fn level_remove_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        moved: bool,
    ) -> bool {
        if !self.native_level_write_allowed(lp, level, pos)
            || lp.common.lv.dim().key() != level.dimension()
        {
            return false;
        }
        if let Some(mut host) = super::journal_level_write::JournalLevelWrite::new(lp, self, level)
        {
            return mod_api::LevelWriteHost::remove_block(&mut host, pos, moved);
        }
        let (state, flags) = self.level_removal_write(lp, pos, moved);
        let changed = self.set_block_live(lp, pos, state, flags, false);
        let _ = self.server_process_level_events(lp);
        changed
    }
    /// Tell the neighbours of `pos` that a block changed there, as vanilla's own writes do:
    /// `Neighbours` (`Level.updateNeighborsAt`: a lever's or a button's own block, and the one
    /// it is attached to, when the signal it gives changes), `NeighboursExcept(direction)`
    /// (`updateNeighborsAtExceptFromFacing`: a diode's front) or `OutputSignal`
    /// (`updateNeighbourForOutputSignal`: the comparators beside it, when its comparator output
    /// changes without its state changing). `source` is the state whose block vanilla passes as
    /// the one that changed. False, with nothing done, off the level in place, for a position
    /// that isn't loaded, or for a `source` that is no block state.
    pub(in crate::game) fn level_update_neighbors(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        source: BlockStateId,
        update: NeighbourUpdate,
    ) -> Result<bool, mod_api::LevelWriteError> {
        if !self.native_level_write_position(lp, level, pos)? {
            return Ok(false);
        }
        let at = sunrise_core::position::BlockPos::new(pos[0], pos[1], pos[2]);
        self.with_level(lp, |b, level, ticks| {
            b.neighbour_update(level, ticks, at, b.block(source), update)
        });
        let _ = self.server_process_level_events(lp);
        Ok(true)
    }
    /// Tell the block at `pos` that `source`'s block beside it changed (`Level.neighborChanged`),
    /// as a diode tells the block in front of it before updating that block's neighbours. False,
    /// with nothing done, as for `update_neighbors`: off the level in place, for a position that
    /// isn't loaded, or for a `source` that is no block state.
    pub(in crate::game) fn level_neighbor_changed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        source: BlockStateId,
    ) -> Result<bool, mod_api::LevelWriteError> {
        if !self.native_level_write_position(lp, level, pos)? {
            return Ok(false);
        }
        let at = sunrise_core::position::BlockPos::new(pos[0], pos[1], pos[2]);
        self.with_level(lp, |b, level, ticks| {
            b.neighbor_changed_at(level, ticks, at, b.block(source))
        });
        let _ = self.server_process_level_events(lp);
        Ok(true)
    }
    /// Loaded server levels in `MinecraftServer.getAllLevels` dimension order.
    pub(in crate::game) fn native_visit_levels(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        visit: &mut dyn FnMut(LevelRef) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Some(epoch) = self
            .common
            .native_lifecycle
            .epoch()
            .filter(|_| self.common.is_logical_server())
        else {
            return ControlFlow::Continue(());
        };
        self.loaded_level_order(lp)
            .into_iter()
            .map(|dim| self.level_ref(epoch, dim.key()))
            .try_for_each(visit)
    }

    /// Destroy a block in the level `level` names (`Level.destroyBlock`), optionally dropping
    /// resources with `tool` (None is an empty hand). With `collect`, return the dropped
    /// stacks without spawning their item entities; otherwise return an empty list after
    /// spawning them. The one level drop path runs loot, block-drop hooks and experience
    /// once, in vanilla's random order. `drop` false suppresses resources entirely.
    /// None means nothing broke: air, a refused write, a stale handle, a client, or an
    /// unloaded/out-of-height position. Inside an open transaction the write is journaled.
    pub fn level_destroy_block(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        drop: bool,
        tool: Option<&ItemStack>,
        breaker: Option<EntityRef>,
        collect: bool,
    ) -> Option<Vec<ItemStack>> {
        self.in_handle_level(lp, level, (), (), |game, lp| {
            Ok(game.destroy_block_now(lp, level, pos, drop, tool, breaker, collect))
        })
        .ok()
        .flatten()
    }

    fn destroy_block_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        drop: bool,
        tool: Option<&ItemStack>,
        breaker: Option<EntityRef>,
        collect: bool,
    ) -> Option<Vec<ItemStack>> {
        if !self.native_level_write_position(lp, level, pos).ok()? {
            return None;
        }
        if let Some(entity) = breaker
            && (self.native_entity_target(lp, entity).is_none()
                || !self.native_entity_here(lp, entity))
        {
            return None;
        }
        let [x, y, z] = pos;
        let at = sunrise_core::position::BlockPos::new(x, y, z);
        if let Some(mut write) = super::journal_level_write::JournalLevelWrite::new(lp, self, level)
        {
            return write.destroy_block(pos, drop, tool, breaker, collect);
        }
        if self.common.transactions.overlaps(lp.common.lv.dim()) {
            return None;
        }
        let (changed, drops) = self.with_level(lp, |b, level, ticks| {
            level.drop_tool = Some(((pos[0], pos[1], pos[2]), tool.cloned()));
            level.drop_entity = breaker;
            level.drop_breaker_at = breaker.map(|_| at);
            level.drop_into = collect.then(Vec::new);
            let changed = b.destroy_block(level, ticks, at, drop);
            (changed, level.drop_into.take().unwrap_or_default())
        });
        let destroyed_state = if changed
            && let Some(&sunrise_world::level::LevelEvent::GameEvent {
                pos: event_pos,
                event: "minecraft:block_destroy",
                state: Some(state),
            }) = lp.common.lv.level_events.last()
            && event_pos == at
        {
            lp.common.lv.level_events.pop();
            Some(state)
        } else {
            None
        };
        let _ = self.server_process_level_events(lp);
        if let Some(state) = destroyed_state {
            self.post_destroy_block_game_event(lp, pos, state, breaker);
        }
        changed.then_some(drops)
    }

    /// `Block.dropResources` of the block at `pos`, the block left in place: the loot with
    /// `tool` and `breaker`, the block entity's contribution, the `block_drops` hook and the
    /// experience, under `doTileDrops`, as `level_destroy_block` drops them, without the break
    /// particles, the removal or the `block_destroy` game event. With `collect`, the stacks
    /// come back instead of spawning. None for air and where `level_destroy_block` refuses.
    pub fn level_drop_resources(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        tool: Option<&ItemStack>,
        breaker: Option<EntityRef>,
        collect: bool,
    ) -> Option<Vec<ItemStack>> {
        if !self.native_level_write_position(lp, level, pos).ok()? {
            return None;
        }
        if let Some(entity) = breaker
            && (self.native_entity_target(lp, entity).is_none()
                || !self.native_entity_here(lp, entity))
        {
            return None;
        }
        let [x, y, z] = pos;
        let state = lp.common.lv.world.block(x, y, z);
        if self.common.res.behaviours().is_air(state) {
            return None;
        }
        if let Some(mut write) = super::journal_level_write::JournalLevelWrite::new(lp, self, level)
        {
            return Some(write.drop_resources(pos, state, tool, breaker, collect));
        }
        let at = sunrise_core::position::BlockPos::new(x, y, z);
        let drops = self.with_level(lp, |b, level, ticks| {
            level.drop_tool = Some(((x, y, z), tool.cloned()));
            level.drop_entity = breaker;
            level.drop_breaker_at = breaker.map(|_| at);
            level.drop_into = collect.then(Vec::new);
            b.drop_resources(level, ticks, at, state);
            level.drop_into.take().unwrap_or_default()
        });
        let _ = self.server_process_level_events(lp);
        Some(drops)
    }

    pub(in crate::game) fn post_destroy_block_game_event(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: [i32; 3],
        state: BlockStateId,
        breaker: Option<EntityRef>,
    ) {
        use sunrise_gameplay_common::game::api_values::TryIntoApi as _;
        let at = [
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]) + 0.5,
            f64::from(pos[2]) + 0.5,
        ];
        if let Ok(api_state) = state.try_into_api() {
            let context = mod_api::GameEventContext {
                source_entity: breaker,
                affected_state: Some(api_state),
            };
            if self.post_contextual_game_event(lp, "minecraft:block_destroy", at, context) {
                return;
            }
        }
        // If a deferred transaction's breaker left before commit, still emit block_destroy without a source.
        self.post_block_game_event(lp, "minecraft:block_destroy", pos, None, Some(state));
    }

    /// Send `ServerLevel.destroyBlockProgress` in this level: stages 0..9 show a crack,
    /// any other stage removes it. A machine uses a stable negative breaker id.
    pub(in crate::game) fn level_set_break_progress(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        breaker: i32,
        pos: [i32; 3],
        progress: i32,
    ) -> bool {
        if !self.native_level_write_allowed(lp, level, pos)
            || lp.common.lv.dim().key() != level.dimension()
        {
            return false;
        }
        self.after_commit(lp, After::BreakProgress(breaker, pos, progress));
        true
    }
    /// `Level.sendBlockUpdated`: queue the block at `pos` to be sent to the clients again.
    pub fn level_send_block_updated(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
    ) -> bool {
        if !self.native_level_write_allowed(lp, level, pos)
            || lp.common.lv.dim().key() != level.dimension()
        {
            return false;
        }
        self.common
            .notify_block_clients(&mut lp.common, (pos[0], pos[1], pos[2]));
        true
    }
    /// Apply bone meal to the block at `pos` as a dispenser does (`BoneMealItem.growCrop`, then
    /// `growWaterPlant`): the mods' `bonemeal` hook first, level event 1505 when something grew.
    /// False for a refused write, a stale handle, a client, a block that did not grow, and an
    /// open transaction that holds state the growth could touch (it runs at once).
    pub fn level_bone_meal(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
    ) -> bool {
        self.in_handle_level(lp, level, (), (), |game, lp| {
            if game.common.transactions.overlaps(lp.common.lv.dim()) {
                return Err(());
            }
            Ok(game.while_suspended(lp, |game, lp| game.bone_meal_now(lp, level, pos)))
        })
        .unwrap_or(false)
    }

    fn bone_meal_now(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
    ) -> bool {
        if !self.native_level_write_allowed(lp, level, pos) {
            return false;
        }
        let at = sunrise_core::position::BlockPos::new(pos[0], pos[1], pos[2]);
        let mut stack = sunrise_items::items::ItemStack::new("minecraft:bone_meal", 1);
        let ask = self.bonemeal(lp, at, false, &mut stack);
        let grown = self.with_level(lp, |b, level, ticks| {
            ask.crop
                .unwrap_or_else(|| b.grow_crop(level, ticks, at, ask.check))
                || b.grow_water_plant(level, ticks, at, None)
        });
        if grown {
            lp.common
                .lv
                .level_events
                .push(sunrise_world::level::LevelEvent::LevelEvent {
                    id: 1505,
                    pos: at,
                    data: 15,
                    source: None,
                });
        }
        let _ = self.server_process_level_events(lp);
        grown
    }
    /// Set the biome of the cell holding `pos` to `biome` (`/fillbiome` for one cell). False for a
    /// refused write, a stale handle, a client, an unknown biome and an unchanged cell.
    pub fn level_set_biome(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
        biome: &str,
    ) -> bool {
        self.in_handle_level(lp, level, (), (), |game, lp| {
            Ok(
                game.native_level_write_allowed(lp, level, pos)
                    && game.set_biome_at(lp, pos, biome),
            )
        })
        .unwrap_or(false)
    }
    /// One residency boundary for state-bearing block writes; position refusal is vanilla.
    pub(in crate::game) fn native_level_write_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
    ) -> Result<bool, mod_api::LevelWriteError> {
        let world = self.native_level_world_result(lp, level)?;
        if lp.common.lv.dim().key() != level.dimension() {
            return Err(mod_api::LevelWriteError::Unavailable);
        }
        Ok(!lp.common.lv.world.carrier_fences.locks_cell(&pos)
            && world.loaded(pos[0], pos[2])
            && world.shape.contains_y(pos[1]))
    }
    pub fn native_level_write_allowed(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        level: LevelRef,
        pos: [i32; 3],
    ) -> bool {
        // A carrier transfer fence holds this cell: every mod write
        // through the level gate refuses while the operation runs.
        !lp.common.lv.world.carrier_fences.locks_cell(&pos)
            && self.common.is_logical_server()
            && self.level_handle_current(lp, level)
            && lp.common.lv.world.loaded(pos[0], pos[2])
            && lp.common.lv.world.shape.contains_y(pos[1])
    }

    /// Server-side `Entity.getType`: `minecraft:zombie`. API 373.
    pub(in crate::game) fn server_entity_kind(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<mod_api::EntityTypeKey> {
        match self.native_entity_read_target(lp, entity) {
            Some(target) => self.native_entity_kind_key(lp, target),
            None => {
                if self.common.native_lifecycle.epoch() == Some(entity.epoch())
                    && let Some((_, mob)) = self.mob_in_other_level(lp, entity.id())
                {
                    return Some(mob.kind.type_key);
                }
                None
            }
        }
    }
    /// The entity's UUID (`Entity.getUUID`), the one it is saved with; an
    /// entity that has none yet gets it now, as a new vanilla entity does.
    /// On a client, the one the server added it with (a player's is its
    /// profile's). API 373.
    pub fn entity_uuid(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<u128> {
        if self.common.native_lifecycle.epoch() == Some(entity.epoch())
            && self.mob_in_other_level(lp, entity.id()).is_some()
        {
            return self
                .common
                .resident_entities
                .table
                .borrow_mut()
                .resident_uuid(entity.id())
                .map(uuid_from_words);
        }
        let words = match self.native_entity_target(lp, entity)? {
            Target::Player => {
                let dimension = self.current_player_resident_location(lp)?.owner.dimension;
                return self
                    .known_resident_entity_uuid_at(lp, dimension, entity.id())
                    .map(uuid_from_words);
            }
            Target::Guest(conn) => return self.command_guest(conn).map(|g| g.uuid),
            _ => self.uuid_for(lp, entity.id()),
        };
        Some(uuid_from_words(words))
    }
    /// The level the entity is in on the server (`Entity.level`).
    pub(in crate::game) fn server_entity_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<LevelRef> {
        let key = match self.native_entity_target(lp, entity) {
            Some(t) => self.target_level(lp, t).key(),
            None if self.common.native_lifecycle.epoch() == Some(entity.epoch()) => {
                self.mob_in_other_level(lp, entity.id())?.0.key()
            }
            None => return None,
        };
        Some(self.level_ref(entity.epoch(), key))
    }
}

/// A saved UUID's four ints (`UUIDUtil.uuidFromIntArray`) as one number.
pub fn uuid_from_words(words: [i32; 4]) -> u128 {
    words
        .iter()
        .fold(0, |uuid, w| (uuid << 32) | u128::from(*w as u32))
}

#[cfg(test)]
pub(in crate::game) mod ray_tests {
    use super::*;
    use sunrise_gameplay_common::game::native_entity_refs_common::clip_entity_ray;

    fn entity(id: u32) -> EntityRef {
        EntityRef::new(mod_api::WorldEpoch::new(1), id)
    }

    /// A unit box with its lowest corner at `x` on the x axis, around the ray along x.
    fn at(x: f64) -> [[f64; 3]; 2] {
        [[x, -0.5, -0.5], [x + 1.0, 0.5, 0.5]]
    }

    #[test]
    fn clipping_reports_the_entry_and_distance_of_each_hit() {
        let to = Vec3::new(10.0, 0.0, 0.0);
        for (id, x, squared) in [(1, 6.0, 36.0), (2, 2.0, 4.0)] {
            assert_eq!(
                clip_entity_ray(Vec3::ZERO, to, Vec3::ZERO, entity(id), at(x)),
                Some((
                    EntityRayHit {
                        entity: entity(id),
                        location: [x, 0.0, 0.0],
                        distance: x,
                    },
                    squared,
                )),
            );
        }
        assert_eq!(
            clip_entity_ray(Vec3::ZERO, to, Vec3::ZERO, entity(3), at(20.0)),
            None,
            "the box past the segment's end is not hit"
        );
    }

    #[test]
    fn the_margin_grows_every_box_and_a_start_inside_one_misses_it() {
        // The box is above the ray: missed without a margin, hit with one.
        let above = [[3.0, 0.8, -0.5], [4.0, 1.8, 0.5]];
        let to = Vec3::new(10.0, 0.0, 0.0);
        assert!(clip_entity_ray(Vec3::ZERO, to, Vec3::ZERO, entity(1), above).is_none());
        let (grown, _) =
            clip_entity_ray(Vec3::ZERO, to, Vec3::new(1.0, 1.0, 1.0), entity(1), above)
                .expect("the ray enters the grown box");
        assert_eq!(
            grown.location,
            [2.0, 0.0, 0.0],
            "entered at the grown box's face"
        );
        // `AABB.clip` from inside finds no entry, as for a projectile still in its shooter.
        assert!(
            clip_entity_ray(Vec3::new(0.5, 0.0, 0.0), to, Vec3::ZERO, entity(1), at(0.0)).is_none()
        );
        // A negative margin deflates via `AABB.inflate`, and over-deflation swaps min/max.
        let grazing_from = Vec3::new(0.0, 0.375, 0.0);
        let grazing_to = Vec3::new(10.0, 0.375, 0.0);
        assert!(
            clip_entity_ray(grazing_from, grazing_to, Vec3::ZERO, entity(1), at(3.0)).is_some()
        );
        assert!(
            clip_entity_ray(
                grazing_from,
                grazing_to,
                Vec3::new(-0.25, -0.25, -0.25),
                entity(1),
                at(3.0),
            )
            .is_none()
        );
        let over_from = Vec3::new(0.0, 0.625, 0.0);
        let over_to = Vec3::new(10.0, 0.625, 0.0);
        assert!(clip_entity_ray(over_from, over_to, Vec3::ZERO, entity(1), at(3.0)).is_none());
        let (over, _) = clip_entity_ray(
            over_from,
            over_to,
            Vec3::new(-1.25, -1.25, -1.25),
            entity(1),
            at(3.0),
        )
        .expect("over-deflation swaps min/max like vanilla AABB");
        assert_eq!(over.location, [2.75, 0.625, 0.0]);
    }
}

use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::native_entity_motion_values::NativeEntityMotionValuesGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt4 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

use sunrise_gameplay_common::game::native_level_refs_common::NativeLevelRefsCommonGameExt1 as _;

#[cfg(any(test, feature = "test-support"))]
#[path = "native_entity_refs/tests.rs"]
pub mod tests;
