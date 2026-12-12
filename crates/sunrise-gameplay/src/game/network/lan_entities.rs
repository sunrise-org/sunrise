//! The entities beyond mobs and items that a server tracks to its clients, and who rides what.
use crate::game::ServerGame;
use crate::game::server_side::players::ServerPlayersRef;
use mod_api::EntityId;
use sunrise_gameplay_common::game::minecarts::MinecartRailGameExt as _;
use sunrise_sim::{
    lan::{
        PlayerBodies as _, PlayerKey,
        entity::{EntityState, Riding, States},
        player_record::PlayerBody,
        track::{entity_has_dirty_data, entity_pairing_snapshot, pack_entity_dirty},
    },
    store::{
        base::{BaseFlags, EntityBase},
        classes_generated::kind_spec,
        entity_store::EntityStore,
        family::Family,
        key::EntityKey,
        occupant::ServerOccupant,
    },
};

#[inline(always)]
pub(in crate::game::server_side) fn candidate_entity_id(next: u32) -> u32 {
    next + 1
}

#[inline(always)]
pub(in crate::game::server_side) fn advance_entity_id_counter(next: &mut u32) {
    *next += 1;
}

#[inline(always)]
pub(in crate::game::server_side) fn commit_next_entity_id(next: &mut u32) -> u32 {
    advance_entity_id_counter(next);
    *next
}

#[inline(always)]
pub(in crate::game::server_side) fn commit_decoded_entity_id(next: &mut u32, decoded_id: u32) {
    *next = decoded_id;
}

impl ServerGame<'_> {
    /// `Entity.nextEntityId`: the id a new entity takes from the one counter.
    pub fn take_entity_id(&mut self) -> u32 {
        commit_next_entity_id(&mut self.server.next_entity)
    }

    /// Whether the id counter is within [`ENTITY_ID_HEADROOM`] of the end, named once in the log.
    pub(in crate::game) fn entity_ids_exhausted(&mut self) -> bool {
        let exhausted = self.server.next_entity >= u32::MAX - ENTITY_ID_HEADROOM;
        if exhausted && !self.common.native_lifecycle.ids_exhausted_told {
            self.common.native_lifecycle.ids_exhausted_told = true;
            log::error!(
                "entity ids exhausted: {} of {} handed out; no entity spawns until the world reopens",
                self.server.next_entity,
                u32::MAX
            );
        }
        exhausted
    }
}

/// The ids kept back below `u32::MAX`: more than one tick hands out (a dragon takes nine).
pub(in crate::game) const ENTITY_ID_HEADROOM: u32 = 1 << 24;

fn base_state<'a>(
    out: &'a mut States,
    base: &EntityBase,
    custom_kind: Option<&str>,
) -> &'a mut EntityState {
    let (id, uuid) = (base.id.get() as i32, base.uuid_u128());
    let e = match custom_kind {
        Some(custom) => out.add_custom(id, uuid, base.kind, custom),
        None => out.add(id, uuid, base.kind),
    };
    let p = base.position();
    e.position = [p.x, p.y, p.z];
    e.yaw = base.yaw;
    e.pitch = base.pitch;
    e.velocity = [base.velocity.x, base.velocity.y, base.velocity.z];
    e.on_ground = base.flags.contains(BaseFlags::ON_GROUND);
    e
}

fn pack_synced(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
    tracked: bool,
    e: &mut EntityState,
) {
    let dirty = entity_has_dirty_data(store, key);
    if dirty {
        pack_entity_dirty(store, key, &mut e.dirty_meta);
    }
    if !tracked || dirty {
        e.pairing_meta = Some(entity_pairing_snapshot(store, key));
    }
}

