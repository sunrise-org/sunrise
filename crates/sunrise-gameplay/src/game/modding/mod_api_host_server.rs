use super::mod_api_host::world_attachments;
use crate::game::ServerGame;
use mod_api::AttachmentAccess;
use sunrise_mod_runtime::attachments::{ATTACHMENTS_KEY, AttachmentLevel, attachment_compound};

/// The entity families whose saved maps bind an owning lifetime
/// (`bind_saved_entity_attachments`), so a first store publishes index rows for them.
///
/// Every other family stays unindexed on a first store until its saved binding lands: the value
/// is kept and saved, but no query visits it. Cushions, hooks, TNT, fangs, crystals, falling
/// blocks, rockets, tridents, spawners, area-effect clouds, fence knots, the dragon itself and
/// `Other` (markers, displays) are unindexed today (#995).
fn saved_binding_target(target: super::commands::Target) -> bool {
    use super::commands::Target;
    matches!(
        target,
        Target::Mob(_)
            | Target::Item(_)
            | Target::Orb(_)
            | Target::Projectile(_)
            | Target::Stand(_)
            | Target::Frame(_)
            | Target::Painting(_)
            | Target::Boat(_)
            | Target::Cart(_)
            | Target::DragonPart(_)
            | Target::General(_)
    )
}

