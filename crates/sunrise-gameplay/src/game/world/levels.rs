//! A server's levels (`MinecraftServer.levels`), kept in deterministic slots while resting and swapped into the active turn one at a time.

use super::entity_residency;
#[cfg(any(test, feature = "state-digest"))]
use super::resident_walk::MembershipSources;
use super::{
    Dim, Mob, ServerShared,
    creaking::CreakingLevelState,
    entity_memory::{
        ExceptionalMembership, OffLevel, exceptional_location, mob_membership_subtype,
    },
    minecarts,
    nether_portal::PortalLevelState,
    raids::RaidLevelState,
    sculk_server::{SculkLevelState, SculkState},
};
use mod_api::{DimensionKey, WorldEpoch};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use sunrise_game_data::Result;
use sunrise_gameplay_common::game::commands_common::{OtherEntity, Target};
use sunrise_gameplay_common::game::end_state::EndLevelState;
use sunrise_gameplay_common::game::entity::EntityLists;
use sunrise_gameplay_common::game::residency_tick::ResidencyTickGameExt as _;
use sunrise_gameplay_common::game::transactions::LevelKey;
use sunrise_gameplay_common::game::transactions::entities::EntityRemovalGameExt as _;
use sunrise_gameplay_common::game::{CommonLevel, GameGameExt3};
use sunrise_gameplay_common::hoppers::HopperState;
use sunrise_level::spans::time as span;
use sunrise_level::world::World;
use sunrise_level::{block_entity_ticks::BlockEntityLevelTicks, chunk_streamer::ChunkStreamer};
use sunrise_sim::join_seq::residency::{
    Journal,
    table::{EntityLookup, Location, SourceEntity},
};
use sunrise_sim::{
    random_tick_sections::RandomTickSections,
    save::SaveDir,
    tick_chunk_membership::TickChunkMembership,
    ticket_levels::{ChunkTickets, PortalTicket},
    vanillagen::VanillaTerrain,
};
use sunrise_world::level::Ticks;

use crate::game::server_side::ServerTurn;

#[cfg(feature = "test-support")]
pub trait LevelScopeTestExt {
    fn in_dim_opening<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R>;
}

#[cfg(feature = "test-support")]
impl LevelScopeTestExt for crate::game::ServerGame<'_> {
    fn in_dim_opening<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        crate::game::ServerGame::in_dim_opening(self, lp, dim, f).ran()
    }
}

/// A borrowed counting view: no resident-table scans and no allocation for gauges.
pub(in crate::game) struct EntityCountView<'a> {
    pub(in crate::game) fixed: [(&'static str, usize); 19],
    pub(in crate::game) mobs: &'a [Mob],
    pub(in crate::game) projectiles: &'a [sunrise_sim::projectiles::Projectile],
    pub(in crate::game) general: &'a super::general::GeneralRows,
    pub(in crate::game) others: &'a [OtherEntity],
}
impl EntityCountView<'_> {
    pub(in crate::game::server_side) fn total(&self) -> usize {
        self.fixed.iter().map(|(_, n)| n).sum::<usize>()
            + self.projectiles.len()
            + self.mobs.len()
            + self.general.len()
            + self.others.len()
    }
    pub(in crate::game::server_side) fn registry_counts(&self) -> Vec<(String, u32)> {
        let mut counts = std::collections::BTreeMap::<String, u32>::new();
        for &(id, n) in &self.fixed {
            if n > 0 {
                *counts.entry(id.to_owned()).or_default() += n as u32;
            }
        }
        for projectile in self.projectiles {
            *counts.entry(projectile.kind.id().to_owned()).or_default() += 1;
        }
        for mob in self.mobs.iter().filter(|mob| !mob.removed) {
            *counts.entry(mob.kind.id.clone()).or_default() += 1;
        }
        for row in self.general.iter() {
            *counts
                .entry(
                    super::general::general_type_catalog()
                        .key(row.type_slot)
                        .to_owned(),
                )
                .or_default() += 1;
        }
        for row in self.others {
            *counts.entry(row.kind.clone()).or_default() += 1;
        }
        counts.into_iter().collect()
    }
}

// Both Game and Parked own these typed families. Keep their instrumentation in one list.
macro_rules! entity_count_view {
    ($store:expr, $others:expr) => {
        crate::game::levels::EntityCountView {
            fixed: [
                ("minecraft:item", $store.dropped.len()),
                ("minecraft:experience_orb", $store.orbs.len()),
                ("minecraft:minecart", $store.carts.len()),
                ("minecraft:boat", $store.boats.len()),
                ("minecraft:falling_block", $store.falling.len()),
                ("minecraft:painting", $store.paintings.len()),
                ("minecraft:item_frame", $store.item_frames.len()),
                ("minecraft:armor_stand", $store.armor_stands.len()),
                ("minecraft:trident", $store.tridents.len()),
                ("minecraft:firework_rocket", $store.rockets.len()),
                ("minecraft:tnt", $store.tnts.len()),
                ("minecraft:end_crystal", $store.crystals.len()),
                ("minecraft:leash_knot", $store.knots.len()),
                (
                    "minecraft:ominous_item_spawner",
                    $store.ominous_spawners.len(),
                ),
                ("minecraft:cushion", $store.cushions.len()),
                ("minecraft:area_effect_cloud", $store.breath_clouds.len()),
                ("minecraft:lightning_bolt", $store.bolts.len()),
                ("minecraft:evoker_fangs", $store.fangs.perf_count()),
                // Multipart hitboxes are not independently admitted world entities.
                (
                    "minecraft:ender_dragon",
                    usize::from($store.dragon.as_ref().is_some()),
                ),
            ],
            mobs: &$store.mobs,
            projectiles: &$store.projectiles,
            general: &$store.general.rows,
            others: $others,
        }
    };
}
pub(in crate::game) use entity_count_view;

fn should_run_idle_maintenance(paused: bool) -> bool {
    !paused
}

/// Per-level chunk ticket levels and random-tick section cache.
#[derive(Default)]
pub struct ChunkTickingLevelState {
    pub tickets: ChunkTickets,
    pub(in crate::game::server_side) random_tick_sections: RandomTickSections,
}

/// Per-level fence knot ids and broken fence positions.
#[derive(Default)]
pub struct KnotLevelState {
    pub knot_ids: HashMap<[i32; 3], u32>,
    pub broken_knots: Vec<[i32; 3]>,
}

/// Per-level queued LAN block, entity, and critical-hit events.
#[derive(Default)]
pub struct LanEventLevelState {
    pub block_events: Vec<([i32; 3], i32, i32, u32)>,
    pub entity_events: Vec<(i32, i8)>,
    pub(in crate::game::server_side) critical_hits: Vec<(Option<u32>, i32, bool)>,
}

/// The server's half of a level: what `ServerState` holds per level.
pub struct ServerLevel {
    pub streaming: ChunkStreamer,
    // Release streaming and the save reference before retiring entity bodies.
    pub save: ServerShared<Arc<SaveDir>>,
    pub tick_chunks: TickChunkMembership,
    pub chunk_ticking: ChunkTickingLevelState,
    /// Entity portal processes and cooldowns belong to this level's entities.
    pub portal_states: PortalLevelState,
    pub others: ServerShared<sunrise_sim::join_seq::ResidentList<OtherEntity>>,
    pub hoppers: HashMap<(i32, i32, i32), HopperState>,
    pub knot_state: KnotLevelState,
    pub(in crate::game::server_side) lectern_pulses: Vec<((i32, i32, i32), i32)>,
    pub lid_openers: HashMap<(i32, i32, i32), i32>,
    pub(in crate::game::server_side) lid_opener_entities: HashMap<(i32, i32, i32), u64>,
    pub lan_events: Vec<super::QueuedLevelEvent>,
    pub lan_queues: LanEventLevelState,
    pub anims: BlockEntityLevelTicks,
    pub raiding: RaidLevelState,
    pub(in crate::game) chunk_spawn_enemies: bool,
    pub sculk: SculkLevelState,
    pub(in crate::game::server_side) creaking: CreakingLevelState,
    /// Natural spawning's candidate cache: each level keeps its own players' squares.
    pub(in crate::game::server_side) spawn_scratch: super::natural_spawning::SpawnScratch,
    pub(in crate::game) owner_scope: Option<LevelRegistryScope>,
}

/// One level's storage reached where it stands, in place or parked, for a restore that runs no callback.
pub(in crate::game) struct PhysicalLevel<'a> {
    pub level: &'a mut CommonLevel,
    pub server: &'a mut ServerLevel,
}

/// A level that is not in place: the two boxes `swap_level` exchanges, and the rest of its level.
pub struct Parked {
    pub server: Box<ServerLevel>,
    pub lv: Box<CommonLevel>,
    /// The hub's tracked entities of this level (`LanHost::states`), as its last tick described
    /// them: what its players' moves are checked against before this tick describes them again.
    lan_states: sunrise_sim::lan::entity::States,
}

impl Parked {
    /// The parked level's ticket levels, for its readiness to send (`lan::hub::LevelNow`).
    pub(in crate::game) fn ticket_levels(&self) -> sunrise_sim::ticket_levels::Levels {
        self.server.chunk_ticking.tickets.levels()
    }
    #[cfg(test)]
    pub(in crate::game::server_side) fn replace_save_for_test(&mut self, save: Arc<SaveDir>) {
        self.server.save.0 = save;
    }

    #[inline(always)]
    pub(in crate::game) fn transfer_root_membership(
        &self,
        source: Dim,
        destination: Dim,
        id: u32,
        join: sunrise_sim::join_seq::JoinSeq,
        root: &OffLevel,
    ) -> ExceptionalMembership {
        use sunrise_sim::join_seq::{
            JoinSeq,
            residency::{IdentityDetails, table::MembershipRecord},
        };
        let (kind, _, subtype) = root.membership_identity();
        let record = std::num::NonZeroU32::new(id).map(|id| {
            MembershipRecord::transferred(
                exceptional_location(source.key(), kind, join),
                id,
                IdentityDetails {
                    known_uuid: self.lv.persist.uuids.get(&id.get()).copied(),
                    subtype,
                },
                Some(exceptional_location(
                    destination.key(),
                    kind,
                    JoinSeq::UNJOINED,
                )),
            )
        });
        ExceptionalMembership::publish(self.lv.persist.membership_journal(), record)
    }

    #[inline(always)]
    fn extract_mob_passenger_for_transfer(&mut self, id: u32) -> Option<Mob> {
        if let Some(index) = self.lv.entities.mobs.iter().position(|m| m.core.id == id) {
            Some(self.lv.entities.mobs.remove_for_transfer(index))
        } else {
            // Boats and carts are only roots, which the caller takes.
            match self.lv.persist.take_refused_object(id) {
                Some(OffLevel::Mob(mob)) => Some(mob),
                _ => None,
            }
        }
    }

    /// The exact body restored by a cross-level transfer during natural-spawn admission.
    pub(in crate::game) fn natural_spawn_mob(
        &self,
        id: u32,
        join: sunrise_sim::join_seq::JoinSeq,
    ) -> Option<(&Mob, Option<mod_api::EntityTags<'_>>)> {
        let mob = if join.is_joined() {
            &self.lv.entities.mobs[self.lv.entities.mobs.locate(join)?]
        } else {
            self.lv.persist.off_level.get(&id)?.as_mob()?
        };
        let tags = match self.lv.persist.raw.get(&id).and_then(|tag| tag.get("Tags")) {
            Some(sunrise_core::nbt::Tag::List(tags)) => tags.as_slice(),
            _ => &[],
        };
        Some((
            mob,
            Some(mod_api::__private::game::borrow_entity_tags(tags)),
        ))
    }

    /// Whether `obstructs` returns `true` for any live `blocksBuilding` entity in this parked
    /// level (`EntityGetter.isUnobstructed`), without allocating.
    pub(super) fn any_building_blocker(
        &self,
        mut obstructs: impl FnMut(sunrise_core::geometry::Aabb) -> bool,
    ) -> bool {
        if self
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| !m.removed && obstructs(m.bounds()))
            || self
                .lv
                .entities
                .dragon
                .as_ref()
                .is_some_and(|dragon| obstructs(dragon.body_bounds()))
        {
            return true;
        }
        let entities = EntityLists {
            mobs: &self.lv.entities.mobs,
            dropped: &self.lv.entities.dropped,
            boats: &self.lv.entities.boats,
            carts: &self.lv.entities.carts,
            armor_stands: &self.lv.entities.armor_stands,
            tnts: &self.lv.entities.tnts,
            falling: &self.lv.entities.falling,
            orbs: &self.lv.entities.orbs,
            projectiles: &self.lv.entities.projectiles,
            rockets: &self.lv.entities.rockets,
            tridents: &self.lv.entities.tridents,
            general: &self.lv.entities.general.rows,
        };
        entities
            .non_mob_building_blocker_boxes(
                self.lv
                    .entities
                    .carts
                    .iter()
                    .map(minecarts::Minecart::bounds),
                &self.lv.entities.crystals,
            )
            .any(obstructs)
    }

    #[inline(always)]
    pub(in crate::game::server_side) fn bind_resident_owners(
        &mut self,
        journal: &Journal,
        dimension: DimensionKey,
        track_saved_uuids: bool,
    ) {
        entity_residency::bind_resident_owners(
            &mut self.lv,
            &mut self.server,
            journal,
            dimension,
            track_saved_uuids,
        );
    }

    #[inline(always)]
    pub(in crate::game::server_side) fn with_resident_owner_slot<R>(
        &mut self,
        at: Location,
        visit: impl FnOnce(&mut sunrise_mod_runtime::attachments::AttachmentLifetime) -> R,
    ) -> entity_residency::SlotAccess<R> {
        entity_residency::with_resident_owner_slot(&mut self.lv, &mut self.server, at, visit)
    }

    #[inline(always)]
    pub(in crate::game::server_side) fn locate_resident_owner(
        &self,
        at: Location,
    ) -> Option<SourceEntity<(Target, bool)>> {
        entity_residency::locate_resident_owner(&self.lv, &self.server, at)
    }
}

impl crate::game::ServerGame<'_> {
    /// Visit exactly the actual physical lifetime slot. Resolution releases the
    /// table and its journal before lending storage; no lift, swap or replacement
    /// occurs, including when the visitor unwinds. Logical visibility is a caller
    /// policy, just as for the underlying owner resolver. The visitor must not
    /// call entity lookup or recursively enter this seam.
    pub fn with_resident_slot<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dimension: &mod_api::DimensionKey,
        id: std::num::NonZeroU32,
        visit: impl FnOnce(&mut sunrise_mod_runtime::attachments::AttachmentLifetime) -> R,
    ) -> super::entity_residency::SlotAccess<R> {
        use super::entity_residency::SlotAccess;
        let resolved = {
            self.common
                .resident_entities
                .table
                .borrow_mut()
                .entity_lookup(dimension, id.get(), |at| {
                    self.locate_server_resident_owner(lp, at)
                })
        };
        let location = match resolved {
            EntityLookup::Found { location, .. } => location,
            EntityLookup::Taken => return SlotAccess::Taken,
            EntityLookup::Missing => return SlotAccess::Missing,
        };
        debug_assert!(self.resident_entities.table.try_borrow_mut().is_ok());
        if matches!(
            location.owner.kind,
            sunrise_sim::join_seq::residency::Kind::Player
                | sunrise_sim::join_seq::residency::Kind::Hook
        ) {
            if *dimension != lp.common.lv.dim().key() {
                let dim = match *dimension {
                    DimensionKey::OVERWORLD => Dim::Overworld,
                    DimensionKey::NETHER => Dim::Nether,
                    DimensionKey::END => Dim::End,
                    key => Dim::Extra(key),
                };
                if !self.server.levels.0.is_parked(dim) {
                    return SlotAccess::Missing;
                }
            }
            return self.with_specialized_resident_slot(lp, location, visit);
        }
        if *dimension == lp.common.lv.dim().key() {
            self.with_resident_owner_slot(lp, location, visit)
        } else {
            let dim = match *dimension {
                mod_api::DimensionKey::OVERWORLD => Dim::Overworld,
                mod_api::DimensionKey::NETHER => Dim::Nether,
                mod_api::DimensionKey::END => Dim::End,
                key => Dim::Extra(key),
            };
            self.server
                .levels
                .0
                .parked_mut(dim)
                .map_or(SlotAccess::Missing, |parked| {
                    parked.with_resident_owner_slot(location, visit)
                })
        }
    }

    /// Whether the living entity `id` resident in a parked level is alive (`Entity.isAlive`):
    /// a remembered target stays remembered while its holder is in another level.
    pub(in crate::game::server_side) fn parked_living_alive(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        let EntityLookup::Found { location, value } = self.server_resident_entity(lp, id) else {
            return false;
        };
        let Some(parked) = (self.server.levels.0.parked_levels())
            .find(|(dim, _)| dim.key() == location.owner.dimension)
            .map(|(_, parked)| parked)
        else {
            return false;
        };
        match value {
            Target::Mob(_) => (parked.lv.entities.mobs.locate(location.join))
                .is_some_and(|i| parked.lv.entities.mobs[i].alive()),
            Target::Stand(_) => (parked.lv.entities.armor_stands.locate(location.join))
                .is_some_and(|i| parked.lv.entities.armor_stands[i].health > 0.0),
            Target::Dragon(id) => {
                (parked.lv.entities.dragon.as_ref()).is_some_and(|d| d.id == id && d.health > 0.0)
            }
            _ => false,
        }
    }

    /// `ServerLevel.getEntity(UUID)`: search this level's admitted entities, not unloaded
    /// saves or tracking entries. A departure can overlap a replacement with the same UUID.
    pub(in crate::game::server_side) fn level_target_by_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dim: Dim,
        uuid: [i32; 4],
    ) -> Option<Target> {
        let dimension = dim.key();
        let mut table = self.common.resident_entities.table.borrow_mut();
        let mut after = None;
        loop {
            let id = table.level_uuid_candidate(dimension, uuid, after)?;
            if let EntityLookup::Found {
                value: (target, true),
                ..
            } = table.entity_lookup(&dimension, id.get(), |at| {
                self.locate_server_resident_owner(lp, at)
            }) && self.resident_source_target_visible(lp, dimension, target)
            {
                return Some(target);
            }
            after = Some(id);
        }
    }

    /// `PersistentEntitySectionManager.isLoaded(UUID)` for the destination level in place,
    /// including the in-place player and any guests in this level, independently of command visibility.
    pub(in crate::game) fn is_loaded_uuid_in_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: [i32; 4],
    ) -> bool {
        if self
            .level_target_by_uuid(lp, lp.common.lv.dim(), uuid)
            .is_some()
        {
            return true;
        }
        if self
            .common
            .resident_entities
            .local_player
            .location()
            .is_none()
            && lp.pl.lan_acting.is_none()
            && lp.common.pl.player.is_some()
            && self.common.level.player_uuid == Some(uuid)
        {
            return true;
        }
        self.server
            .lan
            .iter()
            .flat_map(|h| h.hub.guests.iter())
            .any(|g| {
                g.placed
                    && !g.released
                    && Dim::from_id(&g.dimension) == lp.common.lv.dim()
                    && sunrise_sim::lan::playerdata::uuid_ints(g.uuid) == uuid
            })
    }

    /// Find the canonical level without swapping or probing physical families.
    pub(in crate::game) fn resident_target_dimension(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        target: Target,
    ) -> Option<Dim> {
        let id = self.resident_target_id(lp, target)?;
        let found = match self.server_resident_entity(lp, id) {
            EntityLookup::Found { location, value }
                if value == target
                    || matches!(
                        (value, target),
                        (Target::Player, Target::Guest(_)) | (Target::Guest(_), Target::Player)
                    ) =>
            {
                location
            }
            _ => return None,
        };
        Some(match found.owner.dimension {
            DimensionKey::OVERWORLD => Dim::Overworld,
            DimensionKey::NETHER => Dim::Nether,
            DimensionKey::END => Dim::End,
            key => Dim::Extra(key),
        })
    }

    /// A new epoch invalidates every old producer before rebinding retained levels.
    pub fn reset_entity_residency(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        self.reset_entity_residency_with_membership(lp, cfg!(any(test, feature = "state-digest")));
    }

    #[inline(always)]
    pub(in crate::game) fn reset_entity_residency_with_membership(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        enabled: bool,
    ) {
        let table = self.common.resident_entities.table.get_mut();
        table.reset_with_membership(enabled);
        let journal = table.producer();
        self.bind_resident_owners(
            lp,
            &journal,
            lp.common.lv.dim().key(),
            self.common.is_logical_server(),
        );
        self.bind_specialized_resident_owners(lp, &journal);
        if self.common.is_logical_server() {
            lp.common
                .lv
                .persist
                .bind_exceptional_membership(&journal, lp.common.lv.dim().key());
            for arrival in &mut self.common.end.arrivals {
                arrival.bind_membership(&journal);
            }
            if let Some(super::natural_spawning::NaturalAdmission::Detached(candidate)) =
                &mut self.server.natural_admission
            {
                candidate.membership.rebind(&journal);
            }
        }
        for (dim, parked) in self.server.levels.0.parked_levels_mut() {
            parked.bind_resident_owners(&journal, dim.key(), true);
            parked
                .lv
                .persist
                .bind_exceptional_membership(&journal, dim.key());
        }
    }
}

impl crate::game::ServerGame<'_> {
    /// Share the parked stores, world and tickets and the game's transaction/admission records for the lifetime of the result; other shared game borrows remain available.
    #[cfg(any(test, feature = "state-digest"))]
    #[inline(always)]
    pub fn parked_membership_sources(&self, dim: Dim) -> Option<MembershipSources<'_>> {
        let parked = self.server.levels.0.parked(dim)?;
        Some(MembershipSources {
            entities: &parked.lv.entities,
            others: &parked.server.others.0,
            persist: &parked.lv.persist,
            world: &parked.lv.world,
            tickets: &parked.server.chunk_ticking.tickets,
            transactions: &self.common.transactions,
            native_lifecycle: &self.common.native_lifecycle,
        })
    }

    /// Resolve through the exact owner, never by trying dimension swaps.
    pub(in crate::game) fn locate_server_resident_owner(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        at: Location,
    ) -> Option<SourceEntity<(Target, bool)>> {
        if matches!(
            at.owner.kind,
            sunrise_sim::join_seq::residency::Kind::Player
                | sunrise_sim::join_seq::residency::Kind::Hook
        ) {
            return self
                .locate_specialized_resident_owner(lp, at)
                .map(|mut source| {
                    source.value.1 &=
                        self.resident_source_target_visible(lp, at.owner.dimension, source.value.0);
                    source
                });
        }
        if at.owner.dimension == lp.common.lv.dim().key() {
            // An open transaction's removal reads as gone already.
            return self.locate_resident_owner(lp, at).map(|mut source| {
                source.value.1 &= !self.removal_pending(lp, &source.value.0);
                source
            });
        }
        let dim = match at.owner.dimension {
            DimensionKey::OVERWORLD => Dim::Overworld,
            DimensionKey::NETHER => Dim::Nether,
            DimensionKey::END => Dim::End,
            key => Dim::Extra(key),
        };
        // The transactions stay with the game when a level is parked: its pending removals too.
        self.server
            .levels
            .0
            .parked(dim)?
            .locate_resident_owner(at)
            .map(|mut source| {
                source.value.1 &= !self.removal_pending_in(lp, dim, &source.value.0);
                source
            })
    }

    pub fn server_resident_entity(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> EntityLookup<Target> {
        let found = self
            .common
            .resident_entities
            .table
            .borrow_mut()
            .server_entity_lookup(id, |at| self.locate_server_resident_owner(lp, at));
        match found {
            EntityLookup::Found {
                location,
                value: (value, true),
            } => EntityLookup::Found { location, value },
            EntityLookup::Found {
                value: (_, false), ..
            }
            | EntityLookup::Missing => EntityLookup::Missing,
            EntityLookup::Taken => EntityLookup::Taken,
        }
    }
}

/// Which passes of the server tick the level in place runs: the first
/// reads the network (`Hub::poll`), the last ends the tick for every player
/// (`Hub::end_tick`). A tick with one level is both. `running` is the
/// tick rate manager's answer for this server tick, asked once before the
/// levels (`MinecraftServer.tickServer`); `None` outside `tick_server`.
#[derive(Clone, Copy)]
pub struct Pass {
    pub first: bool,
    pub last: bool,
    pub running: Option<bool>,
    /// Set once this level's player packets were handled before block ticks.
    pub packets_drained: bool,
}

impl Default for Pass {
    fn default() -> Self {
        Self {
            first: true,
            last: true,
            running: None,
            packets_drained: false,
        }
    }
}

pub(in crate::game) enum ServerTickPhase {
    Level(usize, Dim),
    IdleLevel(Dim),
    Connections,
}