impl ServerGame<'_> {
    /// The entities players started and stopped tracking, told to the mods in each player's order.
    pub(in crate::game::server_side) fn run_native_tracking(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let batches = match self.server.lan.as_mut() {
            Some(host) => std::mem::take(&mut host.hub.native_tracking),
            None => return,
        };
        let tell = self.common.is_logical_server();
        for mut batch in batches {
            // Packet order; the stops a respawn or a level change made without one come first.
            batch.events.sort_by_key(|e| e.at.unwrap_or(0));
            let mut held = std::mem::take(&mut batch.held).into_iter();
            let mut sent = 0;
            // Removals a captured sound still needs go out after it, from `lan_broadcast_effects`.
            let mut waiting = Vec::new();
            let mut after_sounds = Vec::new();
            for mut e in std::mem::take(&mut batch.events) {
                if let Some(at) = e.at.filter(|&at| at > sent) {
                    let part = held.by_ref().take(at - sent).collect();
                    waiting.extend(self.send_tracking_out(batch.conn, part));
                    sent = at;
                }
                if !e.start && waiting.contains(&e.entity) {
                    e.at = None;
                    after_sounds.push(e);
                } else if tell {
                    self.tell_tracking(lp, batch.player, &batch.name, &e);
                }
            }
            let _ = self.send_tracking_out(batch.conn, held.collect());
            if !after_sounds.is_empty()
                && let Some(host) = self.server.lan.as_mut()
            {
                host.hub
                    .tracking_after_sounds
                    .push(sunrise_sim::lan::hub::TrackingBatch {
                        events: after_sounds,
                        held: Vec::new(),
                        ..batch
                    });
            }
        }
    }

    /// The stops whose removal waited for a captured sound, told once it has been sent.
    pub(in crate::game::server_side) fn run_tracking_after_sounds(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        if host.hub.tracking_after_sounds.is_empty() {
            return;
        }
        let later = std::mem::take(&mut host.hub.tracking_after_sounds);
        host.hub.native_tracking.extend(later);
        self.run_native_tracking(lp);
    }

    fn send_tracking_out(&self, conn: u32, part: Vec<sunrise_sim::lan::Body>) -> Vec<i32> {
        match self.server.lan.as_ref() {
            Some(host) => host.hub.send_tracking_out(conn, part),
            None => Vec::new(),
        }
    }

    /// One start or stop of tracking, told to the mods.
    pub(in crate::game::server_side) fn tell_tracking(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        player: u128,
        name: &str,
        e: &sunrise_sim::lan::entity::TrackEvent,
    ) {
        let (id, kind) = (e.entity as u32, &*e.tracked.kind);
        if e.start {
            self.native_player_start_tracking(lp, player, name, id, e.tracked.uuid, kind);
        } else {
            self.native_player_stop_tracking(lp, player, name, id, e.tracked.uuid, kind);
        }
    }

    /// Who rides what (`Entity.getPassengers`): the players in their vehicles, then the store's seats.
    pub fn lan_riding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        guests: &[(u32, i32)],
        riding: &mut Riding,
    ) {
        riding.clear();
        // Players arrive in boarding order and take the leading seats.
        for &(vehicle, guest) in guests {
            riding.add(vehicle as i32, guest);
        }
        let store = &lp.common.lv.store;
        let graph = store.riding();
        let wire = |rider: ServerOccupant| match rider {
            ServerOccupant::Entity(key) => store.base(key).map(|base| base.id.get() as i32),
            ServerOccupant::Player(_) => None,
        };
        for (key, base) in store.iter_live_bases() {
            for &rider in graph.passengers_of(ServerOccupant::Entity(key)) {
                if let Some(rider) = wire(rider) {
                    riding.add(base.id.get() as i32, rider);
                }
            }
        }
        // Players carry passengers only when a mod seated a mob on one.
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let mut add_player_passengers = |body: PlayerBody, id: i32| {
            if store.player_body(body).is_none() {
                return;
            }
            for &rider in graph.passengers_of(ServerOccupant::Player(body)) {
                if let Some(rider) = wire(rider) {
                    riding.add(id, rider);
                }
            }
        };
        if let Some(id) = self
            .server
            .players
            .header(PlayerKey::CONSOLE)
            .map(|header| header.identity.entity_id)
            .filter(|&id| id != 0)
        {
            let body = self
                .server
                .levels
                .0
                .player_homes()
                .home(PlayerKey::CONSOLE)
                .filter(|home| home.level == store.instance())
                .map(|home| home.body)
                .or_else(|| {
                    (self.server.players.actor().is_none())
                        .then(|| lp.common.pl.player.current_guard())
                        .flatten()
                        .map(|guard| PlayerBody {
                            key: PlayerKey::CONSOLE,
                            guard,
                        })
                });
            if let Some(body) = body {
                add_player_passengers(body, id);
            }
        }
        for key in self
            .server
            .players
            .iter()
            .map(|(key, _)| key)
            .chain(self.server.players.actor())
        {
            if key == PlayerKey::CONSOLE {
                continue;
            }
            let Some(body) = players.current_player_body(key) else {
                continue;
            };
            let Some(id) = self
                .server
                .players
                .header(key)
                .map(|header| header.identity.entity_id)
            else {
                continue;
            };
            add_player_passengers(body, id);
        }
        self.tell_vehicle_players(riding);
    }

    /// The store's tracked entities beyond mobs, items and hooks, as guests track them.
    pub fn lan_object_states(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        out: &mut States,
        drain_minecart_steps: bool,
        after: u32,
    ) {
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let level = lp.lv.hub_level();
        let guests: Vec<(u128, i32)> = host
            .hub
            .guests
            .iter()
            .filter(|g| host.hub.here(level, g))
            .map(|g| (g.uuid, g.entity_id))
            .collect();
        let improvements = self.minecart_improvements();
        let tracked = |id: u32| {
            self.server
                .lan
                .as_ref()
                .is_some_and(|host| host.hub.tracks(level, id as i32))
        };
        let owner_data = |guest: Option<u32>, who: Option<sunrise_sim::mobs::Who>| match guest
            .and_then(|conn| {
                self.server
                    .lan
                    .as_ref()
                    .and_then(|host| host.hub.guest(conn))
            }) {
            Some(g) => g.entity_id,
            None => match who {
                Some(sunrise_sim::mobs::Who::Mob(id)) => id as i32,
                Some(sunrise_sim::mobs::Who::Player) | None => 0,
            },
        };
        let mut carts: Vec<(EntityKey, usize)> = Vec::new();
        let mut stands: Vec<(EntityKey, usize)> = Vec::new();
        let lv = &lp.common.lv;
        for (key, base) in lv.store.iter_live_bases() {
            let id = base.id.get();
            if id <= after || lv.bodies.general.contains(key) {
                continue;
            }
            let spec = kind_spec(base.kind);
            let family = spec.map_or(Family::Other, |spec| spec.family);
            if matches!(
                family,
                Family::Mob | Family::Item | Family::Orb | Family::Hook | Family::General
            ) {
                continue;
            }
            let custom = match family {
                Family::Other if spec.is_none() => {
                    lv.bodies.others.get(key).map(|o| o.kind.as_str())
                }
                _ => None,
            };
            let at = out.as_slice().len();
            let e = base_state(out, base, custom);
            pack_synced(&lv.store, key, tracked(id), e);
            match family {
                Family::Boat => {
                    e.leash = lv
                        .bodies
                        .boats
                        .get(key)
                        .and_then(|b| self.boat_leash_link(lp, b, &guests));
                }
                Family::Cart => {
                    if improvements {
                        e.minecart_steps = Some(Vec::new());
                        carts.push((key, at));
                    }
                }
                Family::ArmorStand => {
                    if let Some(a) = lv.bodies.armor_stands.get(key) {
                        e.head_yaw = a.head_yaw;
                        stands.push((key, at));
                    }
                }
                Family::ItemFrame => {
                    if let Some(f) = lv.bodies.item_frames.get(key) {
                        e.position = f.pos.map(f64::from);
                        e.pitch = match f.facing {
                            0 => 90.0,
                            1 => -90.0,
                            _ => 0.0,
                        };
                        e.yaw = match f.facing {
                            2 => 180.0,
                            4 => 90.0,
                            5 => 270.0,
                            _ => 0.0,
                        };
                        e.data = i32::from(f.facing);
                    }
                }
                Family::Painting => {
                    if let Some(p) = lv.bodies.paintings.get(key) {
                        e.position = p.pos.map(f64::from);
                        e.yaw = f32::from(p.facing & 3) * 90.0;
                        e.data = [3, 4, 2, 5][usize::from(p.facing & 3)];
                    }
                }
                Family::Knot => {
                    if let Some(k) = lv.bodies.knots.get(key) {
                        e.position = k.fence.map(f64::from);
                    }
                }
                Family::Projectile => {
                    if let Some(p) = lv.bodies.projectiles.get(key) {
                        e.needs_sync = p.needs_sync;
                        e.sync_velocity = p.sync_velocity;
                        e.acceleration = p.is_hurting().then_some(p.acceleration);
                        e.data = owner_data(p.guest, p.owner);
                    }
                }
                Family::Trident => {
                    if let Some(t) = lv.bodies.tridents.get(key) {
                        e.needs_sync = t.needs_sync;
                        e.data = owner_data(t.guest, Some(sunrise_sim::mobs::Who::Player));
                    }
                }
                Family::Falling => {
                    if let Some(f) = lv.bodies.falling.get(key) {
                        e.sync_velocity = f.sync_velocity;
                        e.data = f.state.0 as i32;
                    }
                }
                Family::Tnt => e.precise = e.on_ground,
                Family::Dragon => {
                    e.pitch = 0.0;
                    e.head_yaw = base.yaw;
                    e.stepped = true;
                }
                Family::Other => e.head_yaw = base.yaw,
                _ => {}
            }
        }
        self.collect_lan_general_states(lp, out, after);
        let lv = &mut lp.common.lv;
        for (key, at) in carts {
            if let Some(c) = lv.bodies.carts.get_mut(key) {
                // Joining another dimension only takes a spawn snapshot; its tracking tick owns the steps.
                if drain_minecart_steps {
                    out.as_mut_slice()[at].minecart_steps = Some(std::mem::take(&mut c.lerp_steps));
                }
            }
        }
        for (key, at) in stands {
            let Some(a) = lv.bodies.armor_stands.get_mut(key) else {
                continue;
            };
            let e = &mut out.as_mut_slice()[at];
            self.stand_attributes(&a.live, &mut e.attributes);
            if let Some(live) = a.live.built_mut() {
                e.dirty_attributes = sunrise_sim::lan::attributes::take_dirty(live);
            }
            let Some(host) = self.server.lan.as_mut() else {
                continue;
            };
            // Every stored slot, by `EquipmentSlot` ordinal: the wire's slot numbers.
            for (slot, item) in a.equipment.iter().enumerate() {
                if item.is_some() {
                    e.equipment.push((slot as u8, host.hub.stack(item)));
                }
            }
        }
    }
}