impl ServerGame<'_> {
    /// Attachment membership uses physical presence (except removed mobs), not the
    /// command resolver's pending-removal masks. Limit resolution to this level.
    pub fn attachment_entity_exists(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        use sunrise_sim::join_seq::residency::table::EntityLookup;
        matches!(
            self.resident_entities.table.borrow_mut().entity_lookup(
                &lp.common.lv.dim().key(),
                id,
                |at| {
                    use sunrise_sim::join_seq::residency::Kind;
                    match at.owner.kind {
                        Kind::Hook | Kind::Player => self
                            .locate_specialized_resident_owner(lp, at)
                            .map(|mut source| {
                                // Hooks were counted by physical presence, regardless of pending
                                // removals. Players were not, but must still validate their row.
                                source.value.1 = at.owner.kind == Kind::Hook;
                                source
                            }),
                        _ => self.locate_resident_attachment_owner(lp, at),
                    }
                }
            ),
            EntityLookup::Found {
                value: (_, true),
                ..
            }
        )
    }

    /// Object ownership for persistence cleanup, never a level-query membership set.
    #[cfg(test)]
    pub(in crate::game::server_side) fn retained_entity_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> std::collections::HashSet<u32> {
        let mut retained = self.live_entity_ids(lp);
        retained.extend(lp.common.lv.persist.off_level.keys().copied());
        retained
    }

    /// The attachments of entities that left the level, dropped: each tick
    /// while any entity has some. Only those entities are looked at, and
    /// nothing else of the entities' memory changes.
    pub fn prune_entity_attachments(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if self.common.entity_attachments.is_empty() {
            return;
        }
        let mut gone = Vec::new();
        for &id in self.common.entity_attachments.keys() {
            if lp.common.lv.persist.uuids.contains_key(&id)
                && !lp.common.lv.persist.off_level.contains_key(&id)
                && !self.attachment_entity_exists(lp, id)
            {
                gone.push(id);
            }
        }
        for id in gone {
            self.common
                .forget_entity_initialization(&mut lp.common, mod_api::Holder::Entity(id));
            self.common.entity_attachments.remove(&id);
        }
    }

    pub(in crate::game) fn native_authoritative(&self) -> bool {
        self.common.is_logical_server()
    }

    /// Access a holder's attachment map, to lend to a mod: a server's, whose
    /// synced changes are sent at the pass's end, or a client's copy of what
    /// its server synced.
    #[allow(dead_code)]
    pub(in crate::game::server_side) fn attachment_map<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
        access: AttachmentAccess,
    ) -> Result<&'a mut mod_api::Attachments, mod_api::AttachmentError> {
        self.side_attachment_map(lp, holder, access)
    }

    pub(in crate::game) fn attachment_map_read<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
    ) -> Result<Option<&'a mod_api::Attachments>, mod_api::AttachmentError> {
        if !self.native_authoritative() {
            return Err(mod_api::AttachmentError::MissingHolder);
        }
        match self.resolve_attachment_slot(lp, holder)? {
            LocalAttachmentSlot::Entity(id) => Ok(self.common.entity_attachments.get(&id)),
            LocalAttachmentSlot::ActingPlayer => Ok(Some(&lp.common.pl.player_attachments)),
            LocalAttachmentSlot::Guest(conn) => {
                let guests = &self
                    .server
                    .lan
                    .as_ref()
                    .ok_or(mod_api::AttachmentError::MissingHolder)?
                    .hub
                    .guests;
                let index = guests
                    .connection_index(conn)
                    .ok_or(mod_api::AttachmentError::MissingHolder)?;
                Ok(Some(&guests[index].attachments))
            }
            LocalAttachmentSlot::World => {
                super::mod_api_host::world_attachment_ref(&lp.common.lv.world, holder)
            }
        }
    }

    /// Runs `f` on the attachment store of the level a handle names, installed or parked; its writes journal under that level.
    pub(in crate::game) fn in_attachment_level(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level: AttachmentLevel<'_>,
        f: &mut dyn FnMut(&mut dyn mod_api::AttachmentStore),
    ) -> Result<bool, mod_api::AttachmentError> {
        use mod_api::AttachmentError::MissingHolder;
        let level = *level
            .downcast_ref::<mod_api::LevelRef>()
            .ok_or(MissingHolder)?;
        if !self.native_authoritative() {
            return Err(MissingHolder);
        }
        self.in_handle_level(lp, level, MissingHolder, MissingHolder, |g, lp| {
            f(&mut crate::game::server_side::ServerAt { g, lp });
            Ok(true)
        })
    }

    /// `attachment_map` without recording the holder for the sync. Inside a transaction, the
    /// map is kept as it was on its first access, so an abort puts it back.
    pub fn attachment_map_quiet<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
        access: AttachmentAccess,
    ) -> Result<&'a mut mod_api::Attachments, mod_api::AttachmentError> {
        if !self.native_authoritative() {
            return Err(mod_api::AttachmentError::MissingHolder);
        }
        self.journal_attachments(lp, holder);
        self.attachment_slot(lp, holder, access)
    }

    /// Bind first-store contents to their real owner, including writes made before
    /// insertion by EntityConstructing listeners. Never invent a temporary owner.
    pub fn bind_resident_entity_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Result<(), mod_api::AttachmentError> {
        use mod_api::AttachmentError;
        let id = std::num::NonZeroU32::new(id).ok_or(AttachmentError::MissingHolder)?;
        if matches!(
            self.with_resident_slot(lp, &lp.common.lv.dim().key(), id, |slot| slot.is_bound()),
            super::entity_residency::SlotAccess::Done(true)
        ) {
            return Ok(());
        }
        if !matches!(
            self.server_resident_entity(lp, id.get()),
            sunrise_sim::join_seq::residency::table::EntityLookup::Found {
                value,
                ..
            } if saved_binding_target(value)
        ) {
            return Ok(());
        }
        if !self.common.entity_attachments.contains_key(&id.get()) {
            return Ok(());
        }
        // Cleanup owns per-level UUID metadata, while attachment maps are global.
        // Record the actual part identity so its level alone retires its map.
        if self.level_dragon_part(lp, id.get()).is_some() {
            let uuid = self.uuid_for(lp, id.get());
            lp.common.lv.persist.uuids.insert(id.get(), uuid);
        }
        let level = self
            .level(lp, lp.common.lv.dim().id())
            .ok_or(AttachmentError::MissingHolder)?;
        let holder =
            mod_api::AttachmentHolder::Entity(mod_api::EntityRef::new(level.epoch(), id.get()));
        let index = self
            .common
            .attachment_indexes
            .entry(lp.common.lv.dim())
            .or_default()
            .clone();
        let mut map = self.common.entity_attachments.remove(&id.get()).unwrap();
        self.with_resident_slot(lp, &lp.common.lv.dim().key(), id, |slot| {
            if !slot.is_bound() {
                slot.bind(&mut map, &index, holder);
            }
        });
        self.common.entity_attachments.insert(id.get(), map);
        Ok(())
    }

    /// The exact parked player addressed by a holder, including before placement. Shared
    /// with the journal so rollback restores the map used by the attachment operation.
    pub(in crate::game) fn attachment_player_connection(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        uuid: u128,
    ) -> Option<u32> {
        let conn = self
            .common
            .entity_initialization
            .constructing_player_connection(uuid)
            .or_else(|| self.cloning_guest(uuid).map(|guest| guest.conn))
            .or_else(|| {
                let host = self.server.lan.as_ref()?;
                Some(host.hub.holder_guest(uuid, lp.common.lv.dim().id())?.conn)
            })?;
        (!self.server.players.conn_in_action(conn)).then_some(conn)
    }
}