/// `MinecraftServer.tickChildren`: finish the level phase before ticking connections.
pub(in crate::game) fn server_tick_phases<'a>(
    dimensions: &'a [Dim],
    active: &'a [Dim],
) -> impl Iterator<Item = ServerTickPhase> + 'a {
    let mut active = active.iter().copied().enumerate().peekable();
    dimensions
        .iter()
        .copied()
        .map(move |dim| match active.next_if(|(_, next)| *next == dim) {
            Some((index, _)) => ServerTickPhase::Level(index, dim),
            None => ServerTickPhase::IdleLevel(dim),
        })
        .chain(std::iter::once(ServerTickPhase::Connections))
}

/// How long a server tick took and what it spent the time in.
pub struct TickTiming {
    pub wall_ms: f32,
    pub cpu_ms: Option<f32>,
    /// Spans recorded inside the tick only, in observation order.
    pub raw: Vec<sunrise_level::spans::Span>,
}

/// Every open level of the server, by dimension, in `MinecraftServer.levels` order.
#[derive(Default)]
pub struct Levels {
    /// Every open level, announced ones in `order`'s sequence first; a turn's level leaves its slot empty.
    slots: Vec<LevelSlot>,
    /// Each slot's index by dimension; never iterated.
    slot_of: sunrise_core::fast_hash::FxHashMap<Dim, u32>,
    /// 1-based slot index for Overworld, Nether, and End (`0` = absent); mirrors `slot_of`.
    builtin_slots: [u32; 3],
    /// The level the last turn released and the next turn takes; `None` while a turn runs.
    last: Option<Dim>,
    /// The slot the level in hand came from, empty while it is in hand; `None` when that level has no slot.
    held: Option<Dim>,
    /// Identity of the `CommonLevel` currently in hand; `None` between turns.
    held_common_id: Option<u64>,
    order: Vec<Dim>,
    tick_order: Vec<Dim>,
    incarnations: Vec<LevelIncarnation>,
    scope: LevelRegistryScope,
    reset_generation: u64,
    /// The level `close_loaded_levels_for_stop` closed while it was in place, wherever it now sits.
    pub(in crate::game) closed_shell: Option<Dim>,
    shell_generation: u64,
    /// The levels a mod asked to have saved (`level_request_save`), each once, saved at the start
    /// of the next server tick.
    pub requested_saves: Vec<Dim>,
    /// The levels mods opened while the server runs, and the requests waiting to be applied.
    pub runtime: super::runtime_levels::RuntimeTable,
    /// The entities that travelled to another level lately: the id each had, to the id it
    /// arrived with and when. A kill credit recorded under the old id follows it there.
    travels: HashMap<u32, (u32, i64)>,
    /// A panic was caught by `with_turn` or a teardown catch: rest checks no longer hold (debug builds only).
    #[cfg(debug_assertions)]
    unwound: bool,
}

/// One open level's place in `Levels`: the level itself, or empty while a turn holds it.
struct LevelSlot {
    dim: Dim,
    level: Option<Parked>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelId {
    pub(in crate::game) dim: Dim,
    epoch: Option<WorldEpoch>,
    scope: LevelRegistryScope,
    opened: (u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct LevelRegistryScope(u64);

impl Default for LevelRegistryScope {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("level registry identities exhausted"),
        )
    }
}

pub(in crate::game) enum LevelResidence {
    Installed,
    Parked(Dim),
}

struct LevelIncarnation {
    dim: Dim,
    generation: u64,
    open: bool,
}

impl Levels {
    pub(in crate::game) fn locate_open(
        &self,
        dim: Dim,
        epoch: Option<WorldEpoch>,
        installed: Dim,
    ) -> Option<LevelId> {
        if self.closed_shell == Some(dim) || (dim != installed && !self.is_parked(dim)) {
            return None;
        }
        Some(LevelId {
            dim,
            epoch,
            scope: self.scope,
            opened: self.incarnation(dim)?,
        })
    }

    pub(in crate::game) fn locate_exact(
        &self,
        id: LevelId,
        epoch: Option<WorldEpoch>,
        installed: Dim,
    ) -> Option<LevelResidence> {
        if id.scope != self.scope || self.locate_open(id.dim, epoch, installed)? != id {
            return None;
        }
        Some(if id.dim == installed {
            LevelResidence::Installed
        } else {
            LevelResidence::Parked(id.dim)
        })
    }

    #[inline(always)]
    pub(in crate::game) fn incarnation(&self, dim: Dim) -> Option<(u64, u64)> {
        let generation = self
            .incarnations
            .iter()
            .find(|level| level.dim == dim)
            .map_or(Some(0), |level| level.open.then_some(level.generation))?;
        Some((self.reset_generation, generation))
    }

    #[inline(always)]
    pub(in crate::game) fn open_incarnation(&mut self, dim: Dim) {
        if let Some(level) = self.incarnations.iter_mut().find(|level| level.dim == dim) {
            level.generation = level
                .generation
                .checked_add(1)
                .expect("level incarnations exhausted");
            level.open = true;
        } else {
            self.incarnations.push(LevelIncarnation {
                dim,
                generation: 1,
                open: true,
            });
        }
    }

    #[inline(always)]
    fn close_incarnation(&mut self, dim: Dim) {
        if let Some(level) = self.incarnations.iter_mut().find(|level| level.dim == dim) {
            level.open = false;
        } else {
            self.incarnations.push(LevelIncarnation {
                dim,
                generation: 0,
                open: false,
            });
        }
    }

    pub(in crate::game) fn parked_target_visible(&self, dim: Dim, target: &Target) -> Option<bool> {
        let parked = self.parked(dim)?;
        Some(
            !parked.lv.persist.removals.contains(target)
                && !parked.lv.persist.destroying_vehicles.contains(target),
        )
    }

    /// Note that the entity `from` arrived in another level as `to` at `now`. A kill credit
    /// lasts a hundred ticks, so a travel older than that names nothing still credited.
    pub(in crate::game::server_side) fn note_travel(&mut self, from: u32, to: u32, now: i64) {
        self.travels.retain(|_, &mut (_, at)| now - at <= 100);
        self.travels.insert(from, (to, now));
    }

    /// The id the entity `from` arrived with in another level, if it travelled lately.
    pub(in crate::game::server_side) fn travelled(&self, from: u32) -> Option<u32> {
        self.travels.get(&from).map(|&(to, _)| to)
    }

    /// Queue `dim` to be saved at the start of the next server tick; a level already queued is
    /// not queued twice.
    pub fn request_save(&mut self, dim: Dim) {
        if !self.requested_saves.contains(&dim) {
            self.requested_saves.push(dim);
        }
    }

    /// Whether a save of `dim` is still waiting for a tick that admits
    /// saves (the #2488 gate holds it back).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn save_pending(&self, dim: Dim) -> bool {
        self.requested_saves.contains(&dim)
    }

    /// Drop a save of `dim` still waiting for a tick: its level is gone.
    pub(in crate::game::server_side) fn cancel_requested_save(&mut self, dim: Dim) {
        self.requested_saves.retain(|saved| *saved != dim);
    }

    /// Whether mods have already been notified of `dim` opening.
    pub fn has_loaded_levels(&self) -> bool {
        !self.order.is_empty()
    }

    /// Clear every level and dimensions recorded as heard open.
    pub fn clear(&mut self) {
        debug_assert!(
            self.last.is_none(),
            "Levels::clear at rest would leave last naming a dropped level"
        );
        let detached = std::mem::take(&mut self.slots);
        self.slot_of.clear();
        self.builtin_slots = [0; 3];
        self.held = None;
        self.order.clear();
        self.reset_generation = self
            .reset_generation
            .checked_add(1)
            .expect("level registry generations exhausted");
        self.incarnations.clear();
        self.tick_order.clear();
        self.closed_shell = None;
        self.requested_saves.clear();
        self.runtime.clear();
        drop(detached);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub fn reset_active_closed_for_test(&mut self, active: Dim) {
        self.closed_shell = None;
        if self.incarnation(active).is_none() {
            self.open_incarnation(active);
        }
    }

    /// A slot's rank: its dimension's position in `order`, unannounced ones after every announced one.
    fn rank(&self, dim: Dim) -> usize {
        self.order
            .iter()
            .position(|&level| level == dim)
            .unwrap_or(self.order.len())
    }

    /// Stable-sorts the slots by rank and rebuilds the index.
    fn reorder(&mut self) {
        let mut ranked: Vec<(usize, usize)> = self
            .slots
            .iter()
            .enumerate()
            .map(|(index, slot)| (self.rank(slot.dim), index))
            .collect();
        ranked.sort_unstable();
        if ranked
            .iter()
            .enumerate()
            .any(|(at, &(_, index))| at != index)
        {
            let mut old: Vec<Option<LevelSlot>> = std::mem::take(&mut self.slots)
                .into_iter()
                .map(Some)
                .collect();
            self.slots = ranked
                .iter()
                .map(|&(_, index)| old[index].take().expect("each slot is placed once"))
                .collect();
        }
        self.slot_of.clear();
        self.builtin_slots = [0; 3];
        for (index, slot) in self.slots.iter().enumerate() {
            self.slot_of.insert(slot.dim, index as u32);
            if let Some(b) = Self::builtin_slot_entry(slot.dim) {
                self.builtin_slots[b] = (index as u32) + 1;
            }
        }
    }

    #[inline(always)]
    fn builtin_slot_entry(dim: Dim) -> Option<usize> {
        match dim {
            Dim::Overworld => Some(0),
            Dim::Nether => Some(1),
            Dim::End => Some(2),
            Dim::Extra(_) => None,
        }
    }

    #[inline(always)]
    fn slot_index(&self, dim: Dim) -> Option<usize> {
        let raw = match dim {
            Dim::Overworld => self.builtin_slots[0],
            Dim::Nether => self.builtin_slots[1],
            Dim::End => self.builtin_slots[2],
            Dim::Extra(_) => return self.slot_of.get(&dim).map(|&index| index as usize),
        };
        raw.checked_sub(1).map(|index| index as usize)
    }

    #[inline(always)]
    fn has_empty_slot(&self, dim: Dim) -> bool {
        self.slot_index(dim)
            .is_some_and(|index| self.slots[index].level.is_none())
    }

    /// The resting level in `dim`: `None` if there is none, or its slot is empty. Between turns the level the last turn released counts.
    #[inline(always)]
    pub fn parked(&self, dim: Dim) -> Option<&Parked> {
        let index = self.slot_index(dim)?;
        self.slots[index].level.as_ref()
    }

    /// Whether a level rests in `dim`. Between turns the level the last turn released counts.
    pub fn is_parked(&self, dim: Dim) -> bool {
        self.parked(dim).is_some()
    }

    /// How many levels rest. Between turns the level the last turn released counts.
    pub fn parked_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.level.is_some())
            .count()
    }

    pub(in crate::game) fn parked_levels(&self) -> impl Iterator<Item = (Dim, &Parked)> {
        self.slots
            .iter()
            .filter_map(|slot| slot.level.as_ref().map(|level| (slot.dim, level)))
    }

    pub(in crate::game) fn parked_levels_mut(
        &mut self,
    ) -> impl Iterator<Item = (Dim, &mut Parked)> {
        self.slots
            .iter_mut()
            .filter_map(|slot| slot.level.as_mut().map(|level| (slot.dim, level)))
    }

    /// Empties `dim`'s slot and keeps its place; the caller sets `held`.
    #[inline(always)]
    pub(in crate::game) fn take_parked(&mut self, dim: Dim) -> Option<Parked> {
        let index = self.slot_index(dim)?;
        self.slots[index].level.take()
    }

    #[inline(always)]
    pub(in crate::game) fn has_last(&self) -> bool {
        self.last.is_some()
    }

    fn put(&mut self, dim: Dim, level: Parked, strict: bool) -> Option<Parked> {
        if let Some(index) = self.slot_index(dim) {
            let slot = &mut self.slots[index];
            if slot.level.is_some() {
                debug_assert!(!strict, "{} already holds a level", dim.id());
                log::error!(
                    "{} already holds a level; the stored one is dropped",
                    dim.id()
                );
                let replaced = slot.level.replace(level);
                if self.closed_shell == Some(dim) {
                    self.closed_shell = None;
                    self.shell_generation = self
                        .shell_generation
                        .checked_add(1)
                        .expect("closed shell generations exhausted");
                }
                return replaced;
            }
            slot.level.replace(level)
        } else {
            self.slots.push(LevelSlot {
                dim,
                level: Some(level),
            });
            self.slot_of.insert(dim, (self.slots.len() - 1) as u32);
            self.reorder();
            None
        }
    }

    fn put_back(&mut self, level: Parked, now_held: Option<Dim>, strict: bool) -> Option<Parked> {
        let label = level.lv.dim();
        debug_assert!(
            !strict || self.held.is_none_or(|home| home == label),
            "a level left the hand under another label"
        );
        let displaced = self.put(label, level, strict);
        self.held = now_held;
        displaced
    }

    /// Fills the level's own slot, creating and ranking it if missing: for a level that was never in hand.
    pub(in crate::game) fn park(&mut self, level: Parked) {
        let dim = level.lv.dim();
        debug_assert!(self.held != Some(dim), "{} is the level in hand", dim.id());
        drop(self.put(dim, level, true));
    }

    /// The level that just left the hand goes back to its own slot.
    pub(in crate::game) fn park_left(&mut self, level: Parked, now_held: Option<Dim>) {
        drop(self.put_back(level, now_held, true));
    }

    /// Removes the slot: the level closes.
    pub(in crate::game) fn close_slot(&mut self, dim: Dim) -> Option<Parked> {
        debug_assert!(self.held != Some(dim), "{} is the level in hand", dim.id());
        if self.closed_shell == Some(dim) {
            self.closed_shell = None;
        }
        let index = self.slot_index(dim)?;
        let slot = self.slots.remove(index);
        self.reorder();
        slot.level
    }

    /// The storage lifetime of `dim`'s level, `installed` being the level in place; `None` for a closed shell or no level.
    pub(in crate::game) fn level_instance(&self, installed: &CommonLevel, dim: Dim) -> Option<u64> {
        if self.closed_shell == Some(dim) {
            return None;
        }
        if installed.dim() == dim {
            return Some(installed.instance_id());
        }
        self.parked(dim).map(|level| level.lv.instance_id())
    }

    /// `dim`'s level in place or parked, `None` for a closed shell or no level.
    pub(in crate::game) fn level_common_mut<'a>(
        &'a mut self,
        installed: &'a mut CommonLevel,
        dim: Dim,
    ) -> Option<&'a mut CommonLevel> {
        if self.closed_shell == Some(dim) {
            return None;
        }
        if installed.dim() == dim {
            return Some(installed);
        }
        self.parked_mut(dim).map(|level| &mut *level.lv)
    }

    /// The storage lifetime `key` names, in place or parked, without entering it; `None` for a closed shell, a gone level or another lifetime.
    pub(in crate::game) fn physical_level<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        key: LevelKey,
    ) -> Option<PhysicalLevel<'a>> {
        if self.closed_shell == Some(key.dim) {
            return None;
        }
        let (level, server) = if lp.common.lv.dim() == key.dim {
            (&mut *lp.common.lv, &mut *lp.lv)
        } else {
            let parked = self.parked_mut(key.dim)?;
            (&mut *parked.lv, &mut *parked.server)
        };
        (level.instance_id() == key.instance).then_some(PhysicalLevel { level, server })
    }

    /// Whether the level in hand can start a new lifetime as `dim`.
    pub(in crate::game) fn check_adoption(&self, active: Dim, dim: Dim) -> Result<()> {
        if let Some(home) = self.held {
            if home != dim {
                let index = self
                    .slot_index(home)
                    .ok_or_else(|| format!("{} has no slot for the level in hand", home.id()))?;
                if self.slots[index].level.is_some() {
                    return Err(
                        format!("{}'s slot is full while its level is in hand", home.id()).into(),
                    );
                }
                if self.slot_index(dim).is_some() {
                    return Err(format!("{} is already open", dim.id()).into());
                }
                if self.closed_shell == Some(home) {
                    return Err(format!("{} is the closed level", home.id()).into());
                }
            }
        } else {
            if self.slot_index(dim).is_some() {
                return Err(format!("{} is already open", dim.id()).into());
            }
            if active != dim && self.closed_shell == Some(active) {
                return Err(format!("{} is the closed level", active.id()).into());
            }
        }
        Ok(())
    }

    /// The level in hand started a new lifetime as `dim` (`check_adoption` passed): its slot takes that label.
    pub(in crate::game) fn adopt_held(&mut self, dim: Dim, common_id: u64) {
        if let Some(home) = self.held.filter(|&home| home != dim) {
            let index = self.slot_index(home).expect("the held slot exists");
            self.slots[index].dim = dim;
            self.held = Some(dim);
            self.reorder();
        }
        self.held_common_id = Some(common_id);
    }

    /// The level in hand leaves for a local and will not come back to its slot.
    pub(in crate::game) fn forget_held_slot(&mut self) {
        let Some(dim) = self.held.take() else {
            return;
        };
        if let Some(index) = self.slot_index(dim) {
            debug_assert!(
                self.slots[index].level.is_none(),
                "{}'s slot is full while its level is in hand",
                dim.id()
            );
            self.slots.remove(index);
            self.reorder();
        }
    }

    pub(in crate::game) fn announce(&mut self, dim: Dim) {
        self.order.push(dim);
        self.reorder();
    }

    pub(in crate::game) fn retire_at(&mut self, index: usize) {
        self.order.remove(index);
        self.reorder();
    }

    /// Marks `dim` as the one closed level; an earlier shell goes with its slot.
    pub(in crate::game) fn mark_closed_shell(&mut self, dim: Dim) {
        let evicted = self
            .closed_shell
            .filter(|&previous| previous != dim)
            .and_then(|previous| self.close_slot(previous));
        self.closed_shell = Some(dim);
        self.shell_generation = self
            .shell_generation
            .checked_add(1)
            .expect("closed shell generations exhausted");
        drop(evicted);
    }

    /// Identity of the current closed shell instance, distinct across replacements and resets.
    fn shell_identity(&self) -> (LevelRegistryScope, u64, u64) {
        (self.scope, self.reset_generation, self.shell_generation)
    }

    /// Identity of a retired dimension's incarnation, distinct across reopens and resets.
    fn retired_identity(&self, dim: Dim) -> (LevelRegistryScope, u64, u64) {
        let generation = self
            .incarnations
            .iter()
            .find(|level| level.dim == dim)
            .map_or(0, |level| level.generation);
        (self.scope, self.reset_generation, generation)
    }

    /// Puts the level a turn held back to rest and names it as the one the next turn takes; returns any displaced level.
    #[inline(always)]
    pub(in crate::game) fn rest(
        &mut self,
        server: Box<ServerLevel>,
        lv: Box<CommonLevel>,
    ) -> Option<Parked> {
        let dim = lv.dim();
        let level = Parked {
            server,
            lv,
            lan_states: Default::default(),
        };
        let displaced = self.put_back(level, None, true);
        self.held_common_id = None;
        self.last = Some(dim);
        displaced
    }

    /// As `rest`, never asserting: returns any displaced level so the caller drops it after restoring all turn state.
    pub(in crate::game) fn rest_after_unwind(
        &mut self,
        server: Box<ServerLevel>,
        lv: Box<CommonLevel>,
    ) -> Option<Parked> {
        let dim = lv.dim();
        let level = Parked {
            server,
            lv,
            lan_states: Default::default(),
        };
        let displaced = self.put_back(level, None, false);
        self.held_common_id = None;
        self.last = Some(dim);
        displaced
    }

    /// Takes the level the last turn released into hand.
    #[inline(always)]
    pub(in crate::game) fn take_last(&mut self) -> (Box<ServerLevel>, Box<CommonLevel>) {
        let dim = self.last.take().expect("no level at rest");
        let mut level = self
            .take_parked(dim)
            .expect("the level at rest is missing from its slot");
        level.server.owner_scope = Some(self.scope);
        self.held = Some(dim);
        self.held_common_id = Some(level.lv.instance_id());
        (level.server, level.lv)
    }

    /// Whether `lp` belongs to a turn issued by this server's level registry.
    #[inline(always)]
    pub(in crate::game) fn owns_turn(&self, lp: &ServerTurn) -> bool {
        lp.lv.owner_scope == Some(self.scope)
            && self.held_common_id == Some(lp.common.lv.instance_id())
    }

    /// Stamps a newly constructed turn with this server's level registry identity.
    #[inline(always)]
    pub(in crate::game) fn stamp_turn(&mut self, lp: &mut ServerTurn) {
        lp.lv.owner_scope = Some(self.scope);
        self.held_common_id = Some(lp.common.lv.instance_id());
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn drop_parked_slot_for_test(&mut self, dim: Dim) -> Option<Parked> {
        debug_assert!(self.held != Some(dim), "{} is the level in hand", dim.id());
        let index = self.slot_index(dim)?;
        let slot = self.slots.remove(index);
        self.reorder();
        slot.level
    }

    #[cfg(debug_assertions)]
    pub(in crate::game) fn assert_at_rest(&self) {
        if self.unwound {
            return;
        }
        let last = self
            .last
            .expect("a turn ended without putting its level to rest");
        assert_eq!(
            self.held, None,
            "the level in hand at rest still claims a slot"
        );
        assert_eq!(
            self.slot_of.len(),
            self.slots.len(),
            "a dimension has two slots, or a slot has no index"
        );
        for (index, slot) in self.slots.iter().enumerate() {
            assert_eq!(
                self.slot_of.get(&slot.dim),
                Some(&(index as u32)),
                "{}'s index is stale",
                slot.dim.id()
            );
            assert_eq!(
                self.slot_index(slot.dim),
                Some(index),
                "{}'s fast slot index is stale",
                slot.dim.id()
            );
            let level = slot.level.as_ref().unwrap_or_else(|| {
                panic!(
                    "the open level {} is neither in a turn nor at rest",
                    slot.dim.id()
                )
            });
            assert_eq!(
                level.lv.dim(),
                slot.dim,
                "slot {} holds {}",
                slot.dim.id(),
                level.lv.dim().id()
            );
        }
        for dim in [Dim::Overworld, Dim::Nether, Dim::End] {
            assert_eq!(
                self.slot_index(dim),
                self.slot_of.get(&dim).map(|&index| index as usize),
                "{}'s fast slot index disagrees with slot_of",
                dim.id()
            );
        }
        assert!(
            self.slot_of.contains_key(&last),
            "{} was released but is not at rest",
            last.id()
        );
        for &dim in &self.order {
            assert!(
                self.slot_of.contains_key(&dim),
                "{} is announced but has no slot",
                dim.id()
            );
        }
        let ranks: Vec<usize> = self.slots.iter().map(|slot| self.rank(slot.dim)).collect();
        assert!(
            ranks.windows(2).all(|pair| pair[0] <= pair[1]),
            "slots are out of levels order"
        );
        if let Some(shell) = self.closed_shell {
            assert!(
                self.slot_of.contains_key(&shell),
                "the closed level {} is nowhere",
                shell.id()
            );
        }
    }

    /// A panic was caught around or inside a turn's teardown: stop checking rest invariants (no-op in release).
    pub(in crate::game) fn note_unwound(&mut self) {
        #[cfg(debug_assertions)]
        {
            self.unwound = true;
        }
    }

    pub(in crate::game::server_side) fn abort_parked_generation(&mut self) {
        for (_, level) in self.parked_levels_mut() {
            level.server.streaming.abort_generation();
        }
    }

    pub fn parked_save_dir(&self, dim: Dim) -> Option<&Arc<SaveDir>> {
        self.parked(dim).map(|level| &level.server.save.0)
    }

    /// A parked level, without opening or loading it.
    pub fn parked_world(&self, dim: Dim) -> Option<&World> {
        self.parked(dim).map(|level| &level.lv.world)
    }

    /// The world of the level not in place whose dimension is `dimension`
    /// (`minecraft:the_nether`), found without collecting the parked levels.
    pub fn parked_world_of(&self, dimension: &str) -> Option<&World> {
        self.parked_levels()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| &level.lv.world)
    }

    /// Block ticks belonging to an open level that is not currently in place.
    pub(in crate::game) fn parked_block_ticks_of(&self, dimension: &str) -> Option<&Ticks> {
        self.parked_levels()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| &level.lv.block_ticks)
    }

    pub(in crate::game) fn parked_lid_openers_of(
        &self,
        dimension: &str,
    ) -> Option<&HashMap<(i32, i32, i32), i32>> {
        self.parked_of(dimension)
            .map(|level| &level.server.lid_openers)
    }

    /// The world of the level not in place whose dimension is `dimension`, to
    /// change.
    pub fn parked_world_mut_of(&mut self, dimension: &str) -> Option<&mut World> {
        self.parked_levels_mut()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| &mut level.lv.world)
    }

    /// The streaming of the level not in place whose dimension is `dimension`.
    pub fn parked_streaming_of(&self, dimension: &str) -> Option<&ChunkStreamer> {
        self.parked_levels()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| &level.server.streaming)
    }

    /// A parked level's existing generator query worker, without switching levels.
    pub(in crate::game::server_side) fn parked_locator_of(
        &self,
        dimension: &str,
    ) -> Option<Arc<VanillaTerrain>> {
        self.parked_of(dimension)?.lv.end.locator()
    }

    /// The streaming of the level not in place whose dimension is `dimension`, to change.
    pub(in crate::game::server_side) fn parked_streaming_of_mut(
        &mut self,
        dimension: &str,
    ) -> Option<&mut ChunkStreamer> {
        self.parked_levels_mut()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| &mut level.server.streaming)
    }

    /// `ServerChunkCache.tick` of the parked levels that `tick` names: their `UNKNOWN` tickets
    /// purged (`TicketStorage.purgeStaleTickets`) when `purge`, then their recent FULL lookups
    /// forgotten (`clearCache`).
    pub(in crate::game::server_side) fn tick_parked_chunk_caches(
        &mut self,
        purge: bool,
        tick: impl Fn(Dim) -> bool,
    ) {
        for (dim, level) in self.parked_levels_mut() {
            if tick(dim) {
                if purge {
                    level.server.streaming.purge_unknown_tickets();
                }
                level.server.streaming.clear_full_lookups();
            }
        }
    }

    /// `ServerLevel.setChunkForced`: force a column in an already open level without changing the acting
    /// player's level; the same queue and load barrier serve the active level.
    pub(in crate::game::server_side) fn force_parked_chunk(
        &mut self,
        dimension: &str,
        x: i32,
        z: i32,
        forced: bool,
    ) -> Option<bool> {
        let level = self.parked_mut_of(dimension)?;
        Some(
            level
                .server
                .streaming
                .set_forced_loaded(&mut level.lv.world, x, z, forced),
        )
    }

    pub(in crate::game) fn parked_anims(&self, dim: Dim) -> Option<&BlockEntityLevelTicks> {
        self.parked(dim).map(|level| &level.server.anims)
    }

    /// The worlds of the levels not in place.
    /// A parked level's world border.
    pub fn parked_border(&self, dim: Dim) -> Option<&sunrise_level::worldborder::WorldBorder> {
        self.parked(dim).map(|level| &level.lv.border)
    }

    pub(in crate::game::server_side) fn install_profession_save_snapshots(
        &self,
        table: Arc<sunrise_sim::mobs::villager::ResolvedProfessions>,
    ) {
        for (_, level) in self.parked_levels() {
            level
                .server
                .save
                .0
                .install_profession_snapshot(table.clone());
        }
    }

    pub(in crate::game::server_side) fn install_attachment_codec_context(
        &self,
        codec: sunrise_mod_runtime::attachments::SharedCodecContext,
    ) {
        for (_, level) in self.parked_levels() {
            level.server.save.0.install_codec_context(codec.clone());
        }
    }

    /// The generators of the parked levels, for the world snapshots their workers read.
    pub(in crate::game::server_side) fn parked_terrains(
        &self,
    ) -> impl Iterator<Item = Arc<VanillaTerrain>> {
        self.parked_levels()
            .filter_map(|(_, level)| level.lv.end.locator())
    }

    pub(in crate::game::server_side) fn parked_worlds(&self) -> impl Iterator<Item = &World> {
        self.parked_levels().map(|(_, level)| &level.lv.world)
    }

    /// The streamers of the levels not in place.
    pub(in crate::game::server_side) fn parked_streamings(
        &self,
    ) -> impl Iterator<Item = &ChunkStreamer> {
        self.parked_levels()
            .map(|(_, level)| &level.server.streaming)
    }

    /// The level not in place, in `dim`.
    #[inline(always)]
    pub fn parked_mut(&mut self, dim: Dim) -> Option<&mut Parked> {
        let index = self.slot_index(dim)?;
        self.slots[index].level.as_mut()
    }

    /// A parked level by its exact dimension identity, without swapping it in.
    pub fn parked_of(&self, dimension: &str) -> Option<&Parked> {
        self.parked_levels()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| level)
    }
    pub(in crate::game::server_side) fn parked_mut_of(
        &mut self,
        dimension: &str,
    ) -> Option<&mut Parked> {
        self.parked_levels_mut()
            .find(|(dim, _)| dim.id() == dimension)
            .map(|(_, level)| level)
    }

    /// Whether a parked level's general rows hold any of these UUIDs (#792's
    /// dimension-transfer check: a destination may not already hold a row
    /// of the travelling tree's UUIDs).
    pub(in crate::game::server_side) fn parked_general_holds_any_uuid(
        &self,
        dim: Dim,
        uuids: &std::collections::HashSet<[i32; 4]>,
    ) -> bool {
        self.parked(dim).is_some_and(|parked| {
            parked
                .lv
                .entities
                .general
                .rows
                .iter()
                .any(|row| uuids.contains(&row.uuid))
        })
    }

    /// The entities of a parked level, counted as `Game::entity_count` counts the one in place.
    pub(in crate::game::server_side) fn parked_entity_count(&self, dim: Dim) -> Option<usize> {
        let l = self.parked(dim)?;
        Some(
            l.lv.entities.mobs.iter().filter(|m| !m.removed).count()
                + l.lv.entities.dropped.len()
                + l.lv.entities.orbs.len()
                + l.lv.entities.projectiles.len()
                + l.lv.entities.carts.len()
                + l.lv.entities.boats.len()
                + l.lv.entities.falling.len()
                + l.lv.entities.paintings.len()
                + l.lv.entities.item_frames.len()
                + l.lv.entities.armor_stands.len()
                + l.lv.entities.cushions.len()
                + l.lv.entities.tridents.len()
                + l.lv.entities.rockets.len()
                + l.lv.entities.tnts.len(),
        )
    }

    /// The mobs of a parked level.
    pub(in crate::game::server_side) fn parked_mobs(&self, dim: Dim) -> Option<&[Mob]> {
        self.parked(dim).map(|level| &*level.lv.entities.mobs)
    }

    pub(in crate::game::server_side) fn parked_perf_views(
        &self,
    ) -> impl Iterator<Item = (Dim, &World, EntityCountView<'_>)> {
        self.parked_levels().map(|(dim, level)| {
            (
                dim,
                &level.lv.world,
                entity_count_view!(level.lv.entities, &level.server.others.0),
            )
        })
    }

    /// A parked level's loose entities, for `sunrise-report`: items, experience orbs,
    /// projectiles, minecarts and boats.
    pub(in crate::game::server_side) fn parked_entity_counts(
        &self,
        dim: Dim,
    ) -> Option<[usize; 5]> {
        self.parked(dim).map(|l| {
            [
                l.lv.entities.dropped.len(),
                l.lv.entities.orbs.len(),
                l.lv.entities.projectiles.len(),
                l.lv.entities.carts.len(),
                l.lv.entities.boats.len(),
            ]
        })
    }

    /// The levels that are not in place, by dimension.
    pub(in crate::game::server_side) fn parked_dims(&self) -> Vec<Dim> {
        self.parked_levels().map(|(dim, _)| dim).collect()
    }
}