impl ServerGame<'_> {
    /// `ClientboundAddEntityPacket`'s UUID and the level's pending sync marks, put on each state.
    pub fn lan_entity_uuids(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        states: &mut States,
    ) {
        let lv = &lp.common.lv;
        // A bare state is never paired: its UUID is never read.
        for e in states.as_mut_slice().iter_mut().filter(|e| !e.bare) {
            let id = e.id as u32;
            let stored = EntityId::new(id)
                .and_then(|id| lv.store.by_id(id))
                .and_then(ServerOccupant::entity_key)
                .and_then(|key| lv.store.base(key));
            if let Some(base) = stored {
                e.uuid = base.uuid_u128();
            }
            if !lv.persist.sync_body_position.is_empty() {
                e.sync_position |= lv.persist.sync_body_position.contains(&id);
            }
            if !lv.persist.needs_sync_entities.is_empty() {
                e.needs_sync |= lv.persist.needs_sync_entities.contains(&id);
            }
            if !lv.persist.sync_velocity_entities.is_empty() {
                e.sync_velocity |= lv.persist.sync_velocity_entities.contains(&id);
            }
        }
    }

    /// `ServerEntity.sendChanges` and `SteppedInterpolationTracker.updateTracking` clear their marks once looked.
    pub(in crate::game::server_side) fn lan_syncs_looked(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let lv = &mut lp.common.lv;
        lv.persist.sync_body_position.clear();
        lv.persist.needs_sync_entities.clear();
        lv.persist.sync_velocity_entities.clear();
        for (_, m) in lv.bodies.mobs.iter_mut() {
            m.needs_sync = false;
            m.sync_position = false;
        }
        for (_, p) in lv.bodies.projectiles.iter_mut() {
            p.needs_sync = false;
            p.sync_velocity = false;
        }
        for (_, f) in lv.bodies.falling.iter_mut() {
            f.sync_velocity = false;
        }
        for (_, d) in lv.bodies.items.iter_mut() {
            d.needs_sync = false;
        }
        for (_, t) in lv.bodies.tridents.iter_mut() {
            t.needs_sync = false;
        }
        let drained = self.server.lan.as_mut().map(|host| {
            let ids = host.hub.take_drained_dirty(lp.lv.hub_level());
            let players: Vec<sunrise_sim::lan::PlayerKey> = ids
                .iter()
                .filter_map(|&id| {
                    host.hub
                        .guests
                        .as_slice()
                        .iter()
                        .find(|g| g.entity_id == id)
                        .map(|g| g.player)
                })
                .collect();
            (ids, players)
        });
        let Some((ids, players)) = drained.filter(|(ids, _)| !ids.is_empty()) else {
            return;
        };
        let Some(rest) = lp.common.lv.store.level_at_rest() else {
            return;
        };
        for id in ids {
            if let Some(eid) = EntityId::new(id as u32)
                && let Some(occupant) = lp.common.lv.store.by_id(eid)
            {
                lp.common
                    .lv
                    .store
                    .clear_synced_dirty_at_rest(occupant, &rest);
            }
        }
        for key in players {
            if let Ok(mut view) = self.view_player_mut(lp, key)
                && let Some(mut parts) = view.body_mut()
            {
                parts.body.clear_synced_dirty_at_rest(&rest);
            }
            if let Some(body) = self.server.players.player_body_of(key) {
                lp.common
                    .lv
                    .store
                    .clear_synced_dirty_at_rest(ServerOccupant::Player(body), &rest);
            }
        }
    }

    /// A mod's general entity rows (#792), tracked on `sunrise:general_entity` to Sunrise clients only.
    fn collect_lan_general_states(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        out: &mut States,
        after: u32,
    ) {
        let catalog = super::general::general_type_catalog();
        let lv = &lp.common.lv;
        for (key, base) in lv.store.iter_live_bases() {
            let id = base.id.get();
            if id <= after {
                continue;
            }
            let Some(row) = lv.bodies.general.get(key) else {
                continue;
            };
            let tracked = self
                .server
                .lan
                .as_ref()
                .is_some_and(|host| host.hub.tracks(lp.lv.hub_level(), id as i32));
            let e = base_state(out, base, Some(catalog.key(row.type_slot)));
            pack_synced(&lv.store, key, tracked, e);
            e.head_yaw = base.yaw;
            e.sync_velocity = lv.persist.sync_velocity_entities.contains(&id);
            e.general = Some(catalog.tracking(row.type_slot));
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn lan_general_states(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        out: &mut States,
        after: u32,
    ) {
        self.collect_lan_general_states(lp, out, after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::geometry::Vec3;
    use sunrise_sim::store::base::uuid_to_u128;

    #[test]
    fn provisional_placement_and_decoded_id_commit_have_distinct_policies() {
        let mut next = 40;
        let candidate = candidate_entity_id(next);
        assert_eq!(next, 40);
        assert_eq!(candidate, 41);
        assert_eq!(commit_next_entity_id(&mut next), 41);
        assert_eq!(commit_next_entity_id(&mut next), 42);

        let mut next = 40;
        let decoded_id = candidate_entity_id(next);
        advance_entity_id_counter(&mut next);
        advance_entity_id_counter(&mut next);
        commit_decoded_entity_id(&mut next, decoded_id);
        assert_eq!(next, decoded_id);
    }

    #[test]
    fn a_state_takes_the_stores_identity_motion_and_ground_flag() {
        let id = EntityId::new(7).unwrap();
        let uuid = [1, 2, 3, 4];
        let mut base = EntityBase::new(
            id,
            mod_api::__private::entity_types::OAK_BOAT,
            uuid,
            Vec3::new(1.0, 2.0, 3.0),
            300,
        );
        base.velocity = Vec3::new(0.5, 0.0, -0.5);
        base.yaw = 90.0;
        base.pitch = 10.0;
        base.flags.insert(BaseFlags::ON_GROUND);

        let mut states = States::default();
        let e = base_state(&mut states, &base, None);
        assert_eq!(e.id, 7);
        assert_eq!(e.uuid, uuid_to_u128(uuid));
        assert_eq!(e.kind, mod_api::__private::entity_types::OAK_BOAT);
        assert_eq!(e.custom_kind, None);
        assert_eq!(e.position, [1.0, 2.0, 3.0]);
        assert_eq!(e.velocity, [0.5, 0.0, -0.5]);
        assert_eq!((e.yaw, e.pitch), (90.0, 10.0));
        assert!(e.on_ground);

        let e = base_state(&mut states, &base, Some("mod:thing"));
        assert_eq!(e.custom_kind.as_deref(), Some("mod:thing"));
    }
}