enum LocalAttachmentSlot {
    Entity(u32),
    ActingPlayer,
    Guest(u32),
    World,
}

impl crate::game::ServerGame<'_> {
    /// Where `holder`'s attachment map lives now: an entity's by its object ID, a player's where
    /// their state is (swapped in for a guest's turn, or kept beside), the world's others.
    pub fn attachment_slot<'a>(
        &'a mut self,
        lp: &'a mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
        access: AttachmentAccess,
    ) -> Result<&'a mut mod_api::Attachments, mod_api::AttachmentError> {
        use mod_api::AttachmentError;
        match self.resolve_attachment_slot(lp, holder)? {
            LocalAttachmentSlot::Entity(id) => {
                if access == AttachmentAccess::Store {
                    if lp
                        .common
                        .lv
                        .persist
                        .removals
                        .contains(&super::commands::Target::Painting(id))
                    {
                        return Err(AttachmentError::MissingHolder);
                    }
                    if !self.common.entity_initialization.is_constructing(holder) {
                        self.common.entity_attachments.entry(id).or_default();
                        self.bind_resident_entity_attachments(lp, id)?;
                    }
                }
                Ok(self.common.entity_attachments.entry(id).or_default())
            }
            LocalAttachmentSlot::ActingPlayer => {
                if access == AttachmentAccess::Store
                    && let Some(conn) = self.server.players.actor_conn()
                {
                    self.bind_player_attachments(lp, conn, true);
                }
                Ok(&mut lp.common.pl.player_attachments)
            }
            LocalAttachmentSlot::Guest(conn) => {
                if access == AttachmentAccess::Store {
                    self.bind_player_attachments(lp, conn, true);
                }
                self.server
                    .lan
                    .as_mut()
                    .and_then(|host| host.hub.guests.attachments_mut(conn))
                    .map(|attachments| &mut **attachments)
                    .ok_or(AttachmentError::MissingHolder)
            }
            LocalAttachmentSlot::World => world_attachments(&mut lp.common.lv.world, holder),
        }
    }

    fn resolve_attachment_slot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        holder: mod_api::Holder,
    ) -> Result<LocalAttachmentSlot, mod_api::AttachmentError> {
        use mod_api::AttachmentError;
        if let mod_api::Holder::Entity(id) = holder {
            if !self.common.entity_initialization.is_constructing(holder) {
                use super::entity_residency::SlotAccess;
                use sunrise_sim::join_seq::residency::Kind;
                let id = std::num::NonZeroU32::new(id).ok_or(AttachmentError::MissingHolder)?;
                match self.with_resident_slot(lp, &lp.common.lv.dim().key(), id, |_| ()) {
                    SlotAccess::Done(()) => {}
                    SlotAccess::Taken => return Err(AttachmentError::HolderBusy),
                    SlotAccess::Missing => return Err(AttachmentError::MissingHolder),
                    SlotAccess::UnsupportedKind(kind) => {
                        let name = match kind {
                            Kind::Mob => "mob",
                            Kind::Item => "item",
                            Kind::Orb => "orb",
                            Kind::Projectile => "projectile",
                            Kind::Stand => "armorstand",
                            Kind::Frame => "itemframe",
                            Kind::Painting => "painting",
                            Kind::Boat => "boat",
                            Kind::Cart => "minecart",
                            Kind::Other => "other",
                            Kind::Fangs => "fangs",
                            Kind::Crystal => "crystal",
                            Kind::Dragon => "dragon",
                            Kind::Tnt => "tnt",
                            Kind::Falling => "falling",
                            Kind::Rocket => "rocket",
                            Kind::Trident => "trident",
                            Kind::Spawner => "spawner",
                            Kind::Cloud => "cloud",
                            Kind::Bolt => "bolt",
                            Kind::Cushion => "cushion",
                            Kind::Knot => "knot",
                            Kind::Player => "player",
                            Kind::Hook => "hook",
                            Kind::General => "general",
                            Kind::DragonPart => "dragonpart",
                        };
                        return Err(AttachmentError::UnsupportedHolder(name));
                    }
                }
            }
            if !self.common.entity_initialization.is_constructing(holder)
                && !self.attachment_entity_exists(lp, id)
            {
                return Err(AttachmentError::MissingHolder);
            }
            self.initialize_entity_on_access(lp, holder);
            attachment_compound(
                lp.common
                    .lv
                    .persist
                    .raw
                    .get(&id)
                    .and_then(|tag| tag.get(ATTACHMENTS_KEY)),
            )?;
            return Ok(LocalAttachmentSlot::Entity(id));
        }
        if let mod_api::Holder::Player(uuid) = holder {
            if self.server.players.actor_uuid() == Some(uuid) {
                return Ok(LocalAttachmentSlot::ActingPlayer);
            }
            let conn = self
                .attachment_player_connection(lp, uuid)
                .ok_or(AttachmentError::MissingHolder)?;
            if self.server.players.conn_in_action(conn) {
                return Err(AttachmentError::MissingHolder);
            }
            return Ok(LocalAttachmentSlot::Guest(conn));
        }
        Ok(LocalAttachmentSlot::World)
    }
}