/// Build a parked level out of line so `open_level` keeps its stack small while
/// `make_streaming` decodes worldgen density graphs.
#[inline(never)]
fn box_parked(
    dim: Dim,
    world: World,
    streaming: ChunkStreamer,
    locator: Option<Arc<VanillaTerrain>>,
    save: Arc<SaveDir>,
    seed: i64,
    border: sunrise_level::worldborder::WorldBorder,
) -> Box<Parked> {
    // Keep this order: the defaults draw thread-local RandomStates.
    let end = EndLevelState::new(locator);
    let entities = Default::default();
    let block_ticks = Ticks::new(seed as i32);
    let tick_chunks = Default::default();
    let chunk_ticking = Default::default();
    let portal_states = Default::default();
    let others = Default::default();
    let hoppers = HashMap::new();
    let knot_state = Default::default();
    let persist = Default::default();
    let lid_openers = HashMap::new();
    let lid_opener_entities = HashMap::new();
    let lan_queues = Default::default();
    let lan_states = Default::default();
    let anims = Default::default();
    let raiding = Default::default();
    // Run SculkState's HashSet defaults in order so thread-local RandomState stays aligned.
    let sculk = SculkState::with_level().1;
    let creaking = Default::default();
    let spawn_scratch = Default::default();
    Box::new(Parked {
        server: Box::new(ServerLevel {
            streaming,
            save: ServerShared::new(save),
            tick_chunks,
            chunk_ticking,
            portal_states,
            others: ServerShared::new(others),
            hoppers,
            knot_state,
            lectern_pulses: Vec::new(),
            lid_openers,
            lid_opener_entities,
            lan_events: Vec::new(),
            lan_queues,
            anims,
            raiding,
            chunk_spawn_enemies: true,
            sculk,
            creaking,
            spawn_scratch,
            owner_scope: None,
        }),
        lv: Box::new(CommonLevel::new(
            world,
            entities,
            dim,
            end,
            block_ticks,
            Vec::new(),
            persist,
            border,
        )),
        lan_states,
    })
}

/// Where a scope began: the level in place then, by identity.
#[derive(Clone, Copy)]
pub(in crate::game) struct Origin {
    dim: Dim,
    of: OriginOf,
}

/// What the origin was when the scope began.
#[derive(Clone, Copy)]
enum OriginOf {
    /// An open level, found again only by this identity.
    Open(LevelId),
    /// The closed shell (`Levels.closed_shell`): only that same shell instance is a way back.
    Shell((LevelRegistryScope, u64, u64)),
    /// An installed level retired without becoming the shell: unavailable, never re-entered by label.
    Retired((LevelRegistryScope, u64, u64)),
}

impl Origin {
    fn gone_reason(self, here: Dim) -> String {
        let back = self.dim.id();
        let here = here.id();
        match self.of {
            OriginOf::Open(_) => {
                format!("{back} closed while a switch was away from it; the turn stays in {here}")
            }
            OriginOf::Shell(_) => format!(
                "the closed level {back} was cleared or reopened while a switch was away from it; the turn stays in {here}"
            ),
            OriginOf::Retired(_) => format!(
                "{back} was retired before the switch began and cannot be returned to; the turn stays in {here}"
            ),
        }
    }
}

/// Which return call a scope makes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::game) enum Return {
    /// Only when the turn is elsewhere (`if lp.dim != back { enter_level(back) }`).
    IfMoved,
    /// Also when the turn is back already, as an unconditional `enter_level(back)`: it retargets the hub and syncs its clocks.
    Always,
}

/// `f` ran, but the level the scope began in closed or was replaced meanwhile; the turn stays where `f` left it.
pub(in crate::game) struct LevelGone<R> {
    pub(in crate::game) back: Dim,
    pub(in crate::game) value: R,
}

/// What an entry leg of `enter_returning_to` decided: run the body in a returning scope, or plainly with no return.
pub(in crate::game) enum EntryLeg<T> {
    Scoped(T),
    Plain(T),
}

/// Why closing a parked level failed: `Open` leaves the level as it was, `Closed` only its save, `Busy` ran nothing.
#[derive(Debug)]
pub enum CloseFailure {
    Open(Box<dyn std::error::Error>),
    Closed(Box<dyn std::error::Error>),
    Busy,
}

impl std::fmt::Display for CloseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) | Self::Closed(error) => error.fmt(f),
            Self::Busy => f.write_str("an open transaction still references the level"),
        }
    }
}

impl From<Box<dyn std::error::Error>> for CloseFailure {
    fn from(error: Box<dyn std::error::Error>) -> Self {
        Self::Open(error)
    }
}

impl From<&str> for CloseFailure {
    fn from(error: &str) -> Self {
        Self::Open(error.into())
    }
}

/// How a scoped switch ended.
#[must_use]
pub(in crate::game) enum Switch<R> {
    /// The target was the level in place: `f` ran with no switch and no return, and the turn stays where `f` left it.
    Here(R),
    /// `f` ran in the target and the caller's level is back in place.
    Back(R),
    /// `f` ran; the caller's level is gone (see `LevelGone`).
    Gone(LevelGone<R>),
    /// `f` did not run: the level could not be entered (`enter_level`'s error), or there was none to enter.
    NotEntered(Option<Box<dyn std::error::Error>>),
}

impl<R> Switch<R> {
    /// What `f` returned, if it ran, whether or not the caller's level survived.
    pub(in crate::game) fn ran(self) -> Option<R> {
        match self {
            Switch::Here(value) | Switch::Back(value) | Switch::Gone(LevelGone { value, .. }) => {
                Some(value)
            }
            Switch::NotEntered(_) => None,
        }
    }
}

/// Puts the scope's origin back if the scope unwinds; disarmed on every normal exit.
struct SwitchBack<'s, 'g> {
    game: &'s mut crate::game::ServerGame<'g>,
    lp: &'s mut ServerTurn,
    origin: Origin,
    armed: bool,
}

impl<'s, 'g> SwitchBack<'s, 'g> {
    fn arm(
        game: &'s mut crate::game::ServerGame<'g>,
        lp: &'s mut ServerTurn,
        origin: Origin,
    ) -> Self {
        Self {
            game,
            lp,
            origin,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn run<R>(
        &mut self,
        ret: Return,
        f: impl FnOnce(&mut crate::game::ServerGame<'g>, &mut ServerTurn) -> R,
    ) -> std::result::Result<R, LevelGone<R>> {
        let value = f(&mut *self.game, &mut *self.lp);
        self.armed = false;
        if self.game.return_to(self.lp, self.origin, ret) {
            return Ok(value);
        }
        log::error!("{}", self.origin.gone_reason(self.lp.common.lv.dim()));
        Err(LevelGone {
            back: self.origin.dim,
            value,
        })
    }
}

impl Drop for SwitchBack<'_, '_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let (game, lp, origin) = (&mut *self.game, &mut *self.lp, self.origin);
        // A panic of the restore itself must not replace the payload already unwinding.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            game.return_to(lp, origin, Return::IfMoved)
        })) {
            Ok(true) => {}
            Ok(false) => log::error!(
                "while a switch unwound: {}",
                origin.gone_reason(lp.common.lv.dim())
            ),
            Err(second) => log::error!(
                "returning to {} panicked during an unwind: {}; the turn is in {}, possibly half-swapped",
                origin.dim.id(),
                crate::game::server_side::dedicated::panic_message(second.as_ref()),
                lp.common.lv.dim().id()
            ),
        }
    }
}

