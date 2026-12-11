//! Leads on the game side: putting them on and taking them off mobs
//! (`Entity.interact`'s leash part), fence knots (`LeadItem.useOn` and
//! `LeashFenceKnotEntity.interact`), loading and saving who holds what,
//! breaking, and drawing the rope (`LeashFeatureRenderer`) and the knot.
use super::boat_leads::boat_key_by_id;
use super::commands_common::Target;
use crate::game::server_side::{ServerTurn, acting_state::mob_key_of};
use mod_api::{EntityId, LootDrops};
use sunrise_core::geometry::Vec3;
use sunrise_core::nbt::Tag;
use sunrise_core::position::BlockPos;
use sunrise_gameplay_common::game::item_abilities::ability::SHEARS_HARVEST;
use sunrise_gameplay_common::game::pick_entity_common::knot_bounds;
#[allow(unused_imports)]
pub(in crate::game) use sunrise_gameplay_common::leash_knot::{
    Knot, held_by_acting_player, resolve_pending_leash, write_mob_leash_tag,
};
use sunrise_items::items::ItemStack;
use sunrise_level::random_source;
use sunrise_sim::mobs::leash::{self, Holder};
use sunrise_sim::store::{
    base::{DEFAULT_MAX_AIR, EntityBase, RemovalReason},
    cold::ColdBase,
    family::Family,
    key::EntityKey,
};

/// The item context of a leash success (`InteractionResult.Success`): tying
/// held mobs to this one and the holder's detach are `withoutItem`, so item
/// criteria see an empty hand; shears and a new lead keep the used item.
pub(in crate::game) enum LeashInteraction {
    WithItem,
    WithoutItem,
}

/// The entity id of the body `key`.
fn id_of(lp: &ServerTurn, key: EntityKey) -> Option<u32> {
    Some(lp.common.lv.store.base(key)?.id.get())
}

/// The key of the knot tied on `fence`.
fn knot_key_at(lp: &ServerTurn, fence: [i32; 3]) -> Option<EntityKey> {
    lp.common
        .lv
        .bodies
        .knots
        .iter()
        .find(|(_, knot)| knot.fence == fence)
        .map(|(key, _)| key)
}

/// The key of the knot with entity id `id`.
fn knot_key_by_id(lp: &ServerTurn, id: u32) -> Option<EntityKey> {
    let key = lp.common.lv.store.by_id(EntityId::new(id)?)?.entity_key()?;
    lp.common.lv.bodies.knots.contains(key).then_some(key)
}

/// The key of the explicitly summoned or loaded `minecraft:leash_knot` with entity id `id`.
fn explicit_knot_key_by_id(lp: &ServerTurn, id: u32) -> Option<EntityKey> {
    let key = lp.common.lv.store.by_id(EntityId::new(id)?)?.entity_key()?;
    lp.common
        .lv
        .bodies
        .others
        .get(key)
        .filter(|other| other.knot_check.is_some())
        .map(|_| key)
}

/// The entity id of the knot tied on `fence`.
pub(in crate::game) fn knot_id_at(lp: &ServerTurn, fence: [i32; 3]) -> Option<u32> {
    id_of(lp, knot_key_at(lp, fence)?)
}

