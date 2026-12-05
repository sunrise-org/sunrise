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
            LocalAttachmentSlot::ActingPlayer => Ok(self
                .server
                .players
                .installed_header()
                .map(|header| &*header.attachments)),
            LocalAttachmentSlot::Guest(conn) => {
                let host = self
                    .server
                    .lan
                    .as_ref()
                    .ok_or(mod_api::AttachmentError::MissingHolder)?;
                let key = crate::game::server_side::players::Players::key_of(host, conn)
                    .ok_or(mod_api::AttachmentError::MissingHolder)?;
                self.server
                    .players
                    .header(key)
                    .map(|header| Some(&*header.attachments))
                    .ok_or(mod_api::AttachmentError::MissingHolder)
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
                self.server
                    .players
                    .installed_header_mut()
                    .map(|header| &mut *header.attachments)
                    .ok_or(AttachmentError::MissingHolder)
            }
            LocalAttachmentSlot::Guest(conn) => {
                if access == AttachmentAccess::Store {
                    self.bind_player_attachments(lp, conn, true);
                }
                let host = self
                    .server
                    .lan
                    .as_ref()
                    .ok_or(AttachmentError::MissingHolder)?;
                self.server
                    .players
                    .guest_header_mut(host, conn)
                    .map(|header| &mut *header.attachments)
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
        use crate::game::{
            native_entity_refs::tests::{
                bind_local_player, prepare_entity_ticking_neighborhood, with_resident_game,
            },
            server_side::{lan::LanSettings, lan_actions_server::PlayerRecord},
        };
        use std::{
            collections::HashSet,
            sync::{
                Arc,
                atomic::{AtomicI32, AtomicUsize},
            },
        };
        use sunrise_core::{geometry::Vec3, nbt::parse_snbt, position::ChunkPos};
        use sunrise_gameplay_common::game::{
            Dim, FallingBlock,
            boats_common::Boat,
            creatures::SpawnSite,
            dragon_common::{Crystal, Dragon, dragon_part_id},
            entity_memory::OffLevel,
            fishing_common::Hook,
        };
        use sunrise_items::items::ItemStack;
        use sunrise_protocol::packets::configuration::ClientInformation;
        use sunrise_sim::{
            lan::{ActorIdentity, Joined, NetConfig, PlayerSender, guest::Guest, hub::HubConfig},
            motion::PlayerMotion,
        };

        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                // Park a real mob in the Nether so its entity ID and UUID live in a parked dimension.
                game.set_root_dim(lp, Dim::Nether).unwrap();
                assert_eq!(lp.common.lv.dim(), Dim::Nether);
                prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
                let parked_dim_mob = game
                    .spawn_mob(
                        lp,
                        "minecraft:pig",
                        [2.5, 64.0, 2.5],
                        true,
                        SpawnSite::Plain,
                    )
                    .unwrap();
                if !lp.common.lv.persist.uuids.contains_key(&parked_dim_mob) {
                    lp.common
                        .lv
                        .persist
                        .uuids
                        .insert(parked_dim_mob, [0, 0, 1, 1]);
                }
                game.set_root_dim(lp, Dim::Overworld).unwrap();
                assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                assert!(
                    game.parked_membership_sources(Dim::Nether)
                        .unwrap()
                        .entities
                        .mobs
                        .iter()
                        .any(|m| m.core.id == parked_dim_mob)
                );

                let pos = Vec3::new(1.5, 64.0, 1.5);
                let console_body = Box::new(PlayerMotion::new(game.common.motion, pos));
                game.with_console_body(lp, console_body, |game, lp| {
                    let local_player_id = game.take_entity_id();
                    bind_local_player(game, lp, local_player_id, 0x101);
                    let local_hook_id = game.take_entity_id();
                    game.install_fishing_hook(
                        lp,
                        Hook::remote(local_hook_id, pos, [10, 11, 12, 13]),
                    );

                    game.lan_host(
                        lp,
                        LanSettings {
                            port: 0,
                            guest_commands: false,
                            force_game_mode: false,
                        },
                        NetConfig {
                            listen: false,
                            announce: false,
                            ..NetConfig::lan(0, String::new(), 2)
                        },
                        HubConfig {
                            default_game_mode: 0,
                            guest_commands: false,
                            force_game_mode: false,
                            hardcore: false,
                            view_distance: 2,
                            simulation_distance: 2,
                            allow_flight: true,
                            seed: 0,
                            max_players: 4,
                            integrated: true,
                            levels: game.server.level_shapes.clone(),
                            level_seeds: game.server.levels.0.runtime.seeds(),
                        },
                    )
                    .unwrap();
                    let guest_id = game.take_entity_id();
                    let (tx, _rx) = std::sync::mpsc::channel();
                    let guest_conn = 16;
                    let guest_player = game
                        .server
                        .players
                        .allocate_with(
                            ActorIdentity {
                                conn: guest_conn,
                                uuid: 0x202,
                                entity_id: guest_id as i32,
                                fake: false,
                                name: "guest".into(),
                            },
                            PlayerRecord::for_guest(),
                        )
                        .expect("fresh guest slot");
                    game.server
                        .players
                        .get_mut(guest_player)
                        .expect("fresh guest record")
                        .body_parts()
                        .seed([2.5, 64.0, 2.5]);
                    let mut guest = Guest::new(
                        guest_player,
                        Joined {
                            conn: guest_conn,
                            uuid: 0x202,
                            name: "guest".to_owned(),
                            properties: Vec::new(),
                            info: ClientInformation::new(8),
                            brand: String::new(),
                            sender: PlayerSender::new(tx, Arc::new(AtomicUsize::new(0))),
                            latency: Arc::new(AtomicI32::new(0)),
                            address: "127.0.0.1:1".parse().unwrap(),
                            expected: false,
                        },
                        guest_id as i32,
                        [2.5, 64.0, 2.5],
                        10,
                    );
                    guest.placed = true;
                    let host = game.server.lan.as_mut().unwrap();
                    host.hub.guests.push(guest, &mut game.server.players);
                    game.reset_entity_residency(lp);

                    let guest_hook_id = game.take_entity_id();
                    game.with_player_swap(lp, guest_conn, Dim::Overworld, |game, lp| {
                        game.install_fishing_hook(
                            lp,
                            Hook::remote(guest_hook_id, pos, [20, 21, 22, 23]),
                        );
                    })
                    .unwrap();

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
                    let falling_id = game.take_entity_id();
                    lp.common.lv.entities.falling.push(FallingBlock {
                        size_answer: None,
                        attachment_lifetime: Default::default(),
                        rotation: [0.0; 2],
                        core: sunrise_sim::entity_core::EntityCore::new(
                            mod_api::__private::entity_types::FALLING_BLOCK,
                            falling_id,
                            pos,
                            Vec3::ZERO,
                        ),
                        state: lp.common.lv.world.air,
                        blocks_building: false,
                        start_pos: Default::default(),
                        previous: pos,
                        age: 0,
                        no_gravity: false,
                        portal: Default::default(),
                        drop_item: false,
                        fall_distance: 0.0,
                        ground: Default::default(),
                        fire_ticks: 0,
                        sync_velocity: false,
                        stuck: Vec3::ZERO,
                        damage: Default::default(),
                        saved: None,
                    });
                    let crystal_id = game.take_entity_id();
                    lp.common
                        .lv
                        .entities
                        .crystals
                        .push(Crystal::new(crystal_id, pos, false, 0));
                    let knot_id = game.tie_knot(lp, [3, 64, 3]);
                    let dragon_id = game.take_entity_id();
                    game.server.next_entity += 8;
                    let mut dragon = Dragon::new(pos, 0.0, 1);
                    dragon.id = dragon_id;
                    game.replace_resident_dragon(lp, dragon);
                    let dragon_part = dragon_part_id(dragon_id, 0);
                    let other_id = game
                        .load_other(
                            lp,
                            parse_snbt("{Pos:[1.5d,64.0d,1.5d]}").unwrap().0,
                            "minecraft:text_display",
                        )
                        .unwrap();
                    let off_level_id = game.take_entity_id();
                    lp.common.lv.persist.off_level.insert(
                        off_level_id,
                        OffLevel::Boat(Boat::new(off_level_id, Arc::from("oak"), Vec3::ZERO, 0.0)),
                    );

                    let overworld_retained = [
                        live_item,
                        live_mob,
                        falling_id,
                        crystal_id,
                        local_hook_id,
                        guest_hook_id,
                        knot_id,
                        dragon_id,
                        dragon_part,
                        other_id,
                        off_level_id,
                    ];
                    for (idx, &id) in overworld_retained.iter().enumerate() {
                        if !lp.common.lv.persist.uuids.contains_key(&id) {
                            lp.common
                                .lv
                                .persist
                                .uuids
                                .insert(id, [0, 0, 0, (idx + 1) as i32]);
                        }
                        game.common.entity_attachments.entry(id).or_default();
                    }
                    game.common
                        .entity_attachments
                        .entry(parked_dim_mob)
                        .or_default();

                    assert!(!lp.common.lv.persist.uuids.contains_key(&parked_dim_mob));
                    assert!(!game.attachment_entity_exists(lp, parked_dim_mob));
                    assert!(!game.attachment_entity_exists(lp, local_player_id));

                    // Warm the residency journal drain, then verify zero allocations when nothing is pruned.
                    let pre_uuids: HashSet<u32> =
                        lp.common.lv.persist.uuids.keys().copied().collect();
                    let retained = game.retained_entity_ids(lp);
                    let expected_warm: HashSet<u32> = game
                        .common
                        .entity_attachments
                        .keys()
                        .copied()
                        .filter(|id| !pre_uuids.contains(id) || retained.contains(id))
                        .collect();
                    game.prune_entity_attachments(lp);
                    let ((), allocs) = sunrise_threads::allocation_count::measure(|| {
                        game.prune_entity_attachments(lp);
                    });
                    assert_eq!(allocs, 0);
                    let actual_warm: HashSet<u32> =
                        game.common.entity_attachments.keys().copied().collect();
                    assert_eq!(actual_warm, expected_warm);
                    for id in overworld_retained {
                        assert!(actual_warm.contains(&id), "retained overworld holder {id}");
                    }
                    assert!(actual_warm.contains(&parked_dim_mob));

                    // Add a physically present removed mob and a despawned dropped item, then verify full key-set parity with the parent oracle.
                    let removed_mob_id = game
                        .spawn_mob(
                            lp,
                            "minecraft:pig",
                            [5.5, 64.0, 5.5],
                            true,
                            SpawnSite::Plain,
                        )
                        .unwrap();
                    let removed_mob_idx = lp
                        .common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .position(|m| m.core.id == removed_mob_id)
                        .unwrap();
                    lp.common.lv.entities.mobs[removed_mob_idx].removed = true;
                    if !lp.common.lv.persist.uuids.contains_key(&removed_mob_id) {
                        lp.common
                            .lv
                            .persist
                            .uuids
                            .insert(removed_mob_id, [0, 0, 2, 1]);
                    }
                    game.common
                        .entity_attachments
                        .entry(removed_mob_id)
                        .or_default();

                    game.spawn_item(
                        lp,
                        ItemStack::new("minecraft:dirt", 1),
                        [6.5, 64.0, 6.5],
                        [0.0; 3],
                        20,
                    );
                    let despawned_idx = lp.common.lv.entities.dropped.len() - 1;
                    let despawned_item_id = lp.common.lv.entities.dropped[despawned_idx].core.id;
                    if !lp.common.lv.persist.uuids.contains_key(&despawned_item_id) {
                        lp.common
                            .lv
                            .persist
                            .uuids
                            .insert(despawned_item_id, [0, 0, 2, 2]);
                    }
                    game.common
                        .entity_attachments
                        .entry(despawned_item_id)
                        .or_default();
                    game.remove_dropped(lp, despawned_idx);

                    assert!(
                        lp.common
                            .lv
                            .entities
                            .mobs
                            .iter()
                            .any(|m| m.core.id == removed_mob_id && m.removed)
                    );
                    assert!(
                        !lp.common
                            .lv
                            .entities
                            .dropped
                            .iter()
                            .any(|d| d.core.id == despawned_item_id)
                    );
                    assert!(lp.common.lv.persist.uuids.contains_key(&despawned_item_id));

                    let pre_uuids: HashSet<u32> =
                        lp.common.lv.persist.uuids.keys().copied().collect();
                    let retained = game.retained_entity_ids(lp);
                    let expected_survivors: HashSet<u32> = game
                        .common
                        .entity_attachments
                        .keys()
                        .copied()
                        .filter(|id| !pre_uuids.contains(id) || retained.contains(id))
                        .collect();
                    assert!(!expected_survivors.contains(&removed_mob_id));
                    assert!(!expected_survivors.contains(&despawned_item_id));
                    assert!(expected_survivors.contains(&parked_dim_mob));
                    for id in overworld_retained {
                        assert!(retained.contains(&id), "oracle retained {id}");
                        assert!(expected_survivors.contains(&id), "oracle survived {id}");
                    }

                    game.prune_entity_attachments(lp);
                    let actual_survivors: HashSet<u32> =
                        game.common.entity_attachments.keys().copied().collect();
                    assert_eq!(actual_survivors, expected_survivors);

                    // After pruning settled, a repeated call with nothing to prune still allocates nothing.
                    let ((), post_prune_allocs) =
                        sunrise_threads::allocation_count::measure(|| {
                            game.prune_entity_attachments(lp);
                        });
                    assert_eq!(post_prune_allocs, 0);
                });
            });
        });
    }
}