use sunrise_gameplay_common::game::side_ops::modapi::ModapiSideGameExt as _;

use sunrise_gameplay_common::game::entity_initialization_common::EntityInitializationCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "daily"]
    fn prune_entity_attachments_walks_attachments_with_zero_alloc_when_none_pruned() {
        use crate::game::native_entity_refs::tests::with_resident_game;
        use sunrise_core::geometry::Vec3;
        use sunrise_gameplay_common::game::creatures::SpawnSite;
        use sunrise_gameplay_common::game::entity_memory::OffLevel;
        use sunrise_items::items::ItemStack;

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:stone", 1),
                    [2.5, 64.0, 2.5],
                    [0.0; 3],
                    20,
                );
                let live_item = lp.common.lv.entities.dropped.last().unwrap().core.id;
                let live_mob = game
                    .spawn_mob(
                        lp,
                        "minecraft:pig",
                        [4.5, 64.0, 4.5],
                        true,
                        SpawnSite::Plain,
                    )
                    .unwrap();
                let off_level_id = 900_001;
                let parked_dim_id = 900_002;
                let despawned_id = 900_003;

                lp.common.lv.persist.uuids.insert(live_item, [0, 0, 0, 1]);
                lp.common.lv.persist.uuids.insert(live_mob, [0, 0, 0, 2]);
                lp.common
                    .lv
                    .persist
                    .uuids
                    .insert(off_level_id, [0, 0, 0, 3]);
                lp.common.lv.persist.off_level.insert(
                    off_level_id,
                    OffLevel::Boat(sunrise_gameplay_common::game::boats_common::Boat::new(
                        off_level_id,
                        "oak".into(),
                        Vec3::ZERO,
                        0.0,
                    )),
                );
                for id in [live_item, live_mob, off_level_id, parked_dim_id] {
                    game.common.entity_attachments.entry(id).or_default();
                }

                // Warm the residency journal drain, then verify zero allocations when nothing is pruned.
                game.prune_entity_attachments(lp);
                let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
                    game.prune_entity_attachments(lp);
                });
                assert_eq!(allocs, 0);
                for id in [live_item, live_mob, off_level_id, parked_dim_id] {
                    assert!(game.common.entity_attachments.contains_key(&id));
                }

                // Add a despawned entity present in this level's UUID table and verify exact parity with retained_entity_ids.
                lp.common
                    .lv
                    .persist
                    .uuids
                    .insert(despawned_id, [0, 0, 0, 4]);
                game.common
                    .entity_attachments
                    .entry(despawned_id)
                    .or_default();
                let retained = game.retained_entity_ids(lp);
                assert!(retained.contains(&live_item));
                assert!(retained.contains(&live_mob));
                assert!(retained.contains(&off_level_id));
                assert!(!retained.contains(&despawned_id));

                game.prune_entity_attachments(lp);
                assert!(!game.common.entity_attachments.contains_key(&despawned_id));
                for id in [live_item, live_mob, off_level_id, parked_dim_id] {
                    assert!(game.common.entity_attachments.contains_key(&id));
                }
            });
        });
    }
}