/// Whether a lead tied to the knot `tied` on `fence` lost it: that knot is gone or another stands there.
fn knot_broken(lp: &ServerTurn, fence: [i32; 3], tied: Option<u32>) -> bool {
    tied.is_some_and(|id| knot_id_at(lp, fence) != Some(id))
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn lead_sound(&mut self, sound: &str, at: [f64; 3]) {
        self.server_play_sound(&format!("minecraft:item.lead.{sound}"), at, 1.0, 1.0);
    }
    /// The fences the live leads of the level in place hang on, mobs first, each once.
    pub(in crate::game::server_side) fn lead_fences(&self, lp: &ServerTurn) -> Vec<[i32; 3]> {
        let bodies = &lp.common.lv.bodies;
        let mut fences = Vec::new();
        let mobs = bodies
            .mobs
            .iter()
            .filter(|(_, m)| !m.removed)
            .map(|(_, m)| m.extra.leash);
        for holder in mobs.chain(bodies.boats.iter().map(|(_, b)| b.leash)) {
            if let Some(Holder::Knot(p)) = holder
                && !fences.contains(&p)
            {
                fences.push(p);
            }
        }
        fences
    }
    /// `Entity.discard` or `kill` of the knot `key` held in `family`'s column: out of the store and its column, scoreboard and tables told; its id.
    fn retire_knot(
        &mut self,
        lp: &mut ServerTurn,
        key: EntityKey,
        family: Family,
        reason: RemovalReason,
    ) -> Option<u32> {
        let base = lp.common.lv.store.base(key).filter(|b| !b.is_removed())?;
        let (id, uuid) = (base.id.get(), base.uuid);
        crate::game::record_departure!(
            lp.common.lv.dim(),
            id,
            "minecraft:leash_knot",
            Some(if matches!(reason, RemovalReason::Killed) {
                "killed"
            } else {
                "discarded"
            })
        );
        self.edit_server(lp).remove(key, reason);
        lp.common.lv.bodies.remove(family, key);
        self.common
            .score
            .board
            .entity_removed(&sunrise_sim::save::uuid_text(uuid));
        self.forget_entity(lp, id);
        Some(id)
    }
    /// [`Self::retire_knot`], then mods are told the knot left.
    fn discard_knot(&mut self, lp: &mut ServerTurn, key: EntityKey, family: Family) {
        if let Some(id) = self.retire_knot(lp, key, family, RemovalReason::Discarded) {
            self.native_entity_left(lp, id);
        }
    }
    /// `LeashFenceKnotEntity.notifyLeasheeRemoved`: a fence no lead hangs on any more has lost its knot, with its id.
    pub fn forget_untied_knots(&mut self, lp: &mut ServerTurn) {
        let fences = self.lead_fences(lp);
        let untied: Vec<EntityKey> = lp
            .common
            .lv
            .bodies
            .knots
            .iter()
            .filter(|(_, knot)| !fences.contains(&knot.fence))
            .map(|(key, _)| key)
            .collect();
        for key in untied {
            self.discard_knot(lp, key, Family::Knot);
        }
    }
    /// `LeashFenceKnotEntity.notifyLeasheeRemoved`: only a knot losing a
    /// holder asks whether it still has another one. The departing entity may
    /// be ticked through a copy, so its old stored payload must not count.
    pub(in crate::game::server_side) fn notify_knot_leashee_removed(
        &mut self,
        lp: &mut ServerTurn,
        holder: Option<Holder>,
        departing: u32,
    ) {
        let Some(Holder::Knot(fence)) = holder else {
            return;
        };
        let (store, bodies) = (&lp.common.lv.store, &lp.common.lv.bodies);
        let other = |key: EntityKey| store.base(key).is_some_and(|b| b.id.get() != departing);
        let held =
            bodies.mobs.iter().any(|(key, m)| {
                !m.removed && m.extra.leash == Some(Holder::Knot(fence)) && other(key)
            }) || bodies
                .boats
                .iter()
                .any(|(key, b)| b.leash == Some(Holder::Knot(fence)) && other(key));
        if held {
            return;
        }
        if let Some(key) = knot_key_at(lp, fence) {
            self.discard_knot(lp, key, Family::Knot);
        }
    }
    /// `LeashFenceKnotEntity.getOrCreateKnot` → `createKnot`: the first lead
    /// tied to a fence makes its knot, a real entity with its own id (the
    /// shared `Entity.id` counter) and UUID, whether or not anyone tracks
    /// it. A fence that already has one keeps it. Call
    /// [`Self::forget_untied_knots`] before the tie.
    pub fn tie_knot(&mut self, lp: &mut ServerTurn, fence: [i32; 3]) -> u32 {
        if let Some(id) = knot_id_at(lp, fence) {
            return id;
        }
        let id = self.take_entity_id();
        let uuid = sunrise_sim::save::insecure_uuid(&mut random_source::entity());
        let base = EntityBase::new(
            EntityId::new(id).expect("a taken entity id is not zero"),
            mod_api::__private::entity_types::LEASH_KNOT,
            uuid,
            leash::knot_state(fence).position,
            DEFAULT_MAX_AIR,
        );
        let mut edit = self.edit_server_tx(lp);
        let key = edit
            .spawn(base, ColdBase::new(), knot_bounds(fence), true)
            .expect("a fresh entity id cannot clash");
        let knot = Knot {
            attachment_lifetime: Default::default(),
            fence,
            check_interval: 0,
            fire_ticks: 0,
            invulnerable: false,
            no_gravity: false,
            silent: false,
            glowing: false,
        };
        knot.write_base_slots(&mut edit, key);
        edit.commit().expect("a knot spawn commits");
        lp.common.lv.bodies.knots.insert(key, knot);
        self.native_joins_flush(lp, false, 0);
        id
    }
    /// The authoritative fence of the knot with entity id `id`, until a last-holder notification retires it.
    pub fn natural_knot(&self, lp: &ServerTurn, id: u32) -> Option<[i32; 3]> {
        let key = knot_key_by_id(lp, id)?;
        lp.common.lv.bodies.knots.get(key).map(|knot| knot.fence)
    }

    /// `BlockAttachedEntity.kill`: retire a natural knot before notifying its holders.
    /// Unlike vanilla's object references, this level's leash links name the fence.
    pub(in crate::game) fn kill_natural_knot(&mut self, lp: &mut ServerTurn, id: u32) -> bool {
        let Some(key) = knot_key_by_id(lp, id) else {
            return false;
        };
        let Some(fence) = lp.common.lv.bodies.knots.get(key).map(|knot| knot.fence) else {
            return false;
        };
        let holder = Some(Holder::Knot(fence));
        let mobs: Vec<u32> = lp
            .common
            .lv
            .bodies
            .mobs
            .iter()
            .filter(|(_, mob)| !mob.removed && mob.extra.leash == holder)
            .filter_map(|(mob, _)| id_of(lp, mob))
            .collect();
        let boats: Vec<u32> = lp
            .common
            .lv
            .bodies
            .boats
            .iter()
            .filter(|(_, boat)| boat.leash == holder)
            .filter_map(|(boat, _)| id_of(lp, boat))
            .collect();
        self.retire_knot(lp, key, Family::Knot, RemovalReason::Killed);
        for id in mobs {
            if mob_key_of(lp, id)
                .and_then(|key| lp.common.lv.bodies.mobs.get(key))
                .is_some_and(|mob| mob.extra.leash == holder)
            {
                self.detach_leash(lp, Target::Mob(id), true);
            }
        }
        for id in boats {
            if boat_key_by_id(lp, id)
                .and_then(|key| lp.common.lv.bodies.boats.get(key))
                .is_some_and(|boat| boat.leash == holder)
            {
                self.detach_leash(lp, Target::Boat(id), true);
            }
        }
        self.native_entity_left(lp, id);
        true
    }
    /// Actual natural knot owners, without allocating or inferring membership from leashes.
    pub(in crate::game::server_side) fn natural_knot_id_iter<'a>(
        &'a self,
        lp: &'a ServerTurn,
    ) -> impl Iterator<Item = u32> + 'a {
        lp.common
            .lv
            .bodies
            .knots
            .iter()
            .filter_map(|(key, _)| id_of(lp, key))
    }
    /// The ids of the level's natural knots that a lead still holds, in the
    /// order they were made.
    pub(in crate::game::server_side) fn natural_knot_ids(&self, lp: &ServerTurn) -> Vec<u32> {
        let mut ids: Vec<u32> = self.natural_knot_id_iter(lp).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    /// `BlockAttachedEntity.tick` for the knot `key`: every 100 ticks it must still stand on a fence, else it is discarded.
    pub fn tick_knot_body(
        &mut self,
        lp: &mut ServerTurn,
        key: EntityKey,
    ) -> sunrise_game_data::Result<()> {
        let Some(knot) = lp.common.lv.bodies.knots.get_mut(key) else {
            return Ok(());
        };
        // Vanilla compares the old postincrement value: first check is tick 101.
        if knot.check_interval < 100 {
            knot.check_interval += 1;
            return Ok(());
        }
        knot.check_interval = 0;
        let fence = knot.fence;
        if !self.fence_stands(lp, fence) {
            let at = leash::knot_state(fence).position.components();
            self.discard_knot(lp, key, Family::Knot);
            // LeashFenceKnotEntity.dropItem plays LEAD_UNTIED; it drops no lead item.
            self.lead_sound("untied", at);
        }
        Ok(())
    }
    /// `BlockAttachedEntity.tick` for an explicitly summoned or loaded knot: the same fence check every 100 ticks.
    pub fn tick_explicit_knot_body(
        &mut self,
        lp: &mut ServerTurn,
        key: EntityKey,
    ) -> sunrise_game_data::Result<()> {
        let Some(check) = lp
            .common
            .lv
            .bodies
            .others
            .get_mut(key)
            .and_then(|other| other.knot_check.as_mut())
        else {
            return Ok(());
        };
        // Vanilla compares the old postincrement value: first check is tick 101.
        if *check < 100 {
            *check += 1;
            return Ok(());
        }
        *check = 0;
        let Some(position) = lp.common.lv.store.base(key).map(|base| base.position()) else {
            return Ok(());
        };
        let block = BlockPos::containing(position);
        if !self.fence_stands(lp, [block.x, block.y, block.z]) {
            self.discard_knot(lp, key, Family::Other);
            // LeashFenceKnotEntity.dropItem plays LEAD_UNTIED; it drops no lead item.
            self.lead_sound("untied", position.components());
        }
        Ok(())
    }
    /// Whether the block at `fence` is still in `#minecraft:fences`.
    fn fence_stands(&self, lp: &ServerTurn, fence: [i32; 3]) -> bool {
        let state = self
            .common
            .res
            .facts()
            .get(lp.common.lv.world.block(fence[0], fence[1], fence[2]));
        self.common
            .res
            .items()
            .block_tags
            .get("minecraft:fences")
            .is_some_and(|f| f.contains(&*state.name))
    }
    /// `Leashable.canHaveALeashAttachedTo` for the mob `key` and a holder whose box centre is `center`.
    pub fn can_attach_lead(&self, lp: &ServerTurn, key: EntityKey, center: glam::DVec3) -> bool {
        let (Some(m), Some(base), Some(bounds)) = (
            lp.common.lv.bodies.mobs.get(key),
            lp.common.lv.store.base(key),
            lp.common.lv.store.bounds(key),
        ) else {
            return false;
        };
        let alive =
            sunrise_sim::mobs::mob_synced_ref(&lp.common.lv.store, key).is_some_and(|s| s.alive());
        if !leash::can_be_leashed(m, base.id.get(), &self.mob_rides(lp)) || !alive {
            return false;
        }
        let (lo, hi) = (bounds.min_position(), bounds.max_position());
        let mine = Vec3::new(
            (lo.x + hi.x) / 2.0,
            (lo.y + hi.y) / 2.0,
            (lo.z + hi.z) / 2.0,
        );
        mine.distance(Vec3::new(center.x, center.y, center.z)) <= leash::snap_distance(m.species())
    }
    /// `Entity.gameEvent(event, player)` for a lead: the acting player is the source.
    pub(in crate::game) fn lead_game_event(
        &mut self,
        lp: &mut ServerTurn,
        event: &'static str,
        at: [f64; 3],
    ) {
        let ctx = self.player_context(lp, None);
        self.post_game_event(lp, event, at, ctx);
    }
    /// `Entity.interact`'s sneak branch: the mobs and boats on the player's
    /// lead within reach of `center` that `canHaveALeashAttachedTo` the
    /// entity (`skip` is the entity itself) are re-tied to `to`. Whether any
    /// was.
    pub fn tie_player_leads(
        &mut self,
        lp: &mut ServerTurn,
        center: glam::DVec3,
        to: Holder,
        skip: Option<EntityKey>,
    ) -> bool {
        let knot_id = match to {
            Holder::Knot(fence) => knot_id_at(lp, fence),
            _ => None,
        };
        let mut any = false;
        for key in self.player_leashed(lp, center) {
            if Some(key) != skip
                && self.can_attach_lead(lp, key, center)
                && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
            {
                m.extra.leash = Some(to);
                m.extra.leash_knot_id = knot_id;
                any = true;
            }
        }
        // The boats on the player's lead too (game/entities/boat_leads.rs).
        any | self.tie_player_boats(lp, center, to)
    }
    pub(in crate::game) fn player_center(&self, lp: &ServerTurn) -> glam::DVec3 {
        lp.common.pl.player.as_ref().map_or(glam::DVec3::ZERO, |p| {
            glam::DVec3::new(
                p.position.x,
                p.position.y + f64::from(p.dimensions.height) / 2.0,
                p.position.z,
            )
        })
    }
    /// The mobs on the acting player's lead within 32 blocks of a point
    /// (`Leashable.leashableInArea` with `getLeashHolder() == player`).
    pub(in crate::game) fn player_leashed(
        &self,
        lp: &ServerTurn,
        around: glam::DVec3,
    ) -> Vec<EntityKey> {
        let acting = self.acting_uuid(lp);
        lp.common
            .lv
            .bodies
            .mobs
            .iter()
            .filter(|(key, m)| {
                held_by_acting_player(m.extra.leash, m.extra.leash_player, acting)
                    && lp.common.lv.store.base(*key).is_some_and(|base| {
                        let at = base.position();
                        (at.x - around.x).abs() <= 16.0
                            && (at.y - around.y).abs() <= 16.0
                            && (at.z - around.z).abs() <= 16.0
                    })
            })
            .map(|(key, _)| key)
            .collect()
    }
    /// `Entity.spawnAtLocation(level, Items.LEAD)`: the item entity draws its
    /// motion from its own random, not the level's.
    pub(in crate::game::server_side) fn drop_lead_item(
        &mut self,
        lp: &mut ServerTurn,
        at: [f64; 3],
    ) {
        self.spawn_item_own(lp, ItemStack::new("minecraft:lead", 1), at, 10);
    }
    /// `Leashable.dropLeash` / `removeLeash`: the lead falls as an item.
    pub fn break_leash(&mut self, lp: &mut ServerTurn, id: u32, drop: bool, sound: bool) {
        self.drop_leash(lp, id, drop, sound, false);
    }
    /// `Leashable.tickLeash` ending a lead: a dying mob's falls as an item only under
    /// `entity_drops`, else it is `removeLeash`.
    pub(in crate::game::server_side) fn tick_break_leash(
        &mut self,
        lp: &mut ServerTurn,
        id: u32,
        drop: bool,
        sound: bool,
    ) {
        let dying = mob_key_of(lp, id)
            .and_then(|key| {
                sunrise_sim::mobs::mob_read(&lp.common.lv.bodies.mobs, &lp.common.lv.store, key)
            })
            .is_some_and(|m| !m.synced.alive());
        let drop = drop
            && (!dying
                || self
                    .common
                    .ui
                    .rules
                    .bool_at(sunrise_game_data::gamerules::vanilla::ENTITY_DROPS));
        self.break_leash(lp, id, drop, sound);
    }
    /// `Entity.dropAllLeashConnections`: every mob and boat leashed to the
    /// acting player, inside the 32-block box around the player's centre,
    /// drops its lead. Then `GameEvent.SHEAR`. Whether anything dropped.
    /// The player is not `Leashable`, so there is no lead of their own.
    pub(in crate::game::server_side) fn drop_all_leash_connections(
        &mut self,
        lp: &mut ServerTurn,
    ) -> bool {
        let center = self.player_center(lp);
        let mobs: Vec<u32> = self
            .player_leashed(lp, center)
            .into_iter()
            .filter_map(|key| id_of(lp, key))
            .collect();
        let boats = self.player_led_boats(lp, center);
        if mobs.is_empty() && boats.is_empty() {
            return false;
        }
        for id in mobs {
            // One snap is played by the caller (`SoundEvents.LEAD_BREAK`),
            // not a break sound on each leashed entity.
            self.break_leash(lp, id, true, false);
        }
        self.drop_boat_leashes(lp, &boats);
        let at = lp
            .common
            .pl
            .player
            .as_ref()
            .map_or([center.x, center.y, center.z], |p| {
                [p.position.x, p.position.y, p.position.z]
            });
        // `gameEvent(GameEvent.SHEAR, null)`: the player is the position, not the source.
        let ctx = self.who_context(lp, None, None);
        self.post_game_event(lp, "minecraft:shear", at, ctx);
        true
    }
    /// `Leashable.setLeashedTo` on the mob or boat `target`: its lead goes to `holder` whatever
    /// held it, or was still waiting for a saved holder. `player` is a player holder's UUID.
    /// Taking the lead over is no removal, so no unleash hook hears it. False for anything else.
    pub fn set_leash(
        &mut self,
        lp: &mut ServerTurn,
        target: Target,
        holder: Holder,
        player: Option<[i32; 4]>,
    ) -> bool {
        let knot_id = match holder {
            Holder::Knot(fence) => knot_id_at(lp, fence),
            _ => None,
        };
        match target {
            Target::Mob(id) => {
                let Some(m) =
                    mob_key_of(lp, id).and_then(|key| lp.common.lv.bodies.mobs.get_mut(key))
                else {
                    return false;
                };
                let old = m.extra.leash;
                m.extra.leash = Some(holder);
                m.extra.leash_knot_id = knot_id;
                m.extra.leash_player = player;
                m.extra.leash_pending = None;
                if old != Some(holder) {
                    self.notify_knot_leashee_removed(lp, old, id);
                }
                true
            }
            Target::Boat(id) => {
                let Some(b) =
                    boat_key_by_id(lp, id).and_then(|key| lp.common.lv.bodies.boats.get_mut(key))
                else {
                    return false;
                };
                let old = b.leash;
                b.leash = Some(holder);
                b.leash_knot_id = knot_id;
                b.leash_player = player;
                b.leash_pending = None;
                if old != Some(holder) {
                    self.notify_knot_leashee_removed(lp, old, id);
                }
                true
            }
            _ => false,
        }
    }
    /// `Leashable.dropLeash` (`drop`) or `removeLeash` on the mob or boat `target`. False when no
    /// holder has the lead: a holder still unresolved from a save stays, as in `dropLeash`.
    pub fn detach_leash(&mut self, lp: &mut ServerTurn, target: Target, drop: bool) -> bool {
        match target {
            Target::Mob(id) => {
                let held = mob_key_of(lp, id)
                    .and_then(|key| lp.common.lv.bodies.mobs.get(key))
                    .is_some_and(|m| m.extra.leash.is_some());
                if held {
                    self.break_leash(lp, id, drop, false);
                }
                held
            }
            Target::Boat(id) => {
                let Some(key) = boat_key_by_id(lp, id) else {
                    return false;
                };
                let held = lp
                    .common
                    .lv
                    .bodies
                    .boats
                    .get(key)
                    .is_some_and(|b| b.leash.is_some());
                self.release_stored_boat_leash(lp, key, drop);
                held
            }
            _ => false,
        }
    }
    /// `break_leash` by the acting player's use (untying it, shears).
    pub(in crate::game) fn break_leash_used(&mut self, lp: &mut ServerTurn, id: u32, drop: bool) {
        self.drop_leash(lp, id, drop, false, true);
    }
    pub(in crate::game::server_side) fn drop_leash(
        &mut self,
        lp: &mut ServerTurn,
        id: u32,
        drop: bool,
        sound: bool,
        used: bool,
    ) {
        let killer = self
            .server
            .lead_killers
            .remove(&id)
            .map(|(killer, _)| killer);
        let Some(key) = mob_key_of(lp, id) else {
            return;
        };
        let Some(position) = lp.common.lv.store.base(key).map(|base| base.position()) else {
            return;
        };
        let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) else {
            return;
        };
        let holder = m.extra.leash;
        if leash::remove(m).is_none() {
            return;
        }
        let kind = sunrise_gameplay_common::game::native_hooks::mob_kind(m);
        let at = position.components();
        self.notify_knot_leashee_removed(lp, holder, id);
        self.native_entity_unleash(lp, id, &kind);
        if used
            && let (Some(player), Some(name)) = (
                self.server.players.actor_uuid(),
                self.server.players.actor_name().map(str::to_owned),
            )
        {
            self.native_player_unleash_entity(lp, player, &name, id);
        }
        if sound {
            self.lead_sound("break", at);
        }
        if !drop {
            return;
        }
        // The mods' say when a player is behind it: the user, else the
        // killer of a mob that died leashed.
        let player = if used {
            Some(self.native_acting_id(lp))
        } else {
            killer
        };
        let Some(player) = player else {
            self.drop_lead_item(lp, at);
            return;
        };
        let mut drops = vec![ItemStack::new("minecraft:lead", 1)];
        let context = LootDrops::from(mod_api::__private::built::LootDrops {
            weapon: None,
            damage_source: None,
            table: "",
            dimension: lp.common.lv.dim().id(),
            origin: at,
            block: None,
            entity: Some((id, &kind)),
            player: Some(player),
            tool: None,
            explosion: None,
            used,
        });
        self.native_loot_drops(lp, &context, &mut drops);
        for stack in drops {
            if stack.count > 0 && &*stack.item != "minecraft:air" {
                self.spawn_item_own(lp, stack, at, 10);
            }
        }
    }
    /// `LeashFenceKnotEntity.hurtServer` -> `kill` and `dropItem` for a natural or explicit knot.
    pub(in crate::game::server_side) fn break_leash_knot(
        &mut self,
        lp: &mut ServerTurn,
        id: u32,
        source: Option<Target>,
    ) -> bool {
        let (key, family) = if let Some(key) = knot_key_by_id(lp, id) {
            (key, Family::Knot)
        } else if let Some(key) = explicit_knot_key_by_id(lp, id) {
            (key, Family::Other)
        } else {
            return false;
        };
        let Some(at) = lp
            .common
            .lv
            .store
            .base(key)
            .map(|base| base.position().components())
        else {
            return false;
        };
        if let Some(id) = self.retire_knot(lp, key, family, RemovalReason::Killed) {
            self.native_entity_left(lp, id);
        }
        self.entity_killed_event_by(lp, at, source);
        self.lead_sound("untied", at);
        true
    }
    /// The level's lead sweeps, then every mob's pending holder restore.
    pub fn tick_leads(&mut self, lp: &mut ServerTurn) {
        self.tick_lead_sweeps(lp);
        let keys: Vec<EntityKey> = lp
            .common
            .lv
            .bodies
            .mobs
            .iter()
            .map(|(key, _)| key)
            .collect();
        for key in keys {
            self.restore_mob_leash(lp, key);
        }
    }
    /// Level-wide lead sweeps: leads whose knot is gone are released, and corpses' killers forgotten.
    pub(crate) fn tick_lead_sweeps(&mut self, lp: &mut ServerTurn) {
        // A knot killed since the last tick takes the leads tied to it along.
        let (mut mobs, mut boats) = (Vec::new(), Vec::new());
        for (key, m) in lp.common.lv.bodies.mobs.iter() {
            if let Some(Holder::Knot(fence)) = m.extra.leash
                && !m.removed
                && knot_broken(lp, fence, m.extra.leash_knot_id)
                && let Some(id) = id_of(lp, key)
            {
                mobs.push(id);
            }
        }
        for (key, b) in lp.common.lv.bodies.boats.iter() {
            if let Some(Holder::Knot(fence)) = b.leash
                && knot_broken(lp, fence, b.leash_knot_id)
            {
                boats.push(key);
            }
        }
        if !mobs.is_empty() || !boats.is_empty() {
            let drop = self
                .common
                .ui
                .rules
                .bool_at(sunrise_game_data::gamerules::vanilla::ENTITY_DROPS);
            for id in mobs {
                self.break_leash(lp, id, drop, false);
            }
            for key in boats {
                self.release_stored_boat_leash(lp, key, drop);
            }
        }
        // A corpse gone without dropping its lead takes its killer along.
        // Only this level's: the others' mobs aren't in place.
        if !self.server.lead_killers.is_empty() {
            let dim = lp.common.lv.dim();
            let lp_ref = &*lp;
            self.server.lead_killers.retain(|id, (_, at)| {
                *at != dim
                    || mob_key_of(lp_ref, *id)
                        .and_then(|key| lp_ref.common.lv.bodies.mobs.get(key))
                        .is_some_and(|m| !m.removed)
            });
        }
    }
    /// Resolves a mob's saved leash holder, dropping the lead after 100 ticks if missing.
    pub(crate) fn restore_mob_leash(&mut self, lp: &mut ServerTurn, key: EntityKey) {
        let Some(pending) = lp
            .common
            .lv
            .bodies
            .mobs
            .get(key)
            .and_then(|m| m.extra.leash_pending)
        else {
            return;
        };
        let player_uuid = self.common.level.player_uuid.unwrap_or([0, 0, 0, 1]);
        let owner_uuid = self
            .server
            .serving
            .as_ref()
            .map(|s| s.owner)
            .or_else(|| {
                self.server
                    .lan
                    .as_ref()
                    .and_then(|h| h.hub.singleplayer_owner)
            })
            .map(sunrise_sim::lan::playerdata::uuid_ints);
        let holder = resolve_pending_leash(
            pending,
            player_uuid,
            owner_uuid,
            |u| {
                self.server.lan.as_ref().is_some_and(|h| {
                    h.hub
                        .guests
                        .iter()
                        .any(|g| sunrise_sim::lan::playerdata::uuid_ints(g.uuid) == u)
                })
            },
            |u| self.mob_by_uuid(lp, u),
            |u| self.boat_by_uuid(lp, u),
            |u| self.knot_by_uuid(lp, u),
        );
        if let Some((Holder::Knot(_), _)) = holder {
            self.forget_untied_knots(lp);
        }
        if let Some((h, player)) = holder {
            let knot_id = if let Holder::Knot(fence) = h {
                Some(self.tie_knot(lp, fence))
            } else {
                None
            };
            if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                if h == Holder::Player {
                    m.extra.leash_player = player;
                }
                m.extra.leash = Some(h);
                m.extra.leash_knot_id = knot_id;
                m.extra.leash_pending = None;
            }
        } else if let Some(m) = lp
            .common
            .lv
            .bodies
            .mobs
            .get_mut(key)
            .filter(|m| m.age > 100)
        {
            m.extra.leash_pending = None;
            if let Some(at) = lp.common.lv.store.base(key).map(|b| b.position()) {
                self.drop_lead_item(lp, at.components());
            }
        }
    }
    /// The `leash` tag of a mob about to be saved.
    pub(in crate::game::server_side) fn write_leash(
        &mut self,
        lp: &mut ServerTurn,
        tag: &mut Tag,
        id: u32,
    ) {
        let Some(m) = mob_key_of(lp, id).and_then(|key| lp.common.lv.bodies.mobs.get(key)) else {
            return;
        };
        let (holder, pending, leash_player) =
            (m.extra.leash, m.extra.leash_pending, m.extra.leash_player);
        let level_player_uuid = self.common.level.player_uuid;
        write_mob_leash_tag(
            tag,
            holder,
            pending,
            leash_player,
            level_player_uuid,
            |id| self.mob_uuid(lp, id),
        );
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn interact_leash(&mut self, lp: &mut ServerTurn, key: EntityKey, item: &str) -> bool {
        self.interact_leash_with_item_context(lp, key, item)
            .is_some()
    }
    /// `LeadItem.useOn` on the fence the crosshair hits.
    pub(in crate::game::server_side) fn interact_knot(&mut self, lp: &mut ServerTurn) -> bool {
        let Some(hit) = self.pick(lp) else {
            return false;
        };
        let name = self
            .common
            .res
            .facts()
            .get(lp.common.lv.world.block(hit.pos[0], hit.pos[1], hit.pos[2]));
        if !self
            .common
            .res
            .items()
            .block_tags
            .get("minecraft:fences")
            .is_some_and(|s| s.contains(&*name.name))
        {
            return false;
        }
        // `FenceBlock.useWithoutItem` / `LeadItem.useOn` only tie the player's own mobs
        // (`LeadItem.bindPlayerMobs`). A client whose crosshair met the knot sends Interact with
        // the knot's id instead. Taking a mob back here would undo a tie: the client sends the
        // click once for each hand.
        self.use_knot(lp, hit.pos, false)
    }
}