impl crate::game::ServerGame<'_> {
    /// A new level for `dim`, opened from the save (`MinecraftServer.createLevels`).
    pub fn open_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<Box<Parked>> {
        // A level a mod opened has the seed and generator it asked for.
        let (generate, seed) = match self.runtime_terrain(dim) {
            Some((generate, seed)) => (Some(generate), seed),
            None => (None, self.common.level.seed),
        };
        let biomes = self
            .common
            .world_biomes
            .as_ref()
            .unwrap_or_else(|| self.common.res.biomes());
        let overrides = match &self.server.world_tables.0 {
            Some(tables) => tables.biomes.overrides.clone(),
            None => {
                let base_conditions = self.common.worldgen_base_conditions()?;
                let mut enabled: Vec<_> = self.server.fns.0.enabled_packs_highest_first().collect();
                enabled.reverse();
                let conditions =
                    sunrise_gameplay_common::game::load_conditions::worldgen_load_conditions(
                        &base_conditions,
                        &self.common.options.resources,
                        &enabled,
                    )?;
                super::world_loading::worldgen_overrides_of(&self.server.fns.0.data, &conditions)?.0
            }
        };
        let (streaming, save, locator, generator_type) = super::world_loading::make_streaming(
            &self.common.res,
            &self.common.pack,
            &self.common.options,
            &self.server.settings,
            &self.server.world_root,
            dim,
            self.server.level_shapes.get(dim.id()),
            seed,
            &self.common.level,
            biomes.clone(),
            &overrides,
            generate,
            lp.lv.save.0.chunk_reports().clone(),
            lp.lv.save.0.save_failure_reporter().clone(),
        )?;
        self.server.session.0.register(&save);
        self.bind_chunk_disk_worker(&save, dim);
        self.install_save_codec_context(lp, &save);
        save.install_profession_snapshot(self.stations().professions.clone());
        if let Some(terrain) = &locator {
            terrain.set_mob_maps(self.mob_map_snapshot());
            terrain.set_biome_keys(&self.biome_key_snapshot());
        }
        let mut world =
            sunrise_gameplay_common::game::authoritative_world_for_mods(&self.common.res, seed);
        world.attachments = save.load_attachments();
        world.shape = self.server.level_shapes.get(dim.id());
        world
            .weather
            .copy_parameters_from(lp.common.lv.world.weather);
        if world.shape.can_have_weather(dim == Dim::End) && world.weather.raining {
            world.weather.rain_level.1 = 1.0;
            if world.weather.thundering {
                world.weather.thunder_level.1 = 1.0;
            }
        }
        world.generator_type = Some(generator_type);
        world.fast_lava = self.common.dimension_type_of(dim).fast_lava;
        world.infiniburn = Some(self.resolve_level_infiniburn(self.common.dimension_type_of(dim)));
        world.golem_heads = Some(self.resolve_golem_heads());
        let border = self.load_border(dim);
        Ok(box_parked(
            dim, world, streaming, locator, save, seed, border,
        ))
    }

    /// Every loaded server level in `MinecraftServer.levels` creation order.
    pub(in crate::game) fn loaded_level_order(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec<Dim> {
        self.level_creation_order(lp).into_owned()
    }

    #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_variables))]
    fn level_creation_order(&self, lp: &crate::game::server_side::ServerTurn) -> Cow<'_, [Dim]> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let levels = &self.server.levels.0;
            let shell_present = levels
                .closed_shell
                .is_some_and(|shell| shell == lp.common.lv.dim() || levels.is_parked(shell));
            if levels.order.len() != levels.parked_count() + 1 - usize::from(shell_present) {
                // Isolated Game fixtures can populate level storage without running createLevels.
                let mut dims = levels.order.clone();
                let mut unannounced: Vec<_> = std::iter::once(lp.common.lv.dim())
                    .chain(levels.parked_levels().map(|(dim, _)| dim))
                    .filter(|dim| levels.closed_shell != Some(*dim) && !dims.contains(dim))
                    .collect();
                unannounced.sort_by_key(|dim| dim_fallback_key(*dim));
                dims.extend(unannounced);
                return Cow::Owned(dims);
            }
        }
        Cow::Borrowed(&self.server.levels.0.order)
    }

    /// Open configured levels in registry order before restoring their saved tickets.
    pub fn open_configured_levels(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        configured: &[Dim],
    ) -> Result<()> {
        if self.common.options.execution_role.is_client() {
            return Ok(());
        }
        let starting_dim = lp.common.lv.dim();
        // World preparation can build the owner's starting level before the
        // Overworld. Keep it out of both the current and parked slots until
        // its registry turn, so earlier `level_load` listeners cannot see it.
        let mut starting_level = if starting_dim != Dim::Overworld {
            let mut overworld = self.open_level(lp, Dim::Overworld)?;
            self.replace_level(lp, Dim::Overworld, &mut overworld);
            self.server.levels.0.forget_held_slot();
            lp.lv.streaming.radius =
                sunrise_gameplay_common::game::streaming_radius::streaming_radius_for(
                    self.server.settings.render_distance,
                    None,
                );
            self.read_raids(lp);
            Some(overworld)
        } else {
            None
        };
        self.native_level_opened(lp, Dim::Overworld);
        self.initialize_overworld_spawn(lp)?;
        for dim in configured
            .iter()
            .copied()
            .filter(|&dim| dim != Dim::Overworld)
        {
            if dim == starting_dim
                && let Some(level) = starting_level.take()
            {
                self.server.levels.0.park(*level);
                self.enter_level(lp, dim)?;
            } else {
                let mut level = self.open_level(lp, dim)?;
                self.replace_level(lp, dim, &mut level);
                self.server.levels.0.park_left(*level, None);
                lp.lv.streaming.radius =
                    sunrise_gameplay_common::game::streaming_radius::streaming_radius_for(
                        self.server.settings.render_distance,
                        None,
                    );
                self.read_raids(lp);
            }
            self.native_level_opened(lp, dim);
        }
        self.enter_level(lp, starting_dim)?;
        Ok(())
    }

    pub(in crate::game) fn update_mob_spawning_flags(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        use sunrise_game_data::gamerules::vanilla::{SPAWN_MOBS, SPAWN_MONSTERS};

        let rules = &self.common.ui.rules;
        let spawn_enemies = rules.bool_at(SPAWN_MOBS) && rules.bool_at(SPAWN_MONSTERS);
        lp.lv.chunk_spawn_enemies = spawn_enemies;
        for (_, level) in self.server.levels.0.parked_levels_mut() {
            level.server.chunk_spawn_enemies = spawn_enemies;
        }
    }

    /// Restore saved tickets for all published levels and wait for their chunks before the first tick.
    pub fn prepare_levels(&mut self, lp: &mut crate::game::server_side::ServerTurn) -> Result<()> {
        if self.common.options.execution_role.is_client() {
            return Ok(());
        }
        let dims = self.loaded_level_order(lp);
        let origin = self.origin(lp);
        let walked = self.returning_to(lp, origin, Return::Always, |g, lp| -> Result<()> {
            for &dim in &dims {
                g.enter_level(lp, dim)?;
                Self::load_saved_level_tickets(
                    &lp.lv.save.0,
                    &mut lp.lv.streaming,
                    &mut lp.lv.chunk_ticking.tickets,
                );
                g.validate_mod_chunk_tickets(lp, dim);
            }
            g.server.startup_ticket_restore_pending = false;
            let deadline = Instant::now() + Duration::from_secs(600);
            for dim in dims {
                g.enter_level(lp, dim)?;
                g.wait_for_ticket_chunks(lp, deadline);
            }
            Ok(())
        });
        match walked {
            Ok(r) => r?,
            Err(LevelGone { value: Err(e), .. }) => return Err(e),
            Err(LevelGone {
                value: Ok(()),
                back,
            }) => {
                return Err(format!("could not return to {}: the level closed", back.id()).into());
            }
        }
        self.update_mob_spawning_flags(lp);
        Ok(())
    }

    /// `TicketStorage.activateAllDeactivatedTickets`: restore portal and
    /// command tickets, and stage mod tickets for their controllers to validate.
    fn load_saved_level_tickets(
        save: &SaveDir,
        streaming: &mut ChunkStreamer,
        tickets: &mut ChunkTickets,
    ) {
        tickets.restore_portal(save.load_portal_tickets());
        streaming.load_forced(
            save.load_forced_chunks(),
            save.load_mod_tickets(mod_api::__private::game::ticket_controller_slot_by_id),
        );
    }

    /// A level that opens after startup restores its saved command and portal
    /// tickets at once. Mod tickets still wait for validation after `level_load`.
    pub fn open_runtime_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<Box<Parked>> {
        let mut level = self.open_level(lp, dim)?;
        Self::load_saved_level_tickets(
            &level.server.save.0,
            &mut level.server.streaming,
            &mut level.server.chunk_ticking.tickets,
        );
        Ok(level)
    }

    /// Stream the level in place until each chunk its tickets make block
    /// ticking is a ticking chunk (lit, with its neighbours loaded).
    pub(in crate::game::server_side) fn wait_for_ticket_chunks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        deadline: Instant,
    ) {
        // Forced chunks are checked two chunks out (their ticket block ticks one).
        // A `PORTAL` ticket's chunks are streamed as an area of their own (the
        // network tick does it, which hasn't run yet), whose chunks out to its
        // radius can become ticking chunks: those are waited for.
        let portal = self.portal_ticket_areas(lp);
        for area in &portal {
            if !lp.lv.streaming.extra.contains(area) {
                lp.lv.streaming.extra.push(*area);
            }
        }
        loop {
            self.update_chunk_tickets(lp);
            let levels = lp.lv.chunk_ticking.tickets.levels();
            let streaming = &lp.lv.streaming;
            let ready = streaming
                .forced
                .iter()
                .map(|&c| (c, 2))
                .chain(portal.iter().copied())
                .all(|((cx, cz), reach)| {
                    (cz - reach..=cz + reach).all(|z| {
                        (cx - reach..=cx + reach).all(|x| {
                            !levels.loaded_ticking(x, z)
                                || super::ticking_chunk(&lp.common.lv.world, x, z)
                        })
                    })
                });
            if ready {
                return;
            }
            if Instant::now() >= deadline {
                log::warn!("Sunrise: the chunks of the saved tickets did not load");
                return;
            }
            self.server_update_world(lp);
            lp.lv.streaming.wait(Duration::from_millis(5));
        }
    }

    /// Exchange the level in place with `p`.
    fn swap_level(&mut self, lp: &mut crate::game::server_side::ServerTurn, p: &mut Parked) {
        // Caches registered while this level was in place must re-check once it is parked.
        lp.common
            .lv
            .world
            .capability_generations
            .invalidate_all_listeners();
        std::mem::swap(&mut lp.common.lv, &mut p.lv);
        // The carrier first-use gate belongs to the world, not the
        // level: a level swap keeps it.
        lp.common.lv.world.carrier_data_existed_at_open = p.lv.world.carrier_data_existed_at_open;
        self.share_spawn_conditions(lp);
        std::mem::swap(&mut lp.lv, &mut p.server);
        lp.lv.owner_scope = Some(self.server.levels.0.scope);
        self.server.levels.0.held_common_id = Some(lp.common.lv.instance_id());
    }

    /// Swap the level in place without publishing the one just left.
    fn replace_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Dim,
        p: &mut Parked,
    ) -> Dim {
        p.lv.world.game_time = lp.common.lv.world.game_time;
        // The level's day time follows its default clock, or the Overworld's when unset.
        p.lv.world.day_time = self.common.switch_clock_for_dim(&mut lp.common, target);
        p.lv.world.end_clock = lp.common.lv.world.end_clock;
        p.lv.world
            .weather
            .copy_parameters_from(lp.common.lv.world.weather);
        // The game rules and the difficulty are the server's, not a
        // level's: natural regeneration holds in every dimension.
        p.lv.world.health_rules = lp.common.lv.world.health_rules;
        // The sculk tables' watched blocks are built once per game.
        p.lv.world.watched = std::mem::take(&mut lp.common.lv.world.watched);
        debug_assert_eq!(p.lv.dim(), target);
        self.swap_level(lp, p);
        // The tracked entities go with their level: a level's moves, read before its tick
        // describes its entities again, would otherwise meet the last level's (a move
        // missed the boat under a player while anyone was in another dimension).
        if let Some(h) = self.server.lan.as_mut() {
            std::mem::swap(&mut h.states, &mut p.lan_states);
        }
        p.lv.dim()
    }

    /// Activate the target level and park the previous one while keeping shared clocks and weather parameters.
    pub fn enter_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Dim,
    ) -> Result<()> {
        // A client holds no levels.
        if self.common.options.execution_role.is_client() {
            return Ok(());
        }
        if target != lp.common.lv.dim() {
            let (mut p, opened) = match self.server.levels.0.take_parked(target) {
                Some(p) => (p, false),
                None => (*self.open_runtime_level(lp, target)?, true),
            };
            let now_held =
                (!opened || self.server.levels.0.has_empty_slot(target)).then_some(target);
            self.replace_level(lp, target, &mut p);
            self.server.levels.0.park_left(p, now_held);
            if opened {
                lp.lv.streaming.radius =
                    sunrise_gameplay_common::game::streaming_radius::streaming_radius_for(
                        self.server.settings.render_distance,
                        None,
                    );
                // ServerLevel's constructor reads the level's raids.
                self.read_raids(lp);
                self.native_level_opened(lp, target);
                self.validate_mod_chunk_tickets(lp, target);
            }
        }
        if let Some(h) = self.server.lan.as_mut() {
            h.hub.set_dimension(target.id());
        }
        self.sync_hub_clocks(lp);
        Ok(())
    }

    /// Follow the direct mount of a travelling player through complete source objects.
    /// A later player in the same travelling stack finds no source root: the first
    /// arrival already moved it, keeping every id that the guests' mounts name.
    pub(in crate::game::server_side) fn parked_vehicle_root(
        &self,
        from: Dim,
        mut id: u32,
    ) -> Option<u32> {
        let p = self.server.levels.0.parked(from)?;
        for _ in 0..=p.lv.entities.mobs.len() + p.lv.persist.off_level.len() + 1 {
            let mob =
                p.lv.entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == id)
                    .or_else(|| p.lv.persist.off_level.get(&id).and_then(OffLevel::as_mob))
                    .filter(|m| !m.removed);
            if let Some(parent) = mob.and_then(|m| m.extra.mount) {
                id = parent;
                continue;
            }
            let present = mob.is_some()
                || p.lv.entities.boats.iter().any(|b| b.core.id == id)
                || p.lv.entities.carts.iter().any(|c| c.core.id == id);
            let removed =
                p.lv.persist
                    .removals
                    .iter()
                    .chain(p.lv.persist.destroying_vehicles.iter())
                    .any(|target| {
                        matches!(
                            target, Target::Mob(n) | Target::Boat(n) | Target::Cart(n) if *n == id
                        )
                    });
            return (present && !removed).then_some(id);
        }
        None
    }

    /// Move the source tree's object memory and take its Mob descendants in
    /// canonical postorder. The caller owns the extracted root and admits it last.
    /// Transfer removal preserves lifetimes; residency is decided in the destination.
    pub(in crate::game::server_side) fn move_entity_memory(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        from: Dim,
        root: u32,
    ) -> Vec<Mob> {
        let Some(p) = self.server.levels.0.parked_mut(from) else {
            return Vec::new();
        };
        let mut edges: Vec<_> =
            p.lv.entities
                .mobs
                .iter()
                .chain(p.lv.persist.off_level.values().filter_map(OffLevel::as_mob))
                .filter(|mob| !mob.removed)
                .map(|mob| (mob.extra.mount, mob.extra.vehicle_order, mob.core.id))
                .collect();
        edges.sort_by_key(|&(_, order, id)| (order, id));
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (parent, _, id) in edges {
            if let Some(parent) = parent {
                children.entry(parent).or_default().push(id);
            }
        }
        let mut pending = vec![(root, false)];
        let mut seen = std::collections::HashSet::new();
        let mut ordered = Vec::new();
        while let Some((id, done)) = pending.pop() {
            if done {
                ordered.push(id);
            } else if seen.insert(id) {
                pending.push((id, true));
                if let Some(riders) = children.get(&id) {
                    pending.extend(riders.iter().rev().map(|&rider| (rider, false)));
                }
            }
        }
        use sunrise_sim::join_seq::{
            JoinSeq,
            residency::{IdentityDetails, Kind, table::MembershipRecord},
        };
        let mut moved = Vec::new();
        let mut transfers = Vec::new();
        for id in ordered {
            p.lv.persist.move_object_to(id, &mut lp.common.lv.persist);
            if id == root {
                continue;
            }
            if let Some(state) = p.server.portal_states.entities.remove(&id) {
                lp.lv.portal_states.entities.insert(id, state);
            }
            if let Some(mut mob) = p.extract_mob_passenger_for_transfer(id) {
                let record = std::num::NonZeroU32::new(id).map(|id| {
                    MembershipRecord::transferred(
                        exceptional_location(from.key(), Kind::Mob, mob.core.join),
                        id,
                        IdentityDetails {
                            known_uuid: lp.common.lv.persist.uuids.get(&id.get()).copied(),
                            subtype: mob_membership_subtype(&mob),
                        },
                        Some(exceptional_location(
                            lp.common.lv.dim().key(),
                            Kind::Mob,
                            JoinSeq::UNJOINED,
                        )),
                    )
                });
                transfers.push((
                    id,
                    ExceptionalMembership::publish(p.lv.persist.membership_journal(), record),
                ));
                mob.core.join = JoinSeq::UNJOINED;
                moved.push(mob);
            }
        }
        lp.common.lv.persist.passenger_transfers.extend(transfers);
        moved
    }

    /// An already-owned body changes level, never construction identity.
    /// `PersistentEntitySectionManager.addEntityUuid` decides its residency:
    /// a body whose UUID an earlier arrival took is retained off-level.
    pub(in crate::game::server_side) fn admit_transferred_object(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut object: OffLevel,
    ) {
        let id = match &mut object {
            OffLevel::Mob(mob) => {
                self.rebind_transferred_entity(lp, mob.core.id, mob);
                mob.core.id
            }
            OffLevel::Boat(boat) => {
                self.rebind_transferred_entity(lp, boat.core.id, boat);
                boat.core.id
            }
            OffLevel::Cart(cart) => {
                self.rebind_transferred_entity(lp, cart.core.id, cart);
                cart.core.id
            }
        };
        self.common.journal_arrival(&mut lp.common, id);
        let level = lp.common.lv.dim();
        self.common.entity_attachments.move_collider(id, level);
        if self.uuid_admission_refused(lp, lp.common.lv.persist.uuids.get(&id).copied()) {
            self.retain_refused_admission(lp, id, object);
            return;
        }
        match object {
            OffLevel::Mob(mob) => lp.common.lv.entities.mobs.push(mob),
            OffLevel::Boat(boat) => lp.common.lv.entities.boats.push(boat),
            OffLevel::Cart(cart) => lp.common.lv.entities.carts.push(cart),
        }
    }

    /// The level in place, by identity.
    pub(in crate::game) fn origin(&self, lp: &ServerTurn) -> Origin {
        let dim = lp.common.lv.dim();
        let of = match LevelId::loaded(lp, self, dim) {
            Some(id) => OriginOf::Open(id),
            None if self.server.levels.0.closed_shell == Some(dim) => {
                OriginOf::Shell(self.server.levels.0.shell_identity())
            }
            None => OriginOf::Retired(self.server.levels.0.retired_identity(dim)),
        };
        Origin { dim, of }
    }

    /// Put `origin` back in place; false when it closed, was replaced or retired (it is never reopened).
    fn return_to(&mut self, lp: &mut ServerTurn, origin: Origin, ret: Return) -> bool {
        let parked = match origin.of {
            OriginOf::Open(id) => match id.residence(lp, self) {
                Some(LevelResidence::Installed) => None,
                Some(LevelResidence::Parked(dim)) => Some(dim),
                None => return false,
            },
            // Began on the closed shell: only that same shell instance is a way back, never a replacement.
            OriginOf::Shell(expected) => {
                let levels = &self.server.levels.0;
                if levels.closed_shell != Some(origin.dim) || levels.shell_identity() != expected {
                    return false;
                }
                if lp.common.lv.dim() == origin.dim {
                    None
                } else if levels.is_parked(origin.dim) {
                    Some(origin.dim)
                } else {
                    return false;
                }
            }
            // No identity to find again: back only if still on the same retired instance with no reopen.
            OriginOf::Retired(expected) => {
                let levels = &self.server.levels.0;
                if lp.common.lv.dim() == origin.dim
                    && levels.closed_shell != Some(origin.dim)
                    && LevelId::loaded(lp, self, origin.dim).is_none()
                    && levels.retired_identity(origin.dim) == expected
                {
                    None
                } else {
                    return false;
                }
            }
        };
        match parked {
            // Verified, not assumed: a closure that switched the role to client turns `enter_level` into a no-op.
            Some(dim) => self.enter_level(lp, dim).is_ok() && lp.common.lv.dim() == dim,
            None => {
                if ret == Return::Always {
                    let _ = self.enter_level(lp, origin.dim);
                }
                true
            }
        }
    }

    /// Run `f` with `dim` in place, opening it if it is closed (commands, reads in another level), then return.
    pub(in crate::game) fn in_dim_opening<R>(
        &mut self,
        lp: &mut ServerTurn,
        dim: Dim,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> Switch<R> {
        if dim == lp.common.lv.dim() {
            return Switch::Here(f(self, lp));
        }
        if self.common.options.execution_role.is_client() {
            return Switch::NotEntered(None);
        }
        let origin = self.origin(lp);
        let mut guard = SwitchBack::arm(self, lp, origin);
        if let Err(error) = guard.game.enter_level(guard.lp, dim) {
            guard.disarm();
            return Switch::NotEntered(Some(error));
        }
        match guard.run(Return::IfMoved, f) {
            Ok(value) => Switch::Back(value),
            Err(gone) => Switch::Gone(gone),
        }
    }

    /// `in_dim_opening`, except that `f` runs in the caller's level when `dim` cannot be entered.
    pub(in crate::game) fn in_dim_or_here<R>(
        &mut self,
        lp: &mut ServerTurn,
        dim: Dim,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> R {
        if dim == lp.common.lv.dim() || self.common.options.execution_role.is_client() {
            return f(self, lp);
        }
        let origin = self.origin(lp);
        let mut guard = SwitchBack::arm(self, lp, origin);
        if let Err(error) = guard.game.enter_level(guard.lp, dim) {
            guard.disarm();
            log::error!("could not open {}: {error}", dim.id());
            return f(&mut *guard.game, &mut *guard.lp);
        }
        match guard.run(Return::IfMoved, f) {
            Ok(value) | Err(LevelGone { value, .. }) => value,
        }
    }

    /// Run `f` in the open level `id` names, never opening one (effect replay, entity holders), then return.
    pub(in crate::game) fn in_level<R>(
        &mut self,
        lp: &mut ServerTurn,
        id: LevelId,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> Switch<R> {
        // Identity first, on every role: a stale id, a new incarnation or registry scope, or the closed shell never runs `f`.
        if id.dim == lp.common.lv.dim() {
            return match id.residence(lp, self) {
                Some(LevelResidence::Installed) => Switch::Here(f(self, lp)),
                _ => Switch::NotEntered(None),
            };
        }
        // A client holds no other levels: refuse before any parked lookup.
        if self.common.options.execution_role.is_client() {
            return Switch::NotEntered(None);
        }
        let dim = match id.residence(lp, self) {
            Some(LevelResidence::Parked(dim)) => dim,
            Some(LevelResidence::Installed) | None => return Switch::NotEntered(None),
        };
        let origin = self.origin(lp);
        let mut guard = SwitchBack::arm(self, lp, origin);
        if let Err(error) = guard.game.enter_level(guard.lp, dim) {
            guard.disarm();
            return Switch::NotEntered(Some(error));
        }
        match guard.run(Return::IfMoved, f) {
            Ok(value) => Switch::Back(value),
            Err(gone) => Switch::Gone(gone),
        }
    }

    /// Run `f`, which may move the turn between levels, and return to the caller's level afterwards, on unwind too.
    pub(in crate::game) fn returning<R>(
        &mut self,
        lp: &mut ServerTurn,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> std::result::Result<R, LevelGone<R>> {
        let origin = self.origin(lp);
        self.returning_to(lp, origin, Return::IfMoved, f)
    }

    /// `returning`, for a scope that began at `origin` and returns as `ret` says.
    pub(in crate::game) fn returning_to<R>(
        &mut self,
        lp: &mut ServerTurn,
        origin: Origin,
        ret: Return,
        f: impl FnOnce(&mut Self, &mut ServerTurn) -> R,
    ) -> std::result::Result<R, LevelGone<R>> {
        SwitchBack::arm(self, lp, origin).run(ret, f)
    }

    /// `returning_to`, armed before the entry leg `enter`; its `Err` leaves with no return call.
    pub(in crate::game) fn enter_returning_to<T, E, R>(
        &mut self,
        lp: &mut ServerTurn,
        origin: Origin,
        ret: Return,
        enter: impl FnOnce(&mut Self, &mut ServerTurn) -> std::result::Result<EntryLeg<T>, E>,
        f: impl FnOnce(&mut Self, &mut ServerTurn, T) -> R,
    ) -> std::result::Result<std::result::Result<R, LevelGone<R>>, E> {
        let mut guard = SwitchBack::arm(self, lp, origin);
        match enter(&mut *guard.game, &mut *guard.lp) {
            Err(error) => {
                // Every entry leg fails before its swap (`enter_level` errs only in `open_runtime_level`).
                debug_assert_eq!(
                    guard.lp.common.lv.dim(),
                    origin.dim,
                    "a failed entry leg moved the turn"
                );
                guard.disarm();
                Err(error)
            }
            Ok(EntryLeg::Plain(t)) => {
                guard.disarm();
                Ok(Ok(f(&mut *guard.game, &mut *guard.lp, t)))
            }
            Ok(EntryLeg::Scoped(t)) => Ok(guard.run(ret, |g, lp| f(g, lp, t))),
        }
    }

    pub fn tick_server(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        paused: bool,
    ) -> Result<()> {
        let rng_tick = crate::rng_count::begin_tick();
        let holding = sunrise_sim::lan::Holding::start();
        let result = self.with_residency_tick(lp, |game, lp| game.tick_server_body(lp, paused));
        if self.server.lan.is_some() {
            sunrise_level::spans::time("lan_handoff", || drop(holding));
        } else {
            drop(holding);
        }
        if result.is_ok() {
            rng_tick.publish();
        }
        result
    }

    fn tick_server_body(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        paused: bool,
    ) -> Result<()> {
        #[cfg(feature = "net-trace")]
        if let Some(host) = self.server.lan.as_ref() {
            host.hub
                .lan
                .shared
                .set_capture_tick(lp.common.lv.world.game_time);
        }
        // A panic something caught left a game that carried on: its record ends with the tick.
        self.server.interrupted_turns.clear();
        // `tickRateManager.tick()` once per server tick, before any level
        // (each `ServerLevel.tick` only reads `runsNormally`), and the native
        // `ServerTickStart` before that level work (NeoForge's
        // `ServerTickEvent.Pre`). A paused pass and a held server tick nothing.
        let running = if !paused && !self.server.hold_server {
            self.common.clock.check_sprint_completion();
            if let Some(report) = self.common.clock.take_sprint_report() {
                // ServerTickRateManager.finishTickSprint: the server's sendSuccess.
                self.server.console_broadcast = Some(true);
                self.sprint_report(lp, &report);
                self.server.console_broadcast = None;
                self.send_admin_feedback();
                self.server.admin_feedback.clear();
                // Then onTickRateChanged, its mods outside the server's broadcast.
                self.on_tick_rate_changed(lp);
            }
            Some(self.common.clock.tick_world_runs())
        } else {
            None
        };
        let server = self.server.serving.is_some() || self.common.options.dedicated.is_some();
        if server {
            self.run_requested_saves(lp);
        }
        // A config edited while the server is paused (empty) still reloads.
        // The parts outside every level get spans of their own, so that a slow
        // tick's line and `sunrise-report` say when a mod's tick hook took it.
        if server {
            let _span = sunrise_level::spans::guard("mod_configs_poll");
            self.native_configs_poll(lp);
        }
        if let Some(running) = running
            && server
        {
            let _span = sunrise_level::spans::guard("mods_server_tick_start");
            self.native_lifecycle_server_tick_start(lp, running);
        }
        if running == Some(true) {
            span("tick_functions", || self.tick_functions(lp));
        }
        let observe_level = running.is_some()
            && (self.server.serving.is_some() || self.common.options.dedicated.is_some());
        let dimensions = self.level_creation_order(lp).to_vec();
        let mut order = std::mem::take(&mut self.server.levels.0.tick_order);
        self.select_tick_levels(lp, &mut order);
        let n = order.len();
        let mut result = Ok(());
        for phase in server_tick_phases(&dimensions, &order) {
            if let ServerTickPhase::IdleLevel(dim) = phase {
                if let Some(runs) = running {
                    self.count_fight_empty_time(lp, dim, runs);
                }
                if running == Some(true) {
                    self.tick_level_environment(lp, dim);
                    // ServerLevel.tick: the fight still ticks while `emptyTime < 300`.
                    self.tick_idle_fight(lp, dim);
                }
                continue;
            }
            let ServerTickPhase::Level(k, dim) = phase else {
                if running.is_some() && self.server.lan.is_some() {
                    result = sunrise_level::spans::time("lan_guest_connections", || {
                        crate::rng_count::in_consumer(
                            crate::rng_count::Consumer::LanGuestConnections,
                            || self.tick_guest_connections(lp, true),
                        )
                    });
                    if result.is_ok()
                        && let Some(host) = self.server.lan.as_mut()
                    {
                        sunrise_level::spans::time("lan_end_tick", || host.hub.end_tick());
                    }
                }
                break;
            };
            // Each level's share of the tick (the first one also reads the network and runs the
            // tick's shared parts): `sunrise-report`'s `level_*` spans.
            sunrise_threads::work::set_dim(match dim {
                Dim::Overworld => 1,
                Dim::Nether => 2,
                Dim::End => 3,
                Dim::Extra(_) => 0,
            });
            let _level_span = sunrise_level::spans::guard(match dim {
                Dim::Overworld => "level_overworld",
                Dim::Nether => "level_the_nether",
                Dim::End => "level_the_end",
                Dim::Extra(_) => "level_extra",
            });
            if let Err(e) = self.enter_level(lp, dim) {
                result = Err(e);
                break;
            }
            if let Some(runs) = running {
                self.count_fight_empty_time(lp, dim, runs);
            }
            self.server.level_pass = Pass {
                first: k == 0,
                last: k + 1 == n,
                running,
                packets_drained: false,
            };
            if observe_level && let Some(level) = self.level(lp, dim.id()) {
                self.native_level_tick_pre(lp, level);
            }
            // ServerChunkCache.tick's purge, before the update that may unload the columns.
            if running == Some(true) {
                lp.lv.streaming.purge_unknown_tickets();
            }
            sunrise_level::spans::time("dedicated_streaming", || {
                self.update_dedicated_streaming(lp);
            });
            self.tick_spawn_tickets(lp, running == Some(true), true);
            sunrise_level::spans::time("update_world", || self.server_update_world(lp));
            // The end of ServerChunkCache.tick, after its unloads: `clearCache`. A paused or held
            // server ticks no level.
            if running.is_some() {
                lp.lv.streaming.clear_full_lookups();
            }
            let tick_span = sunrise_level::spans::guard("level_tick");
            // This level's moving colliders, solid to its movers for this tick only.
            let colliders = self.placed_moving_colliders(lp);
            let parts = self.common.collision_parts(&lp.common);
            let history = self
                .collider_history(lp, &colliders)
                .map(sunrise_world::moving_colliders::HistoryScope::enter);
            result = {
                let _scope = sunrise_world::moving_colliders::Scope::enter_level(
                    self.collider_level(lp),
                    colliders.clone(),
                );
                sunrise_sim::block_contact::in_level(
                    self.common.tick,
                    (self.server.serving.is_some() || self.common.options.dedicated.is_some())
                        .then_some(dim.id()),
                    || {
                        if paused {
                            self.tick_lan(lp, true);
                            Ok(())
                        } else if k == 0 {
                            self.tick_server_first(lp, running.unwrap_or(false))
                        } else {
                            let running = running.unwrap_or_else(|| self.common.clock.world_runs());
                            if running {
                                self.tick_level_environment(lp, dim);
                            }
                            // ClientLevel.tick: the sky flash fades in a frozen level too.
                            self.tick_weather_effects();
                            self.tick_world(lp, running)
                        }
                    },
                )
            };
            drop(history);
            // Then the bodies standing on a collider that moved are carried with it.
            if result.is_ok() && !paused {
                sunrise_sim::block_contact::in_level(
                    self.common.tick,
                    (self.server.serving.is_some() || self.common.options.dedicated.is_some())
                        .then_some(dim.id()),
                    || self.carry_pass(lp, &colliders),
                );
            }
            drop(parts);
            drop(tick_span);
            self.drain_entity_inside(lp);
            if result.is_err() {
                break;
            }
            if observe_level && let Some(level) = self.level(lp, dim.id()) {
                self.native_level_tick_post(lp, level);
            }
            #[cfg(feature = "state-digest")]
            self.state_digest_tick(lp, dim, running);
            sunrise_level::spans::time("server_debug", || self.publish_server_debug(lp, dim));
            // An entity that crossed into a level that already ticked this
            // server tick is in it when the tick ends (`addDuringTeleport`).
            if running == Some(true) {
                let _span = sunrise_level::spans::guard("late_portal_arrivals");
                let moved = self.land_arrivals_in_earlier_levels(lp, &order[..k]);
                if moved && k + 1 < n {
                    result = self.enter_level(lp, dim);
                    if result.is_err() {
                        break;
                    }
                }
            }
        }
        // Vanilla ticks the chunk source of every level, ticked here or not: the levels left
        // parked purge their tickets and forget their recent lookups too.
        if running.is_some() {
            self.server
                .levels
                .0
                .tick_parked_chunk_caches(running == Some(true), |dim| !order.contains(&dim));
        }
        // Levels held only by loading tickets: stream them without running the world tick.
        if result.is_ok() {
            result = self.run_view_passes(lp, &order, running == Some(true));
        }
        if result.is_ok() {
            self.update_parked_light(lp, &order);
        }
        if let Some(&first) = order.first()
            && lp.common.lv.dim() != first
        {
            let _ = self.enter_level(lp, first);
        }
        self.server.levels.0.tick_order = order;
        self.server.level_pass = Pass::default();
        if result.is_err() {
            self.common.native_lifecycle.cancel_server_tick();
        }
        result?;
        // The levels mods asked to open or close: now that no level is in the middle of a tick.
        self.apply_runtime_levels(lp);
        let evicted = if should_run_idle_maintenance(paused) {
            let _span = sunrise_level::spans::guard("evict_idle_levels");
            self.evict_idle_levels(lp)
        } else {
            Ok(())
        };
        if let Err(error) = evicted {
            self.common.native_lifecycle.cancel_server_tick();
            return Err(error);
        }
        // `ServerTickEnd`: an errored tick or an idle eviction failure (at
        // the `?` above) never reaches this site.
        {
            let _span = sunrise_level::spans::guard("mods_server_tick_end");
            self.native_lifecycle_server_tick_end(lp, paused);
        }
        Ok(())
    }

    /// `tick_server` as a server thread runs it, timed whenever spans are on.
    pub(in crate::game::server_side) fn tick_server_timed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        paused: bool,
    ) -> Result<()> {
        self.tick_server_spans(lp, paused, |_| {}).map(|_| ())
    }

    /// Return the time in `tick_server` itself, and hand its detailed timing to `record`
    /// while spans are on. The recording and thread-work bookkeeping are outside that time.
    pub fn tick_server_spans(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        paused: bool,
        record: impl FnOnce(TickTiming),
    ) -> Result<Duration> {
        let started = Instant::now();
        sunrise_threads::work::tick_start();
        let result = self.tick_server_recorded(lp, paused, record);
        sunrise_threads::work::tick_end(started.elapsed().as_nanos() as u64);
        result
    }

    fn tick_server_recorded(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        paused: bool,
        record: impl FnOnce(TickTiming),
    ) -> Result<Duration> {
        if self.common.options.spikes.is_none() && !sunrise_level::spans::recording_here() {
            let started = Instant::now();
            self.tick_server(lp, paused)?;
            return Ok(started.elapsed());
        }
        // Discard between-tick work (such as the chunk pump) before timing this tick.
        sunrise_level::spans::take_raw();
        let cpu = sunrise_level::spans::thread_cpu();
        let started = Instant::now();
        let result = self.tick_server(lp, paused);
        let method = started.elapsed();
        let wall = method.as_secs_f32() * 1000.0;
        let cpu = sunrise_level::spans::thread_cpu()
            .zip(cpu)
            .map(|(end, start)| end.saturating_sub(start).as_secs_f32() * 1000.0);
        // Taken every tick: nothing else takes this thread's spans.
        let raw = sunrise_level::spans::take_raw();
        // The spans go to the slow ring; whose packets or events took the tick stays in the owner's log.
        let notes = sunrise_level::spans::take_notes();
        if let Some(threshold) = self.common.options.spikes
            && wall > threshold
            && !notes.is_empty()
        {
            log::info!(
                "Sunrise: {wall:.1} ms tick was busy with: {}",
                slowest_steps(&notes)
            );
        }
        record(TickTiming {
            wall_ms: wall,
            cpu_ms: cpu,
            raw,
        });
        result.map(|()| method)
    }

    /// The end of `MinecraftServer.runServer`'s loop for a server thread:
    /// the next tick starts one tick length after this one, or straight away
    /// while the sprint runs (`checkShouldSprintThisTick`). A server more
    /// than two seconds behind skips the ticks it missed: that returns how far
    /// behind it was, for the overload warning, and how long the thread blocked on
    /// workers or slept (`MinecraftServer.waitForTasks`'s idle time).
    pub(in crate::game::server_side) fn wait_for_next_server_tick(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        next: &mut Instant,
        paused: bool,
    ) -> (Option<Duration>, Duration) {
        let now = Instant::now();
        let mut idle = Duration::ZERO;
        if !paused && self.common.clock.sprinting() {
            *next = now;
            return (None, idle);
        }
        *next += self.common.clock.tick_duration();
        if *next > now {
            // The chunks loading (the players', force-loaded ones, a
            // `/pregen` task) keep the workers fed until the next tick.
            idle = self.pump_chunks(lp, *next, paused);
            // Integrated servers also service window `OwnerRequest`s while idle
            // between ticks (`MinecraftServer.waitUntilNextTick`), so synchronous
            // queries (`StatusExtras`, publish/unpublish, control ops) do not
            // stall the client frame for up to a full 50 ms server tick.
            loop {
                let now = Instant::now();
                if now >= *next {
                    break;
                }
                let remaining = *next - now;
                let received = match &self.server.serving {
                    Some(serving) => {
                        if serving
                            .flags
                            .stop
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            break;
                        }
                        serving.tasks.recv_timeout(remaining)
                    }
                    None => {
                        std::thread::sleep(remaining);
                        idle += now.elapsed();
                        break;
                    }
                };
                match received {
                    Ok(request) => {
                        idle += now.elapsed();
                        self.serve_owner_request(lp, request);
                        self.apply_publish(lp);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        idle += now.elapsed();
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        let now2 = Instant::now();
                        if *next > now2 {
                            std::thread::sleep(*next - now2);
                        }
                        idle += now.elapsed();
                        break;
                    }
                }
            }
        } else if now - *next > Duration::from_secs(2) {
            let behind = now - *next;
            *next = now;
            return (Some(behind), idle);
        }
        (None, idle)
    }

    /// The levels this server tick runs, in `MinecraftServer.levels` order
    /// (the Overworld, the Nether, the End): every level with a player in
    /// it, forced chunks or a `/pregen` task, or the Overworld while idle.
    fn select_tick_levels(&self, lp: &crate::game::server_side::ServerTurn, dims: &mut Vec<Dim>) {
        dims.clear();
        let order = self.level_creation_order(lp);
        dims.extend(
            order
                .iter()
                .copied()
                .filter(|&dim| self.should_tick_level(lp, dim)),
        );
        if dims.is_empty() {
            dims.push(Dim::Overworld);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn levels_to_tick(&self, lp: &crate::game::server_side::ServerTurn) -> Vec<Dim> {
        let mut dims = Vec::new();
        self.select_tick_levels(lp, &mut dims);
        dims
    }

    fn should_tick_level(&self, lp: &crate::game::server_side::ServerTurn, dim: Dim) -> bool {
        // `/forceload`ed chunks, or a native mod's tickets.
        let streaming = if dim == lp.common.lv.dim() {
            Some(&lp.lv.streaming)
        } else {
            self.server
                .levels
                .0
                .parked(dim)
                .map(|p| &p.server.streaming)
        };
        streaming.is_some_and(|s| !s.forced.is_empty())
            || self.server.lan.as_ref().is_some_and(|h| {
                h.hub.guests.iter().any(|g| {
                    g.dimension == dim.id() && g.participates_in_player_simulation()
                })
            })
            // A viewer count not yet told to 0 (`tick_mod_container_viewers`).
            || self.server.mod_container_viewers.keys().any(|(k, _)| *k == dim.id())
            || self.player_bed_levels().any(|b| b == dim)
            || self.server.game_tests.0.has_tests_in(dim)
            || self.pregen_level() == Some(dim)
            // An arrival or its portal ticket keeps the destination level active.
            || self.has_portal_arrivals(dim)
            || self.server.server_trips.iter().any(|trip| trip.spawn_destination_areas(dim).next().is_some())
            || !self.portal_tickets_in(lp, dim).is_empty()
            // A viewed `Ticking` area (#3716), for its chunks only.
            || self.viewed_level(dim) == Some(true)
    }

    /// A loading-only ticket needs chunk work, not an active simulation.
    pub(in crate::game::server_side) fn has_spawn_tickets(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> bool {
        if self.server.lan.as_ref().is_some_and(|host| {
            host.hub
                .lan
                .configuration_tasks
                .loading_spawns(dim.id())
                .next()
                .is_some()
        }) {
            return true;
        }
        if dim == lp.common.lv.dim() {
            lp.lv.chunk_ticking.tickets.spawn_areas().next().is_some()
        } else {
            self.server.levels.0.parked(dim).is_some_and(|p| {
                p.server
                    .chunk_ticking
                    .tickets
                    .spawn_areas()
                    .next()
                    .is_some()
            })
        }
    }

    /// The portal tickets of `dim`'s level (`placePortalTicket`, or saved).
    pub(in crate::game) fn portal_tickets_in<'a>(
        &'a self,
        lp: &'a crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> &'a [PortalTicket] {
        if dim == lp.common.lv.dim() {
            lp.lv.chunk_ticking.tickets.portal_tickets()
        } else {
            self.server
                .levels
                .0
                .parked(dim)
                .map_or(&[], |p| p.server.chunk_ticking.tickets.portal_tickets())
        }
    }

    /// The areas the level in place's portal tickets keep streamed: around each
    /// exit its block-ticking chunks and their neighbours, the ring vanilla
    /// keeps `FULL` (level 33), so the outer block-ticking ring is a ticking
    /// chunk too; and at least the chunks its expiry waits for
    /// (`portal_ticket_can_expire`).
    pub(in crate::game::server_side) fn portal_ticket_areas(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec<((i32, i32), i32)> {
        let block_ticking = i32::from(sunrise_sim::ticket_levels::BLOCK_TICKING);
        lp.lv
            .chunk_ticking
            .tickets
            .portal_tickets()
            .iter()
            .map(|t| (t.chunk, (block_ticking - t.level).max(1)))
            .collect()
    }

    /// Advance light jobs queued on parked levels that neither ticked nor ran a view pass
    /// this server tick, without switching `self.dim` or running chunk generation/unloads.
    pub fn update_parked_light(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        ticked: &[Dim],
    ) {
        let viewed_active = self
            .server
            .lan
            .as_ref()
            .is_some_and(|h| h.hub.viewed.active());
        let pending: Vec<Dim> = self
            .server
            .levels
            .0
            .parked_levels()
            .filter_map(|(dim, parked)| {
                (!ticked.contains(&dim)
                    && !(viewed_active && self.needs_view_pass(dim))
                    && !parked.server.streaming.paused
                    && parked.server.streaming.has_pending_light(&parked.lv.world))
                .then_some(dim)
            })
            .collect();
        for dim in pending {
            self.ask_edited_light_emission(lp, dim);
            if let Some(parked) = self.server.levels.0.parked_mut(dim) {
                parked.server.streaming.update_light(&mut parked.lv.world);
            }
        }
    }

    /// Whether saving is currently disabled (`/save-off`, `ServerLevel.noSave`).
    fn saving_disabled(&self) -> bool {
        self.server
            .server_lists
            .0
            .as_ref()
            .is_some_and(|lists| !lists.lock().unwrap().autosave)
    }

    pub fn evict_idle_levels(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Result<()> {
        // Runtime level opens/closes are applied outside this pass. Read each parked level
        // in creation order, after previous unload listeners have had a chance to activate it.
        for index in 0..self.server.levels.0.order.len() {
            if self.saving_disabled() {
                break;
            }
            let dim = self.server.levels.0.order[index];
            if dim == Dim::Overworld
                || !self.server.levels.0.parked(dim).is_some_and(|p| {
                    (!p.lv.world.chunks.is_empty() || !p.lv.persist.uuids.is_empty())
                        && !p.server.streaming.has_unknown_tickets()
                })
                || self.should_tick_level(lp, dim)
                || self.needs_view_pass(dim)
                || self.has_spawn_tickets(lp, dim)
                || self.has_async_chunk_requests(dim)
                || self.vehicle_waits_in(dim)
            {
                continue;
            }
            self.evict_idle_level_chunks(lp, dim)?;
        }
        Ok(())
    }

    pub fn evict_idle_level_chunks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        if self.saving_disabled() {
            return Ok(());
        }
        let origin = self.origin(lp);
        let evicted = self.enter_returning_to(
            lp,
            origin,
            Return::Always,
            |g, lp| g.enter_level(lp, dim).map(|()| EntryLeg::Scoped(())),
            |g, lp, ()| {
                let prev_radius = lp.lv.streaming.radius;
                let prev_paused = lp.lv.streaming.paused;
                let prev_extra = std::mem::take(&mut lp.lv.streaming.extra);
                lp.lv.streaming.radius = -1;
                lp.lv.streaming.paused = false;
                lp.lv.streaming.force_unload_sweep();
                let evicted = g.server_update_world_with_eviction(lp, true);
                g.rebuild_chunk_tickets(lp, false);
                lp.lv.streaming.radius = prev_radius;
                lp.lv.streaming.paused = prev_paused;
                lp.lv.streaming.extra = prev_extra;
                evicted
            },
        )?;
        match evicted {
            Ok(r) => r,
            Err(LevelGone { back, .. }) => {
                Err(format!("could not return to {}: the level closed", back.id()).into())
            }
        }
    }

    /// Save and retire an explicitly unloaded runtime level, publishing its chunk and level unloads.
    pub fn close_parked_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> std::result::Result<(), CloseFailure> {
        self.close_parked_level_then(lp, dim, |_| {})
    }

    /// As `close_parked_level`; `then` runs once the close is committed and its save retired, even if a destructor panicked.
    pub(in crate::game) fn close_parked_level_then(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
        then: impl FnOnce(&mut Self),
    ) -> std::result::Result<(), CloseFailure> {
        debug_assert!(
            !dim.is_builtin(),
            "built-in levels stay open until server shutdown"
        );
        debug_assert!(
            dim != lp.common.lv.dim() && self.server.levels.0.is_parked(dim),
            "close_parked_level closes a parked level"
        );
        let instance = self
            .server
            .levels
            .0
            .level_instance(&lp.common.lv, dim)
            .ok_or("the level is not open")?;
        if !self.common.transactions.releases(instance) {
            return Err(CloseFailure::Busy);
        }
        let depth = self.common.transactions.len();
        let origin = self.origin(lp);
        let closed = self.enter_returning_to(
            lp,
            origin,
            Return::Always,
            |g, lp| g.enter_level(lp, dim).map(|()| EntryLeg::Scoped(())),
            |g, lp, ()| -> Result<()> {
                // Vanilla saves the level's chunks before their unload hooks.
                g.native_chunks_loaded(lp);
                g.abort_abandoned_transactions(lp, depth);
                for key in lp
                    .lv
                    .streaming
                    .columns_with_outstanding_light(&lp.common.lv.world)
                {
                    if let Some(chunk) = lp.common.lv.world.chunks.get_mut(&key) {
                        Arc::make_mut(chunk).lit = false;
                        lp.common.lv.world.dirty_light.insert(key);
                    }
                }
                // Not saved: the level stays parked.
                g.save_level(lp, true)?;
                let chunks: Vec<_> = lp.common.lv.world.chunks.values().cloned().collect();
                g.native_chunks_unloaded(lp, &chunks);
                // Save and unload listeners can leave frames open; undo them before dropping the level.
                g.abort_abandoned_transactions(lp, depth);
                // Its entities' attachments are saved with them; they leave memory too.
                for id in lp.common.lv.persist.uuids.keys() {
                    g.common.entity_attachments.remove(id);
                    g.common.entity_attachments.remove_collider(*id);
                }
                Ok(())
            },
        )?;
        match closed {
            Ok(Ok(())) => {
                self.native_level_closed(lp, dim);
                debug_assert!(self.common.transactions.releases(instance));
                let save = self.server.levels.0.parked_save_dir(dim).cloned();
                let removed = self.server.levels.0.close_slot(dim);
                // The streamer's drop drains in-flight saves first; a panicking destructor must not skip the retire.
                let unwound =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(removed))).err();
                // The close is committed: the save closes for good, whatever it reports.
                let retired = save.map(|save| self.server.session.0.retire_save(&save));
                then(self);
                if let Some(payload) = unwound {
                    std::panic::resume_unwind(payload);
                }
                match retired {
                    Some(Err(why)) => Err(CloseFailure::Closed(why)),
                    _ => Ok(()),
                }
            }
            Ok(Err(save)) => Err(CloseFailure::Open(save)),
            Err(LevelGone { back, .. }) => Err(CloseFailure::Open(
                format!("could not return to {}: the level closed", back.id()).into(),
            )),
        }
    }

    /// The mods hear `dim`'s level open (`LevelEvent.Load`), on a server.
    pub fn native_level_opened(&mut self, lp: &mut crate::game::server_side::ServerTurn, dim: Dim) {
        if self.common.is_logical_server() {
            self.open_level_fight(lp, dim);
        }
        if self.server.levels.0.closed_shell == Some(dim) {
            self.server.levels.0.closed_shell = None;
        }
        if !self.common.is_logical_server() || self.server.levels.0.order.contains(&dim) {
            return;
        }
        let in_place = dim == lp.common.lv.dim();
        if !in_place && self.server.levels.0.parked_mut(dim).is_none() {
            log::error!("{} opened with no level to open", dim.id());
            return;
        }
        let journal = self.common.resident_entities.table.borrow().producer();
        if in_place {
            self.bind_resident_owners(lp, &journal, dim.key(), true);
            lp.common
                .lv
                .persist
                .bind_exceptional_membership(&journal, dim.key());
        } else if let Some(parked) = self.server.levels.0.parked_mut(dim) {
            parked.bind_resident_owners(&journal, dim.key(), true);
            parked
                .lv
                .persist
                .bind_exceptional_membership(&journal, dim.key());
        }
        if let Some(level) = self.level(lp, dim.id()) {
            let target = if in_place {
                Some(&mut *lp.common.lv)
            } else {
                self.server.levels.0.parked_mut(dim).map(|p| &mut *p.lv)
            };
            if let Some(target) = target {
                crate::game::attachment_index::bind_level_attachments(
                    &mut self.common.attachment_indexes,
                    target,
                    level,
                );
            }
        }
        let levels = &mut self.server.levels.0;
        levels.announce(dim);
        levels.open_incarnation(dim);
        self.init_custom_spawners(lp, dim);
        self.native_level_load(lp, dim.id());
    }

    /// The mods hear `dim`'s level close (`LevelEvent.Unload`), once for
    /// each open they heard.
    pub fn native_level_closed(&mut self, lp: &mut crate::game::server_side::ServerTurn, dim: Dim) {
        self.remove_level_fake_players(dim.id());
        if let Some(index) = self
            .server
            .levels
            .0
            .order
            .iter()
            .position(|&level| level == dim)
        {
            self.native_level_unload(lp, dim.id());
            self.server.levels.0.retire_at(index);
        }
        self.server.levels.0.close_incarnation(dim);
        if dim == lp.common.lv.dim() {
            lp.common.lv.world.water_tickets.clear();
        } else if let Some(world) = self.server.levels.0.parked_world_mut_of(dim.id()) {
            world.water_tickets.clear();
        }
        self.common.creatures.custom_spawners.remove(&dim);
        self.common.attachment_indexes.remove(&dim);
        self.common.passages.retire_level(dim.key());
        self.clear_async_chunk_requests_for_dim(lp, dim);
        self.close_saved_chunk_readers_for_dim(dim);
        self.close_detached_generators_for_dim(dim);
    }

    /// Every level still open closes with the server, however it ends
    /// (`MinecraftServer.stopServer`'s `level.close()` loop), in vanilla's
    /// order of its levels: the Overworld, the Nether, the End.
    pub fn close_loaded_levels_for_stop(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let dims = self.loaded_level_order(lp);
        for dim in dims {
            // Already closed this stop, wherever the shell now sits.
            let Some(instance) = self.server.levels.0.level_instance(&lp.common.lv, dim) else {
                continue;
            };
            if !self.common.transactions.releases(instance) {
                log::error!(
                    "Exception closing the level {}: {}",
                    dim.id(),
                    CloseFailure::Busy
                );
                continue;
            }
            if dim == lp.common.lv.dim() {
                match lp.lv.save.0.flush() {
                    Ok(()) => {
                        lp.lv.streaming.abort_generation();
                        self.native_level_closed(lp, dim);
                        debug_assert!(self.common.transactions.releases(instance));
                        self.server.levels.0.mark_closed_shell(dim);
                    }
                    Err(error) => {
                        log::error!("Exception closing the level {}: {error}", dim.id());
                    }
                }
            } else if let Some(parked) = self.server.levels.0.parked_mut(dim) {
                match parked.server.save.0.flush() {
                    Ok(()) => {
                        parked.server.streaming.abort_generation();
                        self.native_level_closed(lp, dim);
                        debug_assert!(self.common.transactions.releases(instance));
                        self.server.levels.0.close_slot(dim);
                    }
                    Err(error) => {
                        log::error!("Exception closing the level {}: {error}", dim.id());
                    }
                }
            }
        }
    }

    /// Run the requested level save passes. `level_save` fires after a pass even if an
    /// individual record failed and was reported. A failed awaited flush ends the pass with
    /// an error and no hook. Reopen levels as needed, then restore the active one.
    pub fn run_requested_saves(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if sunrise_gameplay_common::game::CommonGame::admit_entity_save().is_err() {
            return;
        }
        let requested = std::mem::take(&mut self.server.levels.0.requested_saves);
        if requested.is_empty() || !self.common.is_logical_server() {
            return;
        }
        let origin = self.origin(lp);
        let _ = self.returning_to(lp, origin, Return::Always, |g, lp| {
            for dim in requested {
                if let Err(e) = g.enter_level(lp, dim).and_then(|()| g.save_level(lp, true)) {
                    log::error!("saving {} on a mod's request failed: {e}", dim.id());
                }
            }
        });
    }

    pub fn save_all_levels(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        wait: bool,
    ) -> Result<()> {
        let dims = self.loaded_level_order(lp);
        let origin = self.origin(lp);
        let walked = self.returning_to(lp, origin, Return::IfMoved, |g, lp| {
            let mut saved = Ok(());
            for dim in dims {
                if let Err(error) = g.enter_level(lp, dim).and_then(|()| g.save_level(lp, wait)) {
                    saved = Err(error);
                    break;
                }
            }
            saved
        });
        match walked {
            Ok(saved) => saved,
            Err(LevelGone { value: Err(e), .. }) => Err(e),
            Err(LevelGone {
                value: Ok(()),
                back,
            }) => Err(format!("could not return to {}: the level closed", back.id()).into()),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
fn dim_fallback_key(dim: Dim) -> (u8, &'static str) {
    match dim {
        Dim::Overworld => (0, ""),
        Dim::Nether => (1, ""),
        Dim::End => (2, ""),
        Dim::Extra(_) => (3, dim.id()),
    }
}

fn slowest_steps(notes: &[(f32, String)]) -> String {
    let list: Vec<String> = notes
        .iter()
        .map(|(ms, what)| format!("{what} {ms:.1}"))
        .collect();
    list.join(", ")
}

impl crate::game::ServerGame<'_> {
    /// `Level.getChunk(x, z)` (`ServerChunkCache.getChunk(x, z, FULL, true)`) on the server
    /// thread: column `chunk` of the level in place (`parked: None`) or of the parked level
    /// `parked`, without switching levels, loaded or generated to FULL (resident and lit) under
    /// an `UNKNOWN` ticket (`ChunkStreamer::begin_full_column`). It blocks until then, with no
    /// timeout, as vanilla's `managedBlock`. Each column the wait brings in is announced while
    /// it is resident, before this returns: its `dynamic_light` cells asked (the light job
    /// waits for them) and `chunk_load` fired, at the same point as vanilla's FULL task fires
    /// NeoForge's `ChunkEvent.Load` inside `getChunk`. `Ok` once FULL; `Failed` when a
    /// generation the column needs panicked, before or during the wait
    /// (`ChunkStreamer::full_column_failed`); `Unloaded` when `begin_full_column` refuses, when
    /// the level is gone, and when generation is aborted during the wait.
    pub(in crate::game::server_side) fn load_full_chunk(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        parked: Option<mod_api::LevelRef>,
        chunk: (i32, i32),
    ) -> std::result::Result<(), mod_api::ChunkLoadError> {
        use mod_api::ChunkLoadError;
        use sunrise_level::chunk_streamer::{FullColumn, full_column_ready};
        let id = parked.map(|level| level.dimension_id());
        let Some((streaming, world)) = self.full_load_level(lp, id) else {
            return Err(ChunkLoadError::Unloaded);
        };
        match streaming.begin_full_column(world, chunk) {
            FullColumn::Ready => return Ok(()),
            FullColumn::Refused => return Err(ChunkLoadError::Unloaded),
            FullColumn::Failed => return Err(ChunkLoadError::Failed),
            FullColumn::Pending => {}
        }
        loop {
            let Some((streaming, world)) = self.full_load_level(lp, id) else {
                return Err(ChunkLoadError::Unloaded);
            };
            let alive = streaming.pump_column(world);
            self.announce_synchronous_loads(lp, parked);
            let Some((streaming, world)) = self.full_load_level(lp, id) else {
                return Err(ChunkLoadError::Unloaded);
            };
            let failed = streaming.full_column_failed(chunk);
            if !alive || failed || full_column_ready(world, chunk) {
                return if streaming.end_full_column(world, chunk) {
                    Ok(())
                } else if failed {
                    Err(ChunkLoadError::Failed)
                } else {
                    Err(ChunkLoadError::Unloaded)
                };
            }
            streaming.wait(Duration::from_millis(5));
        }
    }

    /// The streaming and world of the level in place, or of the parked level `parked`.
    fn full_load_level<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        parked: Option<&str>,
    ) -> Option<(&'a mut ChunkStreamer, &'a mut World)> {
        match parked {
            None => Some((&mut lp.lv.streaming, &mut lp.common.lv.world)),
            Some(id) => {
                let level = self.server.levels.0.parked_mut_of(id)?;
                Some((&mut level.server.streaming, &mut level.lv.world))
            }
        }
    }

    /// The columns a synchronous load brought into the level, told to the mods as the level's
    /// own update tells them (`native_chunks_loaded`), their `dynamic_light` cells asked first.
    fn announce_synchronous_loads(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        parked: Option<mod_api::LevelRef>,
    ) {
        let Some(level) = parked else {
            self.ask_loaded_light_emission(lp, 0);
            self.native_chunks_loaded(lp);
            return;
        };
        let id = level.dimension_id();
        let Some(world) = self.server.levels.0.parked_world_mut_of(id) else {
            return;
        };
        let loaded = std::mem::take(&mut world.loaded_chunks);
        if self.common.pack.chunk_context.light.any_dynamic() {
            let dimension =
                sunrise_gameplay_common::game::light_emission::light_emission_dimension(level);
            for &(x, z, _) in &loaded {
                self.ask_level_chunk_light_emission(lp, Some(id), dimension, (x, z));
            }
        }
        for (x, z, new) in loaded {
            self.native_chunk_load(lp, id, [x, z], new);
        }
    }
}

impl crate::game::ServerGame<'_> {
    #[inline(always)]
    fn land_arrivals_in_earlier_levels(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        earlier_levels: &[Dim],
    ) -> bool {
        let mut moved = false;
        for &earlier in earlier_levels {
            if self.has_portal_arrivals(earlier) && self.enter_level(lp, earlier).is_ok() {
                self.land_portal_arrivals(lp);
                moved = true;
            }
        }
        moved
    }

    /// Rebind only an already-owning transfer, before installing it in this level.
    /// Memory still belongs to the parked source until the caller moves it.
    pub fn rebind_transferred_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        entity: &mut impl sunrise_mod_runtime::attachments::HasAttachmentLifetime,
    ) {
        let slot = entity.attachment_lifetime();
        if !slot.is_bound() {
            return;
        }
        let Some(level) = self.level(lp, lp.common.lv.dim().id()) else {
            return;
        };
        let Some(map) = self.common.entity_attachments.get_mut(&id) else {
            return;
        };
        slot.bind(
            map,
            self.common
                .attachment_indexes
                .entry(lp.common.lv.dim())
                .or_default(),
            mod_api::AttachmentHolder::Entity(mod_api::EntityRef::new(level.epoch(), id)),
        );
    }
}

impl crate::game::ServerGame<'_> {
    /// `Game::tick` as a server runs it for its first level: no window lead, which only the window's `Game` has.
    fn tick_server_first(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        running: bool,
    ) -> Result<()> {
        if !self.common.is_logical_server() {
            return Err("client-role game cannot tick a server level".into());
        }
        if self.server.hold_server {
            return Ok(());
        }
        self.abort_open_transactions(lp);
        self.common.update_interaction_ranges(&mut lp.common);
        self.tick_first_level(lp, running)
    }

    /// `ServerLevel.tick`: advance the world border, then the natural weather cycle.
    fn tick_level_environment(&mut self, lp: &mut crate::game::server_side::ServerTurn, dim: Dim) {
        self.tick_worldborder(lp, dim);
        self.tick_level_weather(lp, dim);
    }

    /// A server's tick of its first active level, with the shared clock and autosave.
    pub(in crate::game) fn tick_first_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        running: bool,
    ) -> Result<()> {
        if !self.common.is_logical_server() {
            return Err("client-role game cannot tick a server level".into());
        }
        // Only a server ticks its own world from here: its players are guests, swapped in for
        // their turns (`as_player`), and the window's player is a client of it.
        self.common.ticks += 1;
        span("mods_inventory_ticks", || self.native_inventory_ticks(lp));
        if running {
            self.tick_level_environment(lp, lp.common.lv.dim());
            lp.common.lv.world.game_time += 1;
            #[cfg(feature = "net-trace")]
            if let Some(host) = self.server.lan.as_ref() {
                host.hub
                    .lan
                    .shared
                    .set_capture_tick(lp.common.lv.world.game_time);
            }
        } else if self.common.clock.still() {
            // Under `SUNRISE_STILL` a frozen world's rain and thunder sit at their levels, as a
            // shader pack's smoothed values do, so `/weather rain` shows full rain without
            // stepping the world (and its mobs) through the fade.
            lp.common.lv.world.weather.settle_levels();
        }
        // ClientLevel.tick: the sky flash fades in a frozen level too.
        self.tick_weather_effects();
        let _ = span("player_autosaves", || {
            self.finish_player_autosaves(lp, false)
        });
        // MinecraftServer.tickServer's countdown, then autoSave: three
        // hundred seconds of ticks at the rate the server runs at now.
        self.server.ticks_until_autosave -= 1;
        self.common.autosaving = self.server.ticks_until_autosave <= 0;
        if let Some(serving) = &self.server.serving {
            serving.set_saving(self.common.autosaving);
        }
        if self.common.autosaving {
            span("autosave", || self.save_game_with(lp, false))?;
            self.server.ticks_until_autosave = self.next_autosave_interval();
            if let Some(serving) = &self.server.serving {
                serving.set_saving(false);
            }
        }
        if running {
            self.advance_clock(lp);
            // `ServerLevel.tickTime`, once the clock has moved on.
            span("scheduled_functions", || self.run_scheduled_functions(lp));
        }
        span("tick_command_extras", || self.tick_command_extras(lp));
        self.tick_world(lp, running)
    }
}