impl crate::game::ServerGame<'_> {
    /// `Entity.interact`: retain the holder-detach success's item context.
    pub(in crate::game) fn interact_leash_with_item_context(
        &mut self,
        lp: &mut ServerTurn,
        key: EntityKey,
        item: &str,
    ) -> Option<LeashInteraction> {
        let sneaking = self.server_acting_sneak(lp);
        let (base, m, bounds) = (
            lp.common.lv.store.base(key)?,
            lp.common.lv.bodies.mobs.get(key)?,
            lp.common.lv.store.bounds(key)?,
        );
        let id = base.id.get();
        let c = m.center(base);
        let at = [c.x, c.y, c.z];
        if !sunrise_sim::mobs::mob_synced_ref(&lp.common.lv.store, key).is_some_and(|s| s.alive()) {
            return None;
        }
        // Sneaking with mobs in hand: tie them to this one.
        if sneaking && leash::can_be_leashed(m, id, &self.mob_rides(lp)) && !m.is_baby() {
            let (lo, hi) = (bounds.min_position(), bounds.max_position());
            let center = glam::DVec3::new(
                (lo.x + hi.x) / 2.0,
                (lo.y + hi.y) / 2.0,
                (lo.z + hi.z) / 2.0,
            );
            if self.tie_player_leads(lp, center, Holder::Mob(id), Some(key)) {
                self.lead_game_event(lp, "minecraft:entity_action", at);
                self.lead_sound("tied", at);
                return Some(LeashInteraction::WithoutItem);
            }
        }
        if self.held_shears(lp, SHEARS_HARVEST) {
            let mut dropped = false;
            if lp
                .common
                .lv
                .bodies
                .mobs
                .get(key)
                .is_some_and(|m| m.extra.leash.is_some())
            {
                self.break_leash_used(lp, id, true);
                dropped = true;
            }
            let others: Vec<u32> = lp
                .common
                .lv
                .bodies
                .mobs
                .iter()
                .filter(|(_, m)| m.extra.leash == Some(Holder::Mob(id)))
                .filter_map(|(other, _)| id_of(lp, other))
                .collect();
            for o in others {
                self.break_leash_used(lp, o, true);
                dropped = true;
            }
            let boats = self.boats_on(lp, Holder::Mob(id));
            dropped |= !boats.is_empty();
            self.drop_boat_leashes(lp, &boats);
            if dropped {
                self.lead_game_event(lp, "minecraft:shear", at);
                self.server_play_sound("minecraft:item.shears.snip", at, 1.0, 1.0);
                self.damage_held_tool(lp);
                return Some(LeashInteraction::WithItem);
            }
        }
        // Mob.checkAndHandleImportantInteractions: only the player the lead
        // is tied to unties it (`getLeashHolder() == player`).
        let acting = self.acting_player_uuid(lp);
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(key)
            .is_some_and(|m| held_by_acting_player(m.extra.leash, m.extra.leash_player, acting))
        {
            let creative = lp.common.pl.creative;
            self.break_leash_used(lp, id, !creative);
            self.lead_game_event(lp, "minecraft:entity_interact", at);
            self.lead_sound("untied", at);
            return Some(LeashInteraction::WithoutItem);
        }
        if item == "minecraft:lead" {
            let center = self.player_center(lp);
            if self.can_attach_lead(lp, key, center) {
                if lp
                    .common
                    .lv
                    .bodies
                    .mobs
                    .get(key)
                    .is_some_and(|m| m.extra.leash.is_some())
                {
                    self.break_leash_used(lp, id, true);
                }
                let holder = self.acting_player_uuid(lp);
                // LeashData.setLeashHolder: a holder still waiting in the save
                // is forgotten, so it can neither take over nor drop a lead.
                if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                    m.extra.leash = Some(Holder::Player);
                    m.extra.leash_pending = None;
                    m.extra.leash_player = Some(holder);
                }
                self.lead_sound("tied", at);
                // `Player.interactOn` restores the count of a player with
                // infinite materials (creative); others spend the lead.
                self.consume_held(lp);
                return Some(LeashInteraction::WithItem);
            }
        }
        None
    }
    /// A click at the fence at `knot_pos`: `knot_hit` for `LeashFenceKnotEntity.interact`,
    /// otherwise `LeadItem.useOn`. Returns whether it was used.
    pub fn use_knot(&mut self, lp: &mut ServerTurn, knot_pos: [i32; 3], knot_hit: bool) -> bool {
        let knot = leash::knot_state(knot_pos).center;
        let center = glam::DVec3::new(knot.x, knot.y, knot.z);
        let at = [center.x, center.y, center.z];
        let existing: Vec<EntityKey> = lp
            .common
            .lv
            .bodies
            .mobs
            .iter()
            .filter(|(_, m)| m.extra.leash == Some(Holder::Knot(knot_pos)))
            .map(|(key, _)| key)
            .collect();
        let existing_boats = self.boats_on(lp, Holder::Knot(knot_pos));
        let held_item = self.common.held(&lp.common).map(|s| s.item.to_string());
        let sneaking = self.server_acting_sneak(lp);
        // Shears snip every lead on the knot.
        if knot_hit && self.held_shears(lp, SHEARS_HARVEST) {
            for key in existing {
                if let Some(id) = id_of(lp, key) {
                    self.break_leash_used(lp, id, true);
                }
            }
            self.drop_boat_leashes(lp, &existing_boats);
            self.server_play_sound("minecraft:item.shears.snip", at, 1.0, 1.0);
            self.damage_held_tool(lp);
            return true;
        }
        let in_hand = self.player_leashed(lp, center);
        let boats_in_hand = self.player_led_boats(lp, center);
        // The knot is only made for the lead item, or when mobs already hang on it.
        if held_item.as_deref() != Some("minecraft:lead")
            && existing.is_empty()
            && existing_boats.is_empty()
            && in_hand.is_empty()
            && boats_in_hand.is_empty()
        {
            return false;
        }
        // A knot is made when a lead is tied to a fence that has none.
        if existing.is_empty()
            && existing_boats.is_empty()
            && (!in_hand.is_empty() || !boats_in_hand.is_empty())
            && self.hanging_place_cancelled(lp, "minecraft:leash_knot", knot_pos)
        {
            return true;
        }
        self.forget_untied_knots(lp);
        let mut attached = self.tie_player_boats(lp, center, Holder::Knot(knot_pos));
        let mut attached_mobs = Vec::new();
        for key in in_hand {
            if self.can_attach_lead(lp, key, center)
                && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
            {
                m.extra.leash = Some(Holder::Knot(knot_pos));
                attached_mobs.push(key);
                attached = true;
            }
        }
        if attached {
            let knot_id = self.tie_knot(lp, knot_pos);
            for key in attached_mobs {
                if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                    m.extra.leash_knot_id = Some(knot_id);
                }
            }
            for key in self.boats_on(lp, Holder::Knot(knot_pos)) {
                if let Some(b) = lp.common.lv.bodies.boats.get_mut(key)
                    && b.leash_knot_id.is_none()
                {
                    b.leash_knot_id = Some(knot_id);
                }
            }
        }
        if !attached && !sneaking && knot_hit {
            let player = self.player_center(lp);
            let holder = self.acting_player_uuid(lp);
            for key in existing {
                if self.can_attach_lead(lp, key, player)
                    && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
                {
                    m.extra.leash = Some(Holder::Player);
                    m.extra.leash_player = Some(holder);
                    attached = true;
                }
            }
            attached |= self.take_knot_boats(lp, knot_pos);
        }
        if attached {
            let event_at = if knot_hit {
                [knot.x, knot.y - 0.25, knot.z]
            } else {
                knot_pos.map(|v| f64::from(v) + 0.5)
            };
            self.lead_game_event(lp, "minecraft:block_attach", event_at);
            self.lead_sound("tied", at);
            self.swing_arm(lp);
        }
        attached
    }
}

use sunrise_gameplay_common::game::side_ops::presentation::PresentationSideGameExt as _;

use sunrise_gameplay_common::game::item_use_stacks::ItemUseStacksGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;