use sunrise_gameplay_common::game::native_hooks::base::GameHooks as _;

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::tables::WorldTablesExt as _;

use sunrise_gameplay_common::game::transactions::TransactionsGameExt as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::clocks::ClocksGameExt1 as _;

use sunrise_gameplay_common::game::native_configs::NativeConfigsGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::SharedGameExt1 as _;

use sunrise_gameplay_common::game::piston_push::carrying::CarryingGameExt1 as _;

#[cfg(test)]
#[path = "level_open_tests.rs"]
mod level_open_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn dirty_test_chunk(lp: &mut crate::game::server_side::ServerTurn) {
        let chunk = sunrise_level::chunk::Chunk::with_layout(0, 0, lp.common.lv.world.layout());
        lp.common.lv.world.chunks.insert((0, 0), Arc::new(chunk));
        lp.common.lv.world.modified.insert((0, 0));
    }

    fn queue_unencodable_entity_record(save: &SaveDir) {
        use sunrise_core::nbt::{DISK_WRITE_NESTING_GUARD, Tag};
        let invalid =
            (0..=DISK_WRITE_NESTING_GUARD).fold(Tag::Int(0), |nested, _| Tag::List(vec![nested]));
        save.save_entities_later(vec![((2, 0), vec![invalid])])
            .unwrap();
    }

    #[test]
    #[ignore = "daily"]
    fn save_all_succeeds_after_reported_failures_in_multiple_levels() {
        use crate::game::native_entity_refs::tests::with_game;
        use sunrise_sim::save::{Level, LevelShape};
        mod_platform::testing::with_mods(Vec::new().into(), || {
            with_game(|game| {
                game.with_turn(|game, lp| {
                    let root = tempfile::tempdir().unwrap();
                    game.server.world_root = root.path().to_path_buf();
                    lp.lv.save.0 = Arc::new(SaveDir::new(
                        game.server.world_root.clone(),
                        LevelShape::OVERWORLD,
                        Some(Default::default()),
                    ));
                    game.level.name = "saved despite two refused records".into();
                    let mut folders = Vec::new();
                    for dim in [Dim::Nether, Dim::End, Dim::Overworld] {
                        game.enter_level(lp, dim).unwrap();
                        dirty_test_chunk(lp);
                        folders.push((dim, lp.lv.save.0.root.clone(), lp.lv.save.0.shape));
                        if dim != Dim::End {
                            queue_unencodable_entity_record(&lp.lv.save.0);
                        }
                    }
                    assert_eq!(
                        game.save_all_reply(lp).translation_key(),
                        Some("commands.save.success")
                    );
                    assert_eq!(lp.lv.save.0.record_save_failures(), 2);
                    assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                    assert_eq!(
                        Level::read(root.path()).unwrap().name,
                        "saved despite two refused records"
                    );
                    for (_, folder, shape) in folders {
                        assert!(
                            SaveDir::new(folder.clone(), shape, None)
                                .raw_chunk(0, 0)
                                .is_some(),
                            "{} was not written",
                            folder.display()
                        );
                    }
                });
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn an_idle_level_closes_after_reporting_a_record_failure() {
        use crate::game::native_entity_refs::tests::with_game;
        use mod_api::{RuntimeGenerator, RuntimeLevel};
        use sunrise_sim::save::LevelShape;
        sunrise_gameplay_common::game::in_own_process(
            "game::server_side::levels::tests::an_idle_level_closes_after_reporting_a_record_failure",
            || {
                mod_platform::testing::with_mods(Vec::new().into(), || {
                    with_game(|game| {
                        game.with_turn(|game, lp| {
                            let root = tempfile::tempdir().unwrap();
                            game.server.world_root = root.path().to_path_buf();
                            lp.lv.save.0 = Arc::new(SaveDir::new(
                                game.server.world_root.clone(),
                                LevelShape::OVERWORLD,
                                Some(Default::default()),
                            ));
                            let id = "test_idle:record_failure";
                            let flat =
                                RuntimeLevel::new("minecraft:overworld", RuntimeGenerator::Flat, 1);
                            game.runtime_level_open(id, flat).unwrap();
                            game.apply_runtime_levels(lp);
                            assert!(game.runtime_level_is_open(id));
                            let custom = Dim::extra(id).unwrap();
                            game.enter_level(lp, custom).unwrap();
                            dirty_test_chunk(lp);
                            queue_unencodable_entity_record(&lp.lv.save.0);
                            let disk =
                                SaveDir::new(lp.lv.save.0.root.clone(), lp.lv.save.0.shape, None);
                            game.enter_level(lp, Dim::Overworld).unwrap();
                            game.close_parked_level(lp, custom).unwrap();
                            assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                            assert!(!game.server.levels.0.is_parked(custom));
                            assert_eq!(lp.lv.save.0.record_save_failures(), 1);
                            assert!(disk.raw_chunk(0, 0).is_some());
                        });
                    });
                });
            },
        );
    }

    #[test]
    #[ignore = "daily"]
    fn a_panicking_destructor_of_a_closed_level_still_retires_its_save_and_unpublishes_it() {
        use crate::game::native_entity_refs::tests::with_game;
        use mod_api::{RuntimeGenerator, RuntimeLevel};
        use sunrise_sim::save::{LevelShape, SaveClosed};
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("parked drop");
            }
        }
        sunrise_gameplay_common::game::in_own_process(
            "game::server_side::levels::tests::a_panicking_destructor_of_a_closed_level_still_retires_its_save_and_unpublishes_it",
            || {
                mod_platform::testing::with_mods(Vec::new().into(), || {
                    with_game(|game| {
                        let panic_key =
                            sunrise_mod_runtime::attachments::CheckedAttachmentType::new(
                                sunrise_mod_runtime::attachments::AttachmentType {
                                    namespace: "test",
                                    name: "closed_level_drop_panic",
                                    default: || PanicOnDrop,
                                    codec: None,
                                    copy_on_death: false,
                                    sync_codec: None,
                                },
                            )
                            .unwrap();
                        game.with_turn(|game, lp| {
                            let root = tempfile::tempdir().unwrap();
                            game.server.world_root = root.path().to_path_buf();
                            lp.lv.save.0 = Arc::new(SaveDir::new(
                                game.server.world_root.clone(),
                                LevelShape::OVERWORLD,
                                Some(Default::default()),
                            ));
                            let id = "test_drop:panic";
                            let flat =
                                RuntimeLevel::new("minecraft:overworld", RuntimeGenerator::Flat, 1);
                            game.runtime_level_open(id, flat).unwrap();
                            game.apply_runtime_levels(lp);
                            let custom = Dim::extra(id).unwrap();
                            game.enter_level(lp, custom).unwrap();
                            lp.common.lv.world.attachments.unbind_index();
                            panic_key
                                .set(
                                    &mut lp.common.lv.world.attachments,
                                    sunrise_mod_runtime::attachments::Holder::Level,
                                    PanicOnDrop,
                                )
                                .unwrap();
                            game.enter_level(lp, Dim::Overworld).unwrap();
                            let save = game
                                .server
                                .levels
                                .0
                                .parked_save_dir(custom)
                                .unwrap()
                                .clone();
                            game.runtime_level_unload(lp, id).unwrap();

                            let unload =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    game.apply_runtime_levels(lp)
                                }));

                            let payload = unload.expect_err("the destructor panicked");
                            assert_eq!(
                                payload.downcast_ref::<&str>().copied(),
                                Some("parked drop")
                            );
                            let refused = save.save_entities(Vec::new()).unwrap_err();
                            assert!(refused.downcast_ref::<SaveClosed>().is_some());
                            assert!(!game.runtime_level_is_open(id));
                            assert!(Dim::extra(id).is_none());
                        });
                    });
                });
            },
        );
    }

    #[test]
    #[ignore = "daily"]
    fn a_switch_whose_level_closed_returns_level_gone_and_does_not_reopen_it() {
        use crate::game::native_entity_refs::tests::with_game;
        use mod_api::{RuntimeGenerator, RuntimeLevel};
        use sunrise_sim::save::LevelShape;
        sunrise_gameplay_common::game::in_own_process(
            "game::server_side::levels::tests::a_switch_whose_level_closed_returns_level_gone_and_does_not_reopen_it",
            || {
                mod_platform::testing::with_mods(Vec::new().into(), || {
                    with_game(|game| {
                        game.with_turn(|game, lp| {
                            let root = tempfile::tempdir().unwrap();
                            game.server.world_root = root.path().to_path_buf();
                            lp.lv.save.0 = Arc::new(SaveDir::new(
                                game.server.world_root.clone(),
                                LevelShape::OVERWORLD,
                                Some(Default::default()),
                            ));
                            let id = "test_gone:level";
                            let flat =
                                RuntimeLevel::new("minecraft:overworld", RuntimeGenerator::Flat, 1);
                            game.runtime_level_open(id, flat).unwrap();
                            game.apply_runtime_levels(lp);
                            assert!(game.runtime_level_is_open(id));
                            let custom = Dim::extra(id).unwrap();
                            game.enter_level(lp, custom).unwrap();
                            let before = game.server.levels.0.incarnation(custom);
                            assert!(
                                before.is_some(),
                                "the custom level is open before the scope"
                            );
                            let r = game.in_dim_opening(lp, Dim::Overworld, |g, lp| {
                                g.close_parked_level(lp, custom).unwrap()
                            });
                            assert!(
                                matches!(r, Switch::Gone(LevelGone { back, .. }) if back == custom)
                            );
                            assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                            assert!(!game.server.levels.0.is_parked(custom));
                            assert_eq!(
                                game.server.levels.0.incarnation(custom),
                                None,
                                "closed, and not reopened ({before:?} before)"
                            );

                            let unwound =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let _ = game
                                        .in_dim_opening(lp, Dim::Nether, |_, _| panic!("unwind"));
                                }));
                            let payload = unwound.expect_err("the body panicked");
                            assert_eq!(
                                payload.downcast_ref::<&str>().copied(),
                                Some("unwind"),
                                "the injected payload, not a restore panic"
                            );
                            assert_eq!(
                                lp.common.lv.dim(),
                                Dim::Overworld,
                                "the guard returned during the unwind"
                            );

                            // Replaced shell under the same dimension must not pass as the original.
                            game.native_level_closed(lp, Dim::Overworld);
                            game.server.levels.0.mark_closed_shell(Dim::Overworld);
                            let replaced_shell = game.returning(lp, |g, lp| {
                                g.enter_level(lp, Dim::Nether).unwrap();
                                g.native_level_closed(lp, Dim::Nether);
                                g.server.levels.0.mark_closed_shell(Dim::Nether);
                                g.enter_level(lp, Dim::Overworld).unwrap();
                                g.native_level_closed(lp, Dim::Overworld);
                                g.server.levels.0.mark_closed_shell(Dim::Overworld);
                                g.enter_level(lp, Dim::End).unwrap();
                            });
                            assert!(matches!(
                                replaced_shell,
                                Err(LevelGone {
                                    back: Dim::Overworld,
                                    ..
                                })
                            ));
                            assert_eq!(lp.common.lv.dim(), Dim::End);

                            // Re-retired origin under the same dimension must not pass as the original.
                            game.enter_level(lp, Dim::Overworld).unwrap();
                            game.server.levels.0.closed_shell = None;
                            game.server.levels.0.close_incarnation(Dim::Overworld);
                            let re_retired = game.returning(lp, |g, _| {
                                g.server.levels.0.open_incarnation(Dim::Overworld);
                                g.server.levels.0.close_incarnation(Dim::Overworld);
                            });
                            assert!(matches!(
                                re_retired,
                                Err(LevelGone {
                                    back: Dim::Overworld,
                                    ..
                                })
                            ));
                            game.server
                                .levels
                                .0
                                .reset_active_closed_for_test(Dim::Overworld);
                        });

                        // Overwriting a parked shell through the no-held-slot fallback clears the marker and bumps its identity.
                        let overwritten_shell_gen = game.with_turn(|game, lp| {
                            game.server.levels.0.clear();
                            game.server.levels.0.open_incarnation(Dim::Overworld);
                            game.server.levels.0.close_incarnation(Dim::Overworld);
                            game.server.levels.0.mark_closed_shell(Dim::Overworld);
                            lp.common.lv.begin_lifetime_for_test(Dim::Overworld);
                            let shell_id = game.server.levels.0.shell_identity();
                            game.enter_level(lp, Dim::Nether).unwrap();
                            shell_id
                        });
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            game.with_turn(|game, lp| {
                                game.server.levels.0.forget_held_slot();
                                lp.common.lv.begin_lifetime_for_test(Dim::Overworld);
                                panic!("fallback overwrite");
                            });
                        }));
                        assert_eq!(game.server.levels.0.closed_shell, None);
                        assert_ne!(game.server.levels.0.shell_identity(), overwritten_shell_gen);

                        // A panicking destructor on a parked level during clear or unwind displacement preserves the original payload.
                        struct PanicOnDrop;
                        impl Drop for PanicOnDrop {
                            fn drop(&mut self) {
                                panic!("parked drop");
                            }
                        }
                        let panic_key =
                            sunrise_mod_runtime::attachments::CheckedAttachmentType::new(
                                sunrise_mod_runtime::attachments::AttachmentType {
                                    namespace: "test",
                                    name: "parked_drop_panic",
                                    default: || PanicOnDrop,
                                    codec: None,
                                    copy_on_death: false,
                                    sync_codec: None,
                                },
                            )
                            .unwrap();
                        game.with_turn(|game, lp| {
                            game.server.levels.0.clear();
                            lp.common.lv.begin_lifetime_for_test(Dim::Overworld);
                            game.enter_level(lp, Dim::Nether).unwrap();
                            lp.common.lv.world.attachments.unbind_index();
                            panic_key
                                .set(
                                    &mut lp.common.lv.world.attachments,
                                    sunrise_mod_runtime::attachments::Holder::Level,
                                    PanicOnDrop,
                                )
                                .unwrap();
                            game.enter_level(lp, Dim::Overworld).unwrap();
                        });
                        let clear_panic =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                game.with_turn(|game, _| {
                                    game.server.levels.0.clear();
                                });
                            }));
                        let payload = clear_panic.expect_err("parked destructor panicked");
                        assert_eq!(
                            payload.downcast_ref::<&str>().copied(),
                            Some("parked drop"),
                            "the parked destructor payload must not be masked by release"
                        );
                        let recovered_dim = game.with_turn(|_, lp| lp.common.lv.dim());
                        assert_eq!(recovered_dim, Dim::Overworld);

                        // Release-time displacement during unwind keeps both operands restored and preserves the body panic.
                        game.with_turn(|game, lp| {
                            game.enter_level(lp, Dim::Nether).unwrap();
                            lp.common.lv.world.attachments.unbind_index();
                            panic_key
                                .set(
                                    &mut lp.common.lv.world.attachments,
                                    sunrise_mod_runtime::attachments::Holder::Level,
                                    PanicOnDrop,
                                )
                                .unwrap();
                            game.enter_level(lp, Dim::Overworld).unwrap();
                        });
                        let displace_panic =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                game.with_turn(|game, lp| {
                                    game.server.levels.0.forget_held_slot();
                                    lp.common.lv.begin_lifetime_for_test(Dim::Nether);
                                    panic!("body panic");
                                });
                            }));
                        let body_payload = displace_panic.expect_err("body panicked");
                        assert_eq!(
                            body_payload.downcast_ref::<&str>().copied(),
                            Some("body panic"),
                            "displaced destructor panic must not mask the body panic"
                        );
                        #[cfg(debug_assertions)]
                        game.server.levels.0.assert_at_rest();
                        let after_displace_dim = game.with_turn(|_, lp| lp.common.lv.dim());
                        assert_eq!(after_displace_dim, Dim::Nether);
                    });
                });
            },
        );
    }

    #[test]
    #[ignore = "daily"]
    fn idle_eviction_keeps_the_refused_column_and_retires_its_neighbor() {
        use crate::game::native_entity_refs::tests::with_game;
        use mod_api::{ChunkUnloadEvent, EntitiesUnloadEvent, Hooks, ModEntry, ServerHost};
        use std::sync::Mutex;
        use sunrise_core::nbt::{DISK_WRITE_NESTING_GUARD, Tag};
        use sunrise_gameplay_common::game::test_fixtures::run_fresh_cases;
        use sunrise_items::items::ItemStack;
        use sunrise_level::chunk::Chunk;

        if run_fresh_cases(
            "game::server_side::levels::tests::idle_eviction_keeps_the_refused_column_and_retires_its_neighbor",
            "SUNRISE_IDLE_EVICTION_WRITE_CASE",
            &["refused-entities"],
        ) {
            return;
        }

        #[derive(Debug, PartialEq)]
        enum Notice {
            Chunk([i32; 2]),
            Entities([i32; 2], usize),
        }
        struct Log(Arc<Mutex<Vec<Notice>>>);
        #[mod_api::__subscriptions]
        impl Hooks for Log {
            fn chunk_unload(&self, _: &mut dyn ServerHost, event: &mut ChunkUnloadEvent<'_>) {
                if event.dimension == "minecraft:the_nether" {
                    self.0.lock().unwrap().push(Notice::Chunk(event.chunk));
                }
            }
            fn entities_unload(&self, _: &mut dyn ServerHost, event: &mut EntitiesUnloadEvent<'_>) {
                if event.dimension == "minecraft:the_nether" {
                    self.0
                        .lock()
                        .unwrap()
                        .push(Notice::Entities(event.chunk, event.count));
                }
            }
        }
        let notices = Arc::new(Mutex::new(Vec::new()));
        mod_platform::testing::with_mods(
            vec![ModEntry::new(
                "idle_eviction",
                Box::new(Log(notices.clone())),
            )]
            .into(),
            || {
                with_game(|game| {
                    game.with_turn(|game, lp| {
                        let root = tempfile::tempdir().unwrap();
                        game.server.world_root = root.path().to_owned();
                        game.enter_level(lp, Dim::Nether).unwrap();
                        for (x, item) in [(0, "minecraft:diamond"), (1, "minecraft:gold_ingot")] {
                            let chunk =
                                Arc::new(Chunk::with_layout(x, 0, lp.common.lv.world.layout()));
                            lp.common.lv.world.chunks.insert((x, 0), chunk);
                            lp.common.lv.world.modified.insert((x, 0));
                            game.spawn_item(
                                lp,
                                ItemStack {
                                    item: item.into(),
                                    count: 1,
                                    damage: 0,
                                    extra: None,
                                },
                                [f64::from(x * 16) + 0.5, 64.0, 0.5],
                                [0.0; 3],
                                0,
                            );
                        }
                        let previous = Tag::compound([("marker", Tag::Int(47))]);
                        lp.lv
                            .save
                            .0
                            .save_entities(vec![((0, 0), vec![previous.clone()])])
                            .unwrap();
                        let invalid = (0..=DISK_WRITE_NESTING_GUARD)
                            .fold(Tag::Int(0), |nested, _| Tag::List(vec![nested]));
                        game.spawn_loaded_entity(lp, (0, 0), invalid, None);
                        let disk =
                            SaveDir::new(lp.lv.save.0.root.clone(), lp.lv.save.0.shape, None);
                        game.enter_level(lp, Dim::Overworld).unwrap();
                        game.evict_idle_level_chunks(lp, Dim::Nether).unwrap();
                        game.enter_level(lp, Dim::Nether).unwrap();
                        assert!(lp.common.lv.world.chunks.contains_key(&(0, 0)));
                        assert!(lp.common.lv.world.modified.contains(&(0, 0)));
                        assert!(!lp.common.lv.world.chunks.contains_key(&(1, 0)));
                        assert!(!lp.common.lv.world.modified.contains(&(1, 0)));
                        assert_eq!(lp.common.lv.entities.dropped.len(), 1);
                        assert_eq!(
                            lp.common.lv.entities.dropped[0].stack.item.as_ref(),
                            "minecraft:diamond"
                        );
                        assert_eq!(disk.load_entities(0, 0).unwrap(), [previous]);
                        let neighbor = disk.load_entities(1, 0).unwrap();
                        assert_eq!(neighbor.len(), 1);
                        assert_eq!(
                            neighbor[0].get("Item").and_then(|item| item.get("id")),
                            Some(&Tag::String("minecraft:gold_ingot".into()))
                        );
                        assert!(disk.raw_chunk(1, 0).is_some());
                    });
                })
            },
        );
        assert_eq!(
            *notices.lock().unwrap(),
            [Notice::Chunk([1, 0]), Notice::Entities([1, 0], 1)]
        );
    }

    #[test]
    #[ignore = "daily"]
    fn destructive_entity_snapshot_captures_rows_before_section_eviction() {
        use crate::game::native_entity_refs::tests::with_resident_game;
        use std::collections::HashSet;
        use sunrise_items::items::ItemStack;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:diamond", 1),
                    [0.5, 64.0, 0.5],
                    [0.0; 3],
                    0,
                );
                let id = lp.common.lv.entities.dropped[0].core.id;
                let uuid = game.uuid_for(lp, id);
                let sections = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
                assert_eq!(sections.len(), 1);
                let (chunk, records) = &sections[0];
                assert_eq!(*chunk, (0, 0));
                assert_eq!(records.len(), 1);
                assert_eq!(sunrise_sim::entity_nbt::uuid(&records[0]), Some(uuid));
                assert!(lp.common.lv.entities.dropped.is_empty());
                assert!(!lp.common.lv.persist.uuids.contains_key(&id));
            });
        });
    }

    #[test]
    fn exact_level_addresses_belong_to_one_registry_and_incarnation() {
        let mut levels = Levels::default();
        let other = Levels::default();
        let dim = Dim::Overworld;
        let old = levels.locate_open(dim, None, dim).unwrap();
        assert!(matches!(
            levels.locate_exact(old, None, dim),
            Some(LevelResidence::Installed)
        ));
        assert!(other.locate_exact(old, None, dim).is_none());
        levels.close_incarnation(dim);
        assert!(levels.locate_exact(old, None, dim).is_none());
        levels.open_incarnation(dim);
        let opened = levels.locate_open(dim, None, dim).unwrap();
        assert_ne!(old, opened);
        assert!(levels.locate_exact(old, None, dim).is_none());
        levels.clear();
        assert!(levels.locate_exact(opened, None, dim).is_none());
    }

    #[test]
    fn levels_clear_retires_the_level_order() {
        let mut levels = Levels::default();
        levels.announce(Dim::Nether);
        assert!(!levels.order.is_empty());
        levels.clear();
        assert!(levels.order.is_empty());
        assert_eq!(levels.parked_count(), 0);
    }

    #[test]
    fn shell_and_retired_identities_change_across_replacement_and_reopen() {
        let mut levels = Levels::default();
        levels.mark_closed_shell(Dim::Overworld);
        let first_shell = levels.shell_identity();
        levels.mark_closed_shell(Dim::Nether);
        levels.mark_closed_shell(Dim::Overworld);
        assert_ne!(levels.shell_identity(), first_shell);

        levels.open_incarnation(Dim::Overworld);
        levels.close_incarnation(Dim::Overworld);
        let first_retired = levels.retired_identity(Dim::Overworld);
        levels.open_incarnation(Dim::Overworld);
        levels.close_incarnation(Dim::Overworld);
        assert_ne!(levels.retired_identity(Dim::Overworld), first_retired);
        levels.clear();
        assert_ne!(levels.retired_identity(Dim::Overworld), first_retired);
    }

    #[test]
    fn idle_maintenance_respects_pause() {
        // Server pause skips parked-level maintenance; unpaused ticks (including
        // `/tick freeze`, where `paused == false`) still run it.
        assert!(!should_run_idle_maintenance(true));
        assert!(should_run_idle_maintenance(false));
    }

    fn make_flat_terrain(game: &crate::game::ServerGame<'_>, seed: i64) -> Arc<VanillaTerrain> {
        let directory = game.common.options.resources.join("worldgen");
        Arc::new(
            VanillaTerrain::for_flat(
                sunrise_sim::vanillagen::TerrainResources {
                    data: Some(&game.common.pack.data_changes),
                    dir: &directory,
                    registry: game.common.pack.assets.registry,
                    biomes: sunrise_gameplay_common::world_biomes!(game),
                    item_data: &game.common.res.core.item_data,
                },
                &Default::default(),
                seed,
                &sunrise_world::worldgen::generator::FlatSettings {
                    layers: vec![
                        ("minecraft:bedrock".into(), 1),
                        ("minecraft:dirt".into(), 2),
                        ("minecraft:grass_block".into(), 1),
                    ],
                    biome: "minecraft:plains".into(),
                    structure_overrides: Some(Vec::new()),
                    features: false,
                    lakes: false,
                },
                false,
            )
            .expect("flat terrain"),
        )
    }

    #[test]
    #[ignore = "daily"]
    fn entering_a_level_and_back_moves_two_boxes_and_leaves_every_field() {
        use crate::game::native_entity_refs::tests::with_game;
        use sunrise_sim::save::LevelShape;

        mod_platform::testing::with_mods(Vec::new().into(), || {
            with_game(|game| {
                game.with_turn(|game, lp| {
                    let root = tempfile::tempdir().unwrap();
                    game.server.world_root = root.path().to_path_buf();
                    lp.lv.save.0 = Arc::new(SaveDir::new(
                        game.server.world_root.clone(),
                        LevelShape::OVERWORLD,
                        Some(Default::default()),
                    ));
                    lp.lv.lectern_pulses.push(((1, 2, 3), 4));
                    lp.lv.lid_openers.insert((1, 2, 3), 5);
                    lp.lv.chunk_spawn_enemies = false;
                    lp.common.lv.persist.transient.insert(7);
                    let overworld = (
                        &*lp.common.lv as *const CommonLevel,
                        &*lp.lv as *const ServerLevel,
                    );

                    game.enter_level(lp, Dim::Nether).unwrap();
                    let nether = (
                        &*lp.common.lv as *const CommonLevel,
                        &*lp.lv as *const ServerLevel,
                    );
                    assert_ne!(nether, overworld);
                    assert_eq!(lp.common.lv.dim(), Dim::Nether);
                    let parked = game.server.levels.0.parked(Dim::Overworld).unwrap();
                    assert_eq!(
                        (
                            &*parked.lv as *const CommonLevel,
                            &*parked.server as *const ServerLevel
                        ),
                        overworld
                    );
                    assert_eq!(parked.lv.dim(), Dim::Overworld);
                    assert!(lp.lv.lectern_pulses.is_empty());
                    assert!(lp.lv.lid_openers.is_empty());
                    assert!(lp.lv.chunk_spawn_enemies);
                    assert!(lp.common.lv.persist.transient.is_empty());

                    game.enter_level(lp, Dim::Overworld).unwrap();
                    assert_eq!(
                        (
                            &*lp.common.lv as *const CommonLevel,
                            &*lp.lv as *const ServerLevel
                        ),
                        overworld
                    );
                    let parked = game.server.levels.0.parked(Dim::Nether).unwrap();
                    assert_eq!(
                        (
                            &*parked.lv as *const CommonLevel,
                            &*parked.server as *const ServerLevel
                        ),
                        nether
                    );
                    assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                    assert_eq!(lp.lv.lectern_pulses.len(), 1);
                    assert_eq!(lp.lv.lid_openers.get(&(1, 2, 3)), Some(&5));
                    assert!(!lp.lv.chunk_spawn_enemies);
                    assert!(lp.common.lv.persist.transient.contains(&7));
                });
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn production_level_swap_exchanges_all_six_subsystems_and_keeps_siblings() {
        use crate::game::native_entity_refs::tests::{run_fresh_cases, with_game};
        use std::rc::Rc;
        use sunrise_core::{geometry::Vec3, position::BlockPos};
        use sunrise_gameplay_common::game::end_state::{
            Arriving, EndFlash, EndLevelState, EyeOfEnder, GatewayArrival, GatewayJob,
        };
        use sunrise_level::{
            block_entity_ticks::{Bell, ConduitServer, EndGateway, Ticker},
            chunk::Chunk,
            sculk::WardenSpawnTracker,
            shulker_box::{Shulker, ShulkerStatus},
        };
        use sunrise_sim::{
            mobs::Who,
            nether_portal::{PortalState, Process},
            patrol::PatrolSpawner,
            raid::Raids,
            save::LevelShape,
            ticket_levels::SpawnTicketKind,
        };
        use sunrise_world::registry::BlockStateId;

        /// The mask of `chunk`'s one randomly ticking section as the random tick loop leaves
        /// it: `tick_chunk_view` builds it when it finds the section unchanged a second time.
        fn built_mask(
            sections: &mut sunrise_sim::random_tick_sections::RandomTickSections,
            key: (i32, i32),
            chunk: &Arc<Chunk>,
            facts: &sunrise_sim::blocks::BlockFacts,
            behaviours: &sunrise_world::level::Behaviours,
        ) -> Rc<sunrise_world::level::RandomTickMask> {
            let mut mask = None;
            for _ in 0..2 {
                let (_, masks) = sections.tick_chunk_view(
                    key,
                    chunk,
                    facts,
                    |id| behaviours.random_tick_candidate(BlockStateId(id)),
                    0,
                    i32::MAX,
                );
                mask = masks.iter().flatten().next().cloned();
            }
            mask.expect("the second unchanged tick builds the mask")
        }

        if run_fresh_cases(
            "game::server_side::levels::tests::production_level_swap_exchanges_all_six_subsystems_and_keeps_siblings",
            "SUNRISE_LEVEL_SWAP_CHILD",
            &["swap"],
        ) {
            return;
        }
        mod_platform::testing::with_mods(Vec::new().into(), || {
            with_game(|game| {
                game.with_turn(|game, lp| {
                    let root = tempfile::tempdir().unwrap();
                    game.server.world_root = root.path().to_path_buf();
                    lp.lv.save.0 = Arc::new(SaveDir::new(
                        game.server.world_root.clone(),
                        LevelShape::OVERWORLD,
                        Some(Default::default()),
                    ));

                    // Populate Overworld level bundles before lazy-opening Nether so we also
                    // verify a lazily opened level starts with the default empty bundle state.
                    let grass = game
                        .common
                        .pack
                        .assets
                        .registry
                        .default_state("minecraft:grass_block")
                        .unwrap()
                        .0;
                    let mut chunk_ow = Chunk::with_layout(-7, -8, lp.common.lv.world.layout());
                    chunk_ow.set(0, 64, 0, grass);
                    let chunk_ow = Arc::new(chunk_ow);
                    lp.lv.chunk_ticking.tickets.add_portal((-2, -3));
                    lp.lv
                        .chunk_ticking
                        .tickets
                        .add_spawn((-4, -5), SpawnTicketKind::Player);
                    let mask_ow = built_mask(
                        &mut lp.lv.chunk_ticking.random_tick_sections,
                        (-7, -8),
                        &chunk_ow,
                        game.common.res.facts(),
                        game.common.res.behaviours(),
                    );
                    lp.lv.knot_state.knot_ids = [([-1, 70, -2], 402)].into_iter().collect();
                    lp.lv.knot_state.broken_knots = vec![[-3, 71, -4]];
                    let ow_broken_ptr = lp.lv.knot_state.broken_knots.as_ptr();
                    lp.lv.lan_queues.block_events = vec![([-5, 72, -6], 4, 5, 6)];
                    let ow_block_events_ptr = lp.lv.lan_queues.block_events.as_ptr();
                    lp.lv.lan_queues.entity_events = vec![(602, 7)];
                    let ow_entity_events_ptr = lp.lv.lan_queues.entity_events.as_ptr();
                    lp.lv.lan_queues.critical_hits = vec![(None, 602, false)];
                    let ow_crit_ptr = lp.lv.lan_queues.critical_hits.as_ptr();

                    // Lazy-open Nether from Overworld and verify locator parking, raid load,
                    // and default bundle state on the newly opened level.
                    let terrain_ow = make_flat_terrain(game, 11111);
                    let terrain_nether = make_flat_terrain(game, 22222);
                    lp.common.lv.end.set_locator(Some(terrain_ow.clone()));
                    game.enter_level(lp, Dim::Nether).unwrap();
                    assert_eq!(lp.common.lv.dim(), Dim::Nether);
                    assert_eq!(lp.lv.raiding.loaded, Some(Dim::Nether));
                    assert!(game.server.levels.0.order.contains(&Dim::Nether));
                    assert!(lp.lv.chunk_ticking.tickets.portal_tickets().is_empty());
                    assert!(lp.lv.chunk_ticking.tickets.spawn_areas().next().is_none());
                    assert!(
                        lp.lv
                            .chunk_ticking
                            .tickets
                            .levels()
                            .random_tick_bounds()
                            .is_none()
                    );
                    let fresh_nether_mask = built_mask(
                        &mut lp.lv.chunk_ticking.random_tick_sections,
                        (-7, -8),
                        &chunk_ow,
                        game.common.res.facts(),
                        game.common.res.behaviours(),
                    );
                    assert!(!Rc::ptr_eq(&fresh_nether_mask, &mask_ow));
                    lp.lv.chunk_ticking.random_tick_sections.remove(&(-7, -8));
                    assert!(lp.lv.knot_state.knot_ids.is_empty());
                    assert!(lp.lv.knot_state.broken_knots.is_empty());
                    assert!(lp.lv.lan_queues.block_events.is_empty());
                    assert!(lp.lv.lan_queues.entity_events.is_empty());
                    assert!(lp.lv.lan_queues.critical_hits.is_empty());
                    assert!(Arc::ptr_eq(
                        &game
                            .server
                            .levels
                            .0
                            .parked_locator_of(Dim::Overworld.id())
                            .unwrap(),
                        &terrain_ow
                    ));

                    // Populate active (Nether) level bundles with distinct payloads.
                    let mut chunk_n = Chunk::with_layout(3, 4, lp.common.lv.world.layout());
                    chunk_n.set(0, 64, 0, grass);
                    let chunk_n = Arc::new(chunk_n);
                    lp.lv.chunk_ticking.tickets.add_portal((6, 7));
                    lp.lv
                        .chunk_ticking
                        .tickets
                        .add_spawn((8, 9), SpawnTicketKind::Search);
                    let mask_n = built_mask(
                        &mut lp.lv.chunk_ticking.random_tick_sections,
                        (3, 4),
                        &chunk_n,
                        game.common.res.facts(),
                        game.common.res.behaviours(),
                    );
                    lp.lv.knot_state.knot_ids = [([1, 64, 2], 301)].into_iter().collect();
                    lp.lv.knot_state.broken_knots = vec![[3, 65, 4]];
                    let n_broken_ptr = lp.lv.knot_state.broken_knots.as_ptr();
                    lp.lv.lan_queues.block_events = vec![([5, 66, 6], 1, 2, 3)];
                    let n_block_events_ptr = lp.lv.lan_queues.block_events.as_ptr();
                    lp.lv.lan_queues.entity_events = vec![(501, 2)];
                    let n_entity_events_ptr = lp.lv.lan_queues.entity_events.as_ptr();
                    lp.lv.lan_queues.critical_hits = vec![(Some(9), 501, true)];
                    let n_crit_ptr = lp.lv.lan_queues.critical_hits.as_ptr();

                    // Populate active (Nether) per-level fields and unswapped siblings.
                    lp.lv.creaking.scanned = [(10, 11)].into_iter().collect();
                    lp.lv.creaking.unscanned = [(12, 13)].into_iter().collect();
                    lp.lv.creaking.revision = Some(101);
                    game.server.creaking.hearts = vec![false, true, true];

                    lp.common.lv.end.set_locator(Some(terrain_nether.clone()));
                    let mut traveller = sunrise_sim::end_gateway::Traveller::default();
                    traveller.enter_with_delay(BlockPos::new(2, 64, 3), 23);
                    game.common.end.gateway_cooldown = 19;
                    game.common.end.gateways = [(9, traveller)].into_iter().collect();
                    game.common.end.areas = vec![(7, 8)];
                    game.common.end.tickets = vec![((9, 10), 40)];
                    game.common.end.arrivals = vec![GatewayArrival {
                        traveller: Arriving::Live(77),
                        membership: Default::default(),
                        job: GatewayJob::Known {
                            exit: [1, 2, 3],
                            exact: true,
                        },
                        target: Vec3::new(4.0, 5.0, 6.0),
                    }];
                    game.common.end.eyes = vec![EyeOfEnder {
                        id: 55,
                        position: glam::DVec3::new(1.0, 2.0, 3.0),
                        previous: glam::DVec3::new(0.5, 1.5, 2.5),
                        velocity: glam::DVec3::new(0.1, 0.2, 0.3),
                        target: glam::DVec3::new(10.0, 20.0, 30.0),
                        life: 12,
                        survive: true,
                    }];
                    let mut flash = EndFlash::default();
                    flash.tick(150);
                    flash.x_angle = 11.0;
                    flash.y_angle = 22.0;
                    let expected_flash_intensity = flash.intensity(0.5);
                    game.common.end.flash = flash;

                    lp.lv.portal_states.entities = [(
                        101,
                        PortalState {
                            cooldown: 250,
                            process: Some(Process {
                                entry: BlockPos::new(1, 64, 2),
                                time: 4,
                                inside: true,
                            }),
                        },
                    )]
                    .into_iter()
                    .collect();
                    game.server.portals.before =
                        [(11, Vec3::new(1.0, 2.0, 3.0))].into_iter().collect();
                    game.server.portals.carrying = vec![(Dim::Nether, 12, BlockPos::new(3, 65, 4))];
                    game.server.portals.carried_motion =
                        [(12, Vec3::new(0.1, 0.2, 0.3))].into_iter().collect();
                    game.server.portals.carried_cooldown = [(12, 7)].into_iter().collect();
                    game.server.portals.carried_at =
                        [(12, Vec3::new(3.5, 65.0, 4.5))].into_iter().collect();
                    game.server.portals.loaded = true;
                    game.server.portals.dirty = true;

                    let shulker_n = Shulker {
                        open_count: 3,
                        status: ShulkerStatus::Opening,
                        progress: 0.5,
                        progress_old: 0.25,
                    };
                    let bell_n = Bell {
                        ticks: 12,
                        shaking: true,
                        click_direction: Some(2),
                        last_ring_timestamp: 90,
                        nearby: Some(vec![7]),
                        resonating: true,
                        resonation_ticks: 3,
                    };
                    let gateway_n = EndGateway {
                        age: 300,
                        teleport_cooldown: 20,
                    };
                    let mut conduit_n = ConduitServer::default();
                    conduit_n.target = Some(77);
                    lp.lv.anims.shulkers = [([1, 2, 3], shulker_n.clone())].into_iter().collect();
                    lp.lv.anims.bells = [([4, 5, 6], bell_n.clone())].into_iter().collect();
                    lp.lv.anims.gateway_servers = [([7, 8, 9], gateway_n)].into_iter().collect();
                    lp.lv.anims.conduit_servers = [([10, 11, 12], conduit_n)].into_iter().collect();
                    let expected_kinds = vec![None, Some(Ticker::Bell), Some(Ticker::Conduit)];
                    game.server.be_anims.kinds = expected_kinds.clone();

                    let mut raids_n = Raids::default();
                    let (id_n, _) = raids_n.create_or_extend([10, 64, 20], 2, Some(1), 11);
                    raids_n.tick = 111;
                    let nbt_n = raids_n.to_nbt();
                    lp.lv.raiding.raids = raids_n;
                    lp.lv.raiding.loaded = Some(Dim::Nether);
                    lp.lv.raiding.unseeded = Some(vec![(id_n, 1)]);
                    lp.lv.raiding.bar_hurts = [(id_n, 44)].into_iter().collect();
                    lp.lv.raiding.homes = [(id_n, (111, Arc::new(vec![[1, 64, 2]])))]
                        .into_iter()
                        .collect();
                    game.server.raiding.0.patrol = PatrolSpawner { next_tick: 777 };
                    game.server.raiding.0.siege.tonight = true;
                    game.server.raiding.0.siege.zombies_to_spawn = 9;
                    game.server.raiding.0.omen_position = Some([5, 65, 6]);
                    game.server.raiding.0.omen_loaded = true;

                    lp.lv.sculk.index = Default::default();
                    lp.lv.sculk.index.insert((2, 64, 3));
                    lp.lv.sculk.known = [(2, 3)].into_iter().collect();
                    game.server.sculk.tracker = WardenSpawnTracker {
                        ticks_since_last_warning: 120,
                        warning_level: 2,
                        cooldown_ticks: 45,
                    };
                    game.server.sculk.tables.built = true;
                    game.server.sculk.known_revision = Some(99);
                    game.server.sculk.falling_items = [101].into_iter().collect();
                    game.server.sculk.damaged = [(14, 500)].into_iter().collect();
                    lp.pl.sculk_last_health = Some(18.5);
                    game.server.sculk.actor = Some(Who::Player);
                    game.server.sculk.ticks = 77;
                    game.server.sculk.tracker_loaded = true;
                    game.server.sculk.listeners = vec![3, 5];

                    // Populate parked (Overworld) per-level bundles.
                    let shulker_ow = Shulker {
                        open_count: 1,
                        status: ShulkerStatus::Opened,
                        progress: 1.0,
                        progress_old: 1.0,
                    };
                    let bell_ow = Bell {
                        ticks: 5,
                        shaking: false,
                        click_direction: None,
                        last_ring_timestamp: 200,
                        nearby: None,
                        resonating: false,
                        resonation_ticks: 0,
                    };
                    let gateway_ow = EndGateway {
                        age: 40,
                        teleport_cooldown: 8,
                    };
                    let mut conduit_ow = ConduitServer::default();
                    conduit_ow.target = Some(88);
                    let mut raids_ow = Raids::default();
                    raids_ow.next_id = 5;
                    let (id_ow, _) = raids_ow.create_or_extend([-30, 70, 40], 3, Some(2), 22);
                    raids_ow.tick = 222;
                    let nbt_ow = raids_ow.to_nbt();
                    {
                        let parked = game.server.levels.0.parked_mut(Dim::Overworld).unwrap();
                        parked.server.creaking.scanned = [(-1, -2)].into_iter().collect();
                        parked.server.creaking.unscanned = [(-3, -4)].into_iter().collect();
                        parked.server.creaking.revision = Some(202);
                        parked.lv.end = EndLevelState::new(Some(terrain_ow.clone()));
                        parked.server.portal_states.entities = [(
                            202,
                            PortalState {
                                cooldown: 33,
                                process: None,
                            },
                        )]
                        .into_iter()
                        .collect();
                        parked.server.anims.shulkers =
                            [([-1, -2, -3], shulker_ow.clone())].into_iter().collect();
                        parked.server.anims.bells =
                            [([-4, -5, -6], bell_ow.clone())].into_iter().collect();
                        parked.server.anims.gateway_servers =
                            [([-7, -8, -9], gateway_ow)].into_iter().collect();
                        parked.server.anims.conduit_servers =
                            [([-10, -11, -12], conduit_ow)].into_iter().collect();
                        parked.server.raiding.raids = raids_ow;
                        parked.server.raiding.loaded = Some(Dim::Overworld);
                        parked.server.raiding.unseeded = Some(vec![(id_ow, 2)]);
                        parked.server.raiding.bar_hurts = [(id_ow, 66)].into_iter().collect();
                        parked.server.raiding.homes =
                            [(id_ow, (222, Arc::new(vec![[-5, 64, -6]])))]
                                .into_iter()
                                .collect();
                        parked.server.sculk.index = Default::default();
                        parked.server.sculk.index.insert((-4, 70, -5));
                        parked.server.sculk.known = [(-4, -5)].into_iter().collect();
                    }

                    let check_siblings =
                        |g: &crate::game::ServerGame<'_>,
                         lp: &crate::game::server_side::ServerTurn| {
                            assert_eq!(g.server.creaking.hearts, vec![false, true, true]);
                            assert_eq!(g.common.end.gateway_cooldown, 19);
                            assert_eq!(g.common.end.gateways.len(), 1);
                            let mut gw = g.common.end.gateways[&9];
                            assert_eq!(
                                gw.travel_with_delay(true, 23),
                                Some(BlockPos::new(2, 64, 3))
                            );
                            assert_eq!(g.common.end.areas, vec![(7, 8)]);
                            assert_eq!(g.common.end.tickets, vec![((9, 10), 40)]);
                            assert_eq!(g.common.end.arrivals.len(), 1);
                            assert_eq!(g.common.end.eyes.len(), 1);
                            assert_eq!(g.common.end.eyes[0].id, 55);
                            assert_eq!(g.common.end.flash.x_angle, 11.0);
                            assert_eq!(g.common.end.flash.y_angle, 22.0);
                            assert_eq!(g.common.end.flash.intensity(0.5), expected_flash_intensity);
                            assert_eq!(g.server.portals.before.len(), 1);
                            assert_eq!(
                                g.server.portals.before.get(&11),
                                Some(&Vec3::new(1.0, 2.0, 3.0))
                            );
                            assert_eq!(
                                g.server.portals.carrying,
                                vec![(Dim::Nether, 12, BlockPos::new(3, 65, 4))]
                            );
                            assert_eq!(
                                g.server.portals.carried_motion.get(&12),
                                Some(&Vec3::new(0.1, 0.2, 0.3))
                            );
                            assert_eq!(g.server.portals.carried_cooldown.get(&12), Some(&7));
                            assert_eq!(
                                g.server.portals.carried_at.get(&12),
                                Some(&Vec3::new(3.5, 65.0, 4.5))
                            );
                            assert!(g.server.portals.loaded && g.server.portals.dirty);
                            assert_eq!(g.server.be_anims.kinds, expected_kinds);
                            assert_eq!(g.server.raiding.0.patrol.next_tick, 777);
                            assert!(g.server.raiding.0.siege.tonight);
                            assert_eq!(g.server.raiding.0.siege.zombies_to_spawn, 9);
                            assert_eq!(g.server.raiding.0.omen_position, Some([5, 65, 6]));
                            assert!(g.server.raiding.0.omen_loaded);
                            assert_eq!(g.server.sculk.tracker.warning_level, 2);
                            assert!(g.server.sculk.tables.built);
                            assert_eq!(g.server.sculk.known_revision, Some(99));
                            assert!(g.server.sculk.falling_items.contains(&101));
                            assert_eq!(g.server.sculk.damaged.get(&14), Some(&500));
                            assert_eq!(lp.pl.sculk_last_health, Some(18.5));
                            assert_eq!(g.server.sculk.actor, Some(Who::Player));
                            assert_eq!(g.server.sculk.ticks, 77);
                            assert!(g.server.sculk.tracker_loaded);
                            assert_eq!(g.server.sculk.listeners, vec![3, 5]);
                        };

                    // First transition: Nether -> Overworld through production enter_level / swap_level.
                    game.enter_level(lp, Dim::Overworld).unwrap();
                    assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                    check_siblings(game, lp);

                    assert_eq!(lp.lv.creaking.scanned.len(), 1);
                    assert!(lp.lv.creaking.scanned.contains(&(-1, -2)));
                    assert_eq!(lp.lv.creaking.unscanned.len(), 1);
                    assert!(lp.lv.creaking.unscanned.contains(&(-3, -4)));
                    assert_eq!(lp.lv.creaking.revision, Some(202));
                    assert!(Arc::ptr_eq(
                        &lp.common.lv.end.locator().unwrap(),
                        &terrain_ow
                    ));
                    assert_eq!(lp.lv.portal_states.entities.len(), 1);
                    assert_eq!(lp.lv.portal_states.entities[&202].cooldown, 33);
                    assert!(lp.lv.portal_states.entities[&202].process.is_none());
                    assert_eq!(lp.lv.anims.shulkers.len(), 1);
                    assert_eq!(lp.lv.anims.shulkers[&[-1, -2, -3]], shulker_ow);
                    assert_eq!(lp.lv.anims.bells.len(), 1);
                    assert_eq!(lp.lv.anims.bells[&[-4, -5, -6]], bell_ow);
                    assert_eq!(lp.lv.anims.gateway_servers.len(), 1);
                    assert_eq!(lp.lv.anims.gateway_servers[&[-7, -8, -9]], gateway_ow);
                    assert_eq!(lp.lv.anims.conduit_servers.len(), 1);
                    assert_eq!(
                        lp.lv.anims.conduit_servers[&[-10, -11, -12]].target,
                        Some(88)
                    );
                    assert_eq!(lp.lv.raiding.raids.to_nbt(), nbt_ow);
                    assert_eq!(lp.lv.raiding.loaded, Some(Dim::Overworld));
                    assert_eq!(lp.lv.raiding.unseeded.as_deref(), Some(&[(id_ow, 2)][..]));
                    assert_eq!(lp.lv.raiding.bar_hurts.len(), 1);
                    assert_eq!(lp.lv.raiding.bar_hurts.get(&id_ow), Some(&66));
                    assert_eq!(lp.lv.raiding.homes.len(), 1);
                    assert_eq!(lp.lv.raiding.homes[&id_ow].0, 222);
                    assert_eq!(lp.lv.raiding.homes[&id_ow].1.as_slice(), &[[-5, 64, -6]]);
                    assert_eq!(lp.lv.sculk.index.order, vec![(-4, 70, -5)]);
                    assert_eq!(lp.lv.sculk.known.len(), 1);
                    assert!(lp.lv.sculk.known.contains(&(-4, -5)));
                    assert_eq!(
                        lp.lv
                            .chunk_ticking
                            .tickets
                            .portal_tickets()
                            .iter()
                            .map(|t| t.chunk)
                            .collect::<Vec<_>>(),
                        vec![(-2, -3)]
                    );
                    assert_eq!(
                        lp.lv
                            .chunk_ticking
                            .tickets
                            .spawn_areas()
                            .map(|(c, _)| c)
                            .collect::<Vec<_>>(),
                        vec![(-4, -5)]
                    );
                    let ow_after_first = built_mask(
                        &mut lp.lv.chunk_ticking.random_tick_sections,
                        (-7, -8),
                        &chunk_ow,
                        game.common.res.facts(),
                        game.common.res.behaviours(),
                    );
                    assert!(Rc::ptr_eq(&ow_after_first, &mask_ow));
                    assert_eq!(lp.lv.knot_state.knot_ids.get(&[-1, 70, -2]), Some(&402));
                    assert_eq!(lp.lv.knot_state.knot_ids.len(), 1);
                    assert_eq!(lp.lv.knot_state.broken_knots, vec![[-3, 71, -4]]);
                    assert_eq!(lp.lv.knot_state.broken_knots.as_ptr(), ow_broken_ptr);
                    assert_eq!(lp.lv.lan_queues.block_events, vec![([-5, 72, -6], 4, 5, 6)]);
                    assert_eq!(lp.lv.lan_queues.block_events.as_ptr(), ow_block_events_ptr);
                    assert_eq!(lp.lv.lan_queues.entity_events, vec![(602, 7)]);
                    assert_eq!(
                        lp.lv.lan_queues.entity_events.as_ptr(),
                        ow_entity_events_ptr
                    );
                    assert_eq!(lp.lv.lan_queues.critical_hits, vec![(None, 602, false)]);
                    assert_eq!(lp.lv.lan_queues.critical_hits.as_ptr(), ow_crit_ptr);

                    {
                        let parked_n = game.server.levels.0.parked(Dim::Nether).unwrap();
                        assert_eq!(parked_n.server.creaking.scanned.len(), 1);
                        assert!(parked_n.server.creaking.scanned.contains(&(10, 11)));
                        assert_eq!(parked_n.server.creaking.unscanned.len(), 1);
                        assert!(parked_n.server.creaking.unscanned.contains(&(12, 13)));
                        assert_eq!(parked_n.server.creaking.revision, Some(101));
                        assert!(Arc::ptr_eq(
                            &parked_n.lv.end.locator().unwrap(),
                            &terrain_nether
                        ));
                        assert!(
                            game.server
                                .levels
                                .0
                                .parked_terrains()
                                .any(|t| Arc::ptr_eq(&t, &terrain_nether))
                        );
                        assert_eq!(parked_n.server.portal_states.entities.len(), 1);
                        let ps_n = &parked_n.server.portal_states.entities[&101];
                        assert_eq!(ps_n.cooldown, 250);
                        assert_eq!(
                            ps_n.process.as_ref().map(|p| p.entry),
                            Some(BlockPos::new(1, 64, 2))
                        );
                        assert_eq!(parked_n.server.anims.shulkers.len(), 1);
                        assert_eq!(parked_n.server.anims.shulkers[&[1, 2, 3]], shulker_n);
                        assert_eq!(parked_n.server.anims.bells.len(), 1);
                        assert_eq!(parked_n.server.anims.bells[&[4, 5, 6]], bell_n);
                        assert_eq!(parked_n.server.anims.gateway_servers.len(), 1);
                        assert_eq!(parked_n.server.anims.gateway_servers[&[7, 8, 9]], gateway_n);
                        assert_eq!(parked_n.server.anims.conduit_servers.len(), 1);
                        assert_eq!(
                            parked_n.server.anims.conduit_servers[&[10, 11, 12]].target,
                            Some(77)
                        );
                        assert_eq!(parked_n.server.raiding.raids.to_nbt(), nbt_n);
                        assert_eq!(parked_n.server.raiding.loaded, Some(Dim::Nether));
                        assert_eq!(
                            parked_n.server.raiding.unseeded.as_deref(),
                            Some(&[(id_n, 1)][..])
                        );
                        assert_eq!(parked_n.server.raiding.bar_hurts.len(), 1);
                        assert_eq!(parked_n.server.raiding.bar_hurts.get(&id_n), Some(&44));
                        assert_eq!(parked_n.server.raiding.homes.len(), 1);
                        assert_eq!(parked_n.server.raiding.homes[&id_n].0, 111);
                        assert_eq!(
                            parked_n.server.raiding.homes[&id_n].1.as_slice(),
                            &[[1, 64, 2]]
                        );
                        assert_eq!(parked_n.server.sculk.index.order, vec![(2, 64, 3)]);
                        assert_eq!(parked_n.server.sculk.known.len(), 1);
                        assert!(parked_n.server.sculk.known.contains(&(2, 3)));
                        assert_eq!(
                            parked_n
                                .server
                                .chunk_ticking
                                .tickets
                                .portal_tickets()
                                .iter()
                                .map(|t| t.chunk)
                                .collect::<Vec<_>>(),
                            vec![(6, 7)]
                        );
                        assert_eq!(
                            parked_n
                                .server
                                .chunk_ticking
                                .tickets
                                .spawn_areas()
                                .map(|(c, _)| c)
                                .collect::<Vec<_>>(),
                            vec![(8, 9)]
                        );
                        assert_eq!(
                            parked_n.server.knot_state.knot_ids.get(&[1, 64, 2]),
                            Some(&301)
                        );
                        assert_eq!(parked_n.server.knot_state.knot_ids.len(), 1);
                        assert_eq!(parked_n.server.knot_state.broken_knots, vec![[3, 65, 4]]);
                        assert_eq!(
                            parked_n.server.knot_state.broken_knots.as_ptr(),
                            n_broken_ptr
                        );
                        assert_eq!(
                            parked_n.server.lan_queues.block_events,
                            vec![([5, 66, 6], 1, 2, 3)]
                        );
                        assert_eq!(
                            parked_n.server.lan_queues.block_events.as_ptr(),
                            n_block_events_ptr
                        );
                        assert_eq!(parked_n.server.lan_queues.entity_events, vec![(501, 2)]);
                        assert_eq!(
                            parked_n.server.lan_queues.entity_events.as_ptr(),
                            n_entity_events_ptr
                        );
                        assert_eq!(
                            parked_n.server.lan_queues.critical_hits,
                            vec![(Some(9), 501, true)]
                        );
                        assert_eq!(
                            parked_n.server.lan_queues.critical_hits.as_ptr(),
                            n_crit_ptr
                        );
                    }

                    // Return transition: Overworld -> Nether restores both sides completely.
                    game.enter_level(lp, Dim::Nether).unwrap();
                    assert_eq!(lp.common.lv.dim(), Dim::Nether);
                    check_siblings(game, lp);

                    assert_eq!(lp.lv.creaking.scanned.len(), 1);
                    assert!(lp.lv.creaking.scanned.contains(&(10, 11)));
                    assert_eq!(lp.lv.creaking.unscanned.len(), 1);
                    assert!(lp.lv.creaking.unscanned.contains(&(12, 13)));
                    assert_eq!(lp.lv.creaking.revision, Some(101));
                    assert!(Arc::ptr_eq(
                        &lp.common.lv.end.locator().unwrap(),
                        &terrain_nether
                    ));
                    assert_eq!(lp.lv.portal_states.entities.len(), 1);
                    let ps_n = &lp.lv.portal_states.entities[&101];
                    assert_eq!(ps_n.cooldown, 250);
                    assert_eq!(
                        ps_n.process.as_ref().map(|p| p.entry),
                        Some(BlockPos::new(1, 64, 2))
                    );
                    assert_eq!(lp.lv.anims.shulkers.len(), 1);
                    assert_eq!(lp.lv.anims.shulkers[&[1, 2, 3]], shulker_n);
                    assert_eq!(lp.lv.anims.bells.len(), 1);
                    assert_eq!(lp.lv.anims.bells[&[4, 5, 6]], bell_n);
                    assert_eq!(lp.lv.anims.gateway_servers.len(), 1);
                    assert_eq!(lp.lv.anims.gateway_servers[&[7, 8, 9]], gateway_n);
                    assert_eq!(lp.lv.anims.conduit_servers.len(), 1);
                    assert_eq!(lp.lv.anims.conduit_servers[&[10, 11, 12]].target, Some(77));
                    assert_eq!(lp.lv.raiding.raids.to_nbt(), nbt_n);
                    assert_eq!(lp.lv.raiding.loaded, Some(Dim::Nether));
                    assert_eq!(lp.lv.raiding.unseeded.as_deref(), Some(&[(id_n, 1)][..]));
                    assert_eq!(lp.lv.raiding.bar_hurts.len(), 1);
                    assert_eq!(lp.lv.raiding.bar_hurts.get(&id_n), Some(&44));
                    assert_eq!(lp.lv.raiding.homes.len(), 1);
                    assert_eq!(lp.lv.raiding.homes[&id_n].0, 111);
                    assert_eq!(lp.lv.raiding.homes[&id_n].1.as_slice(), &[[1, 64, 2]]);
                    assert_eq!(lp.lv.sculk.index.order, vec![(2, 64, 3)]);
                    assert_eq!(lp.lv.sculk.known.len(), 1);
                    assert!(lp.lv.sculk.known.contains(&(2, 3)));
                    assert_eq!(
                        lp.lv
                            .chunk_ticking
                            .tickets
                            .portal_tickets()
                            .iter()
                            .map(|t| t.chunk)
                            .collect::<Vec<_>>(),
                        vec![(6, 7)]
                    );
                    assert_eq!(
                        lp.lv
                            .chunk_ticking
                            .tickets
                            .spawn_areas()
                            .map(|(c, _)| c)
                            .collect::<Vec<_>>(),
                        vec![(8, 9)]
                    );
                    let n_after_return = built_mask(
                        &mut lp.lv.chunk_ticking.random_tick_sections,
                        (3, 4),
                        &chunk_n,
                        game.common.res.facts(),
                        game.common.res.behaviours(),
                    );
                    assert!(Rc::ptr_eq(&n_after_return, &mask_n));
                    assert_eq!(lp.lv.knot_state.knot_ids.get(&[1, 64, 2]), Some(&301));
                    assert_eq!(lp.lv.knot_state.knot_ids.len(), 1);
                    assert_eq!(lp.lv.knot_state.broken_knots, vec![[3, 65, 4]]);
                    assert_eq!(lp.lv.knot_state.broken_knots.as_ptr(), n_broken_ptr);
                    assert_eq!(lp.lv.lan_queues.block_events, vec![([5, 66, 6], 1, 2, 3)]);
                    assert_eq!(lp.lv.lan_queues.block_events.as_ptr(), n_block_events_ptr);
                    assert_eq!(lp.lv.lan_queues.entity_events, vec![(501, 2)]);
                    assert_eq!(lp.lv.lan_queues.entity_events.as_ptr(), n_entity_events_ptr);
                    assert_eq!(lp.lv.lan_queues.critical_hits, vec![(Some(9), 501, true)]);
                    assert_eq!(lp.lv.lan_queues.critical_hits.as_ptr(), n_crit_ptr);

                    let parked_ow = game.server.levels.0.parked(Dim::Overworld).unwrap();
                    assert_eq!(parked_ow.server.creaking.scanned.len(), 1);
                    assert!(parked_ow.server.creaking.scanned.contains(&(-1, -2)));
                    assert_eq!(parked_ow.server.creaking.unscanned.len(), 1);
                    assert!(parked_ow.server.creaking.unscanned.contains(&(-3, -4)));
                    assert_eq!(parked_ow.server.creaking.revision, Some(202));
                    assert!(Arc::ptr_eq(
                        &parked_ow.lv.end.locator().unwrap(),
                        &terrain_ow
                    ));
                    assert_eq!(parked_ow.server.portal_states.entities.len(), 1);
                    assert_eq!(parked_ow.server.portal_states.entities[&202].cooldown, 33);
                    assert!(
                        parked_ow.server.portal_states.entities[&202]
                            .process
                            .is_none()
                    );
                    assert_eq!(parked_ow.server.anims.shulkers.len(), 1);
                    assert_eq!(parked_ow.server.anims.shulkers[&[-1, -2, -3]], shulker_ow);
                    assert_eq!(parked_ow.server.anims.bells.len(), 1);
                    assert_eq!(parked_ow.server.anims.bells[&[-4, -5, -6]], bell_ow);
                    assert_eq!(parked_ow.server.anims.gateway_servers.len(), 1);
                    assert_eq!(
                        parked_ow.server.anims.gateway_servers[&[-7, -8, -9]],
                        gateway_ow
                    );
                    assert_eq!(parked_ow.server.anims.conduit_servers.len(), 1);
                    assert_eq!(
                        parked_ow.server.anims.conduit_servers[&[-10, -11, -12]].target,
                        Some(88)
                    );
                    assert_eq!(parked_ow.server.raiding.raids.to_nbt(), nbt_ow);
                    assert_eq!(parked_ow.server.raiding.loaded, Some(Dim::Overworld));
                    assert_eq!(
                        parked_ow.server.raiding.unseeded.as_deref(),
                        Some(&[(id_ow, 2)][..])
                    );
                    assert_eq!(parked_ow.server.raiding.bar_hurts.len(), 1);
                    assert_eq!(parked_ow.server.raiding.bar_hurts.get(&id_ow), Some(&66));
                    assert_eq!(parked_ow.server.raiding.homes.len(), 1);
                    assert_eq!(parked_ow.server.raiding.homes[&id_ow].0, 222);
                    assert_eq!(
                        parked_ow.server.raiding.homes[&id_ow].1.as_slice(),
                        &[[-5, 64, -6]]
                    );
                    assert_eq!(parked_ow.server.sculk.index.order, vec![(-4, 70, -5)]);
                    assert_eq!(parked_ow.server.sculk.known.len(), 1);
                    assert!(parked_ow.server.sculk.known.contains(&(-4, -5)));
                    assert_eq!(
                        parked_ow
                            .server
                            .chunk_ticking
                            .tickets
                            .portal_tickets()
                            .iter()
                            .map(|t| t.chunk)
                            .collect::<Vec<_>>(),
                        vec![(-2, -3)]
                    );
                    assert_eq!(
                        parked_ow
                            .server
                            .chunk_ticking
                            .tickets
                            .spawn_areas()
                            .map(|(c, _)| c)
                            .collect::<Vec<_>>(),
                        vec![(-4, -5)]
                    );
                    assert_eq!(
                        parked_ow.server.knot_state.knot_ids.get(&[-1, 70, -2]),
                        Some(&402)
                    );
                    assert_eq!(parked_ow.server.knot_state.knot_ids.len(), 1);
                    assert_eq!(parked_ow.server.knot_state.broken_knots, vec![[-3, 71, -4]]);
                    assert_eq!(
                        parked_ow.server.knot_state.broken_knots.as_ptr(),
                        ow_broken_ptr
                    );
                    assert_eq!(
                        parked_ow.server.lan_queues.block_events,
                        vec![([-5, 72, -6], 4, 5, 6)]
                    );
                    assert_eq!(
                        parked_ow.server.lan_queues.block_events.as_ptr(),
                        ow_block_events_ptr
                    );
                    assert_eq!(parked_ow.server.lan_queues.entity_events, vec![(602, 7)]);
                    assert_eq!(
                        parked_ow.server.lan_queues.entity_events.as_ptr(),
                        ow_entity_events_ptr
                    );
                    assert_eq!(
                        parked_ow.server.lan_queues.critical_hits,
                        vec![(None, 602, false)]
                    );
                    assert_eq!(
                        parked_ow.server.lan_queues.critical_hits.as_ptr(),
                        ow_crit_ptr
                    );
                });
            });
        });
    }
}

#[cfg(test)]
mod departure_order_tests {
    use super::*;
    use crate::game::{
        native_entity_refs::tests::with_resident_game,
        nether_portal::{Arrival, Plan, TransferredArrivalState},
    };
    use sunrise_core::{geometry::Vec3, nbt::Tag, position::BlockPos};
    use sunrise_level::chunk::Chunk;

    #[test]
    #[ignore = "daily"]
    fn mounted_portal_arrival_lands_passenger_before_root_in_an_earlier_level() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let saves = tempfile::tempdir().unwrap();
                game.server.world_root = saves.path().to_owned();
                let earlier = lp.common.lv.dim();
                let layout = lp.common.lv.world.layout();
                for x in -1..=1 {
                    for z in -1..=1 {
                        lp.lv.streaming.insert_remote(
                            &mut lp.common.lv.world,
                            Chunk::with_layout(x, z, layout),
                        );
                    }
                }
                lp.common
                    .lv
                    .world
                    .loaded_entities
                    .push(((5, 5), vec![Tag::Int(17).into()]));
                game.enter_level(lp, Dim::End).unwrap();

                let boat = game.take_entity_id();
                let rider = game.take_entity_id();
                let at = Vec3::new(0.5, 64.0, 0.5);
                lp.common.lv.entities.boats.push(
                    sunrise_gameplay_common::game::boats_common::Boat::new(
                        boat,
                        "oak".into(),
                        at,
                        0.0,
                    ),
                );
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                let mut mob = Mob::new(rider, kind, at, 0.0);
                mob.extra.mount = Some(boat);
                mob.extra.passenger = true;
                lp.common.lv.entities.mobs.push(mob);
                let tag = game.vehicle_tree_nbt_for(lp, boat, true).unwrap();
                let state = game.capture_vehicle_tree_state(lp, boat).unwrap();
                game.remove_portal_vehicle_tree(lp, boat);
                game.server.portals.arrivals.push(Arrival {
                    plan: Plan::end_portal(Dim::End, earlier, BlockPos::new(0, 64, 0), 1.0, 1.0),
                    tag,
                    tnt_used_portal: false,
                    transferred: Some(TransferredArrivalState::VehicleTree(state)),
                });
                assert!(!game.land_arrivals_in_earlier_levels(lp, &[]));
                assert_eq!(game.server.portals.arrivals.len(), 1);

                assert!(game.land_arrivals_in_earlier_levels(lp, &[earlier]));

                assert_eq!(lp.common.lv.dim(), earlier);
                assert!(game.server.portals.arrivals.is_empty());
                assert_eq!(lp.common.lv.world.loaded_entities.len(), 1);
                assert_eq!(lp.common.lv.world.loaded_entities[0].0, (5, 5));
                assert_eq!(
                    (
                        lp.common.lv.entities.boats.len(),
                        lp.common.lv.entities.mobs.len()
                    ),
                    (1, 1)
                );
                let boat = &lp.common.lv.entities.boats[0];
                let rider = &lp.common.lv.entities.mobs[0];
                assert_eq!(rider.extra.mount, Some(boat.core.id));
                assert!(rider.core.join < boat.core.join);
                assert!(rider.core.id < boat.core.id);
            });
        });
    }
}
