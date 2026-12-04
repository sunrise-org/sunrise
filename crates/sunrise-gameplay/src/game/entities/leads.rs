//! Leads on the game side: putting them on and taking them off mobs
//! (`Entity.interact`'s leash part), fence knots (`LeadItem.useOn` and
//! `LeashFenceKnotEntity.interact`), loading and saving who holds what,
//! breaking, and drawing the rope (`LeashFeatureRenderer`) and the knot.
use super::commands_common::Target;
use crate::game::server_side::lan_entities::commit_next_entity_id;
use mod_api::LootDrops;
use sunrise_core::nbt::Tag;
use sunrise_gameplay_common::game::item_abilities::ability::SHEARS_HARVEST;
#[allow(unused_imports)]
pub(in crate::game) use sunrise_gameplay_common::leash_knot::{
    Knot, held_by_acting_player, resolve_pending_leash, write_mob_leash_tag,
};
use sunrise_items::items::ItemStack;
use sunrise_sim::mobs::leash::{self, Holder};

/// The item context of a leash success (`InteractionResult.Success`): tying
/// held mobs to this one and the holder's detach are `withoutItem`, so item
/// criteria see an empty hand; shears and a new lead keep the used item.
pub(in crate::game) enum LeashInteraction {
    WithItem,
    WithoutItem,
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn lead_sound(&mut self, sound: &str, at: [f64; 3]) {
        self.server_play_sound(&format!("minecraft:item.lead.{sound}"), at, 1.0, 1.0);
    }
    /// The fences the live leads of the level in place hang on, mobs first,
    /// each once.
    pub(in crate::game::server_side) fn lead_fences(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec<[i32; 3]> {
        let mut fences = Vec::new();
        let mobs = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .filter(|m| !m.removed)
            .map(|m| m.extra.leash);
        for holder in mobs.chain(lp.common.lv.entities.boats.iter().map(|b| b.leash)) {
            if let Some(Holder::Knot(p)) = holder
                && !fences.contains(&p)
            {
                fences.push(p);
            }
        }
        fences
    }
    /// `LeashFenceKnotEntity.notifyLeasheeRemoved`: a fence no lead hangs on
    /// any more has lost its knot, with its id. Its UUID goes with the rest
    /// of the dead entities' memory (`prune_entity_memory`).
    pub fn forget_untied_knots(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let fences = self.lead_fences(lp);
        lp.lv.knot_state.knot_ids.retain(|p, _| fences.contains(p));
        #[cfg(feature = "state-digest")]
        if crate::game::state_transcript::is_recording() {
            for knot in lp.common.lv.entities.knots.iter() {
                if !fences.contains(&knot.fence) {
                    crate::game::state_transcript::record_departure(
                        lp.common.lv.dim(),
                        knot.id,
                        "minecraft:leash_knot",
                        Some("discarded"),
                    );
                }
            }
        }
        lp.common
            .lv
            .entities
            .knots
            .retain(|knot| fences.contains(&knot.fence));
    }
    /// `LeashFenceKnotEntity.notifyLeasheeRemoved`: only a knot losing a
    /// holder asks whether it still has another one. The departing entity may
    /// be ticked through a copy, so its old stored payload must not count.
    pub(in crate::game::server_side) fn notify_knot_leashee_removed(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        holder: Option<Holder>,
        departing: u32,
    ) {
        let Some(Holder::Knot(fence)) = holder else {
            return;
        };
        if lp.common.lv.entities.mobs.iter().any(|m| {
            m.core.id != departing && !m.removed && m.extra.leash == Some(Holder::Knot(fence))
        }) || lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .any(|b| b.core.id != departing && b.leash == Some(Holder::Knot(fence)))
        {
            return;
        }
        lp.lv.knot_state.knot_ids.remove(&fence);
        #[cfg(feature = "state-digest")]
        if crate::game::state_transcript::is_recording() {
            for knot in lp.common.lv.entities.knots.iter() {
                if knot.fence == fence {
                    crate::game::state_transcript::record_departure(
                        lp.common.lv.dim(),
                        knot.id,
                        "minecraft:leash_knot",
                        Some("discarded"),
                    );
                }
            }
        }
        lp.common
            .lv
            .entities
            .knots
            .retain(|knot| knot.fence != fence);
    }
    /// `LeashFenceKnotEntity.getOrCreateKnot` → `createKnot`: the first lead
    /// tied to a fence makes its knot, a real entity with its own id (the
    /// shared `Entity.id` counter) and UUID, whether or not anyone tracks
    /// it. A fence that already has one keeps it. Call
    /// [`Self::forget_untied_knots`] before the tie.
    pub fn tie_knot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        fence: [i32; 3],
    ) -> u32 {
        if let Some(&id) = lp.lv.knot_state.knot_ids.get(&fence) {
            return id;
        }
        let id = commit_next_entity_id(&mut self.server.next_entity);
        lp.lv.knot_state.knot_ids.insert(fence, id);
        lp.common.lv.entities.knots.push(Knot {
            attachment_lifetime: Default::default(),
            id,
            join: Default::default(),
            fence,
            fire_ticks: 0,
            invulnerable: false,
            no_gravity: false,
            silent: false,
            glowing: false,
        });
        self.uuid_for(lp, id);
        id
    }
    /// The authoritative fence of an active natural knot, until a last-holder
    /// notification or the tracking cleanup retires its physical owner.
    pub fn natural_knot(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<[i32; 3]> {
        use sunrise_sim::join_seq::residency::table::EntityLookup;
        let EntityLookup::Found {
            location,
            value: Target::Knot(_),
        } = self.server_resident_entity(lp, id)
        else {
            return None;
        };
        if location.owner.dimension != lp.common.lv.dim().key() {
            return None;
        }
        let index = lp.common.lv.entities.knots.locate(location.join)?;
        Some(lp.common.lv.entities.knots[index].fence)
    }

    /// `BlockAttachedEntity.kill`: retire a natural knot before notifying its holders.
    /// Unlike vanilla's object references, this level's leash links name the fence.
    pub(in crate::game) fn kill_natural_knot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        let Some(fence) = self.natural_knot(lp, id) else {
            return false;
        };
        let holder = Some(Holder::Knot(fence));
        let mobs: Vec<_> = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .filter(|mob| !mob.removed && mob.extra.leash == holder)
            .map(|mob| mob.core.id)
            .collect();
        let boats: Vec<_> = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .filter(|boat| boat.leash == holder)
            .map(|boat| boat.core.id)
            .collect();
        lp.lv.knot_state.knot_ids.remove(&fence);
        lp.common.lv.entities.knots.retain(|knot| knot.id != id);
        for id in mobs {
            if lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .any(|mob| mob.core.id == id && mob.extra.leash == holder)
            {
                self.detach_leash(lp, Target::Mob(id), true);
            }
        }
        for id in boats {
            if lp
                .common
                .lv
                .entities
                .boats
                .iter()
                .any(|boat| boat.core.id == id && boat.leash == holder)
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
        lp: &'a crate::game::server_side::ServerTurn,
    ) -> impl Iterator<Item = u32> + 'a {
        lp.common.lv.entities.knots.iter().map(|knot| knot.id)
    }
    /// The ids of the level's natural knots that a lead still holds, in the
    /// order they were made.
    pub(in crate::game::server_side) fn natural_knot_ids(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec<u32> {
        let mut ids: Vec<u32> = self.natural_knot_id_iter(lp).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    /// BlockAttachedEntity.tick / LeashFenceKnotEntity.survives for explicitly loaded knots.
    pub(in crate::game::server_side) fn tick_explicit_knots(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let ticking = self.entity_ticking_area(lp);
        let world = &lp.common.lv.world;
        let facts = self.common.res.facts();
        let fences = self.common.res.items().block_tags.get("minecraft:fences");
        let mut untied = Vec::new();
        #[cfg(feature = "state-digest")]
        let dim = lp.common.lv.dim();
        lp.lv.others.0.retain_mut(|knot| {
            let Some(check) = knot.knot_check.as_mut() else {
                return true;
            };
            let at = sunrise_core::position::BlockPos::containing(knot.position);
            if !ticking(at.x, at.z) || !world.chunks.contains_key(&(at.x >> 4, at.z >> 4)) {
                return true;
            }
            crate::game::record_turn!(dim, knot.id, "minecraft:leash_knot", None);
            // Vanilla compares the old postincrement value: first check is tick 101.
            if *check >= 100 {
                *check = 0;
                let state = facts.get(world.block(at.x, at.y, at.z));
                if !fences.is_some_and(|f| f.contains(&*state.name)) {
                    untied.push(knot.position.components());
                    crate::game::record_departure!(
                        dim,
                        knot.id,
                        "minecraft:leash_knot",
                        Some("discarded")
                    );
                    return false;
                }
            } else {
                *check += 1;
            }
            true
        });
        // LeashFenceKnotEntity.dropItem plays LEAD_UNTIED; it drops no lead item.
        for at in untied {
            self.lead_sound("untied", at);
        }
    }
    /// `Leashable.canHaveALeashAttachedTo` for the mob at `index` and a
    /// holder whose box centre is `center`: within the species' snapping
    /// range and leashable.
    pub fn can_attach_lead(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        index: usize,
        center: glam::DVec3,
    ) -> bool {
        leash::can_have_a_leash_attached(
            &lp.common.lv.entities.mobs[index],
            sunrise_core::geometry::Vec3::new(center.x, center.y, center.z),
        )
    }
    /// `Entity.gameEvent(event, player)` for a lead: the acting player is the source.
    pub(in crate::game) fn lead_game_event(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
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
        lp: &mut crate::game::server_side::ServerTurn,
        center: glam::DVec3,
        to: Holder,
        skip: Option<usize>,
    ) -> bool {
        let knot_id = match to {
            Holder::Knot(fence) => lp.lv.knot_state.knot_ids.get(&fence).copied(),
            _ => None,
        };
        let mut any = false;
        for j in self.player_leashed(lp, center) {
            if Some(j) != skip && self.can_attach_lead(lp, j, center) {
                lp.common.lv.entities.mobs[j].extra.leash = Some(to);
                lp.common.lv.entities.mobs[j].extra.leash_knot_id = knot_id;
                any = true;
            }
        }
        // The boats on the player's lead too (game/entities/boat_leads.rs).
        any | self.tie_player_boats(lp, center, to)
    }
    pub(in crate::game) fn player_center(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> glam::DVec3 {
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
        lp: &crate::game::server_side::ServerTurn,
        around: glam::DVec3,
    ) -> Vec<usize> {
        let acting = self.acting_uuid(lp);
        (0..lp.common.lv.entities.mobs.len())
            .filter(|&i| {
                let m = &lp.common.lv.entities.mobs[i];
                held_by_acting_player(m.extra.leash, m.extra.leash_player, acting)
                    && (m.core.position.x - around.x).abs() <= 16.0
                    && (m.core.position.y - around.y).abs() <= 16.0
                    && (m.core.position.z - around.z).abs() <= 16.0
            })
            .collect()
    }
    /// `Entity.spawnAtLocation(level, Items.LEAD)`: the item entity draws its
    /// motion from its own random, not the level's.
    pub(in crate::game::server_side) fn drop_lead_item(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: [f64; 3],
    ) {
        self.spawn_item_own(lp, ItemStack::new("minecraft:lead", 1), at, 10);
    }
    /// `Leashable.dropLeash` / `removeLeash`: the lead falls as an item.
    pub fn break_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        drop: bool,
        sound: bool,
    ) {
        self.drop_leash(lp, id, drop, sound, false);
    }
    /// `Leashable.tickLeash` ending a lead: a dying mob's falls as an item only under
    /// `entity_drops`, else it is `removeLeash`.
    pub(in crate::game::server_side) fn tick_break_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        drop: bool,
        sound: bool,
    ) {
        let dying = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| m.core.id == id && !m.alive());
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
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> bool {
        let center = self.player_center(lp);
        let mobs: Vec<u32> = self
            .player_leashed(lp, center)
            .into_iter()
            .map(|i| lp.common.lv.entities.mobs[i].core.id)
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
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        holder: Holder,
        player: Option<[i32; 4]>,
    ) -> bool {
        let knot_id = match holder {
            Holder::Knot(fence) => lp.lv.knot_state.knot_ids.get(&fence).copied(),
            _ => None,
        };
        match target {
            Target::Mob(id) => {
                let Some(m) = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter_mut()
                    .find(|m| m.core.id == id)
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
                let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .boats
                    .iter()
                    .position(|b| b.core.id == id)
                else {
                    return false;
                };
                let old = lp.common.lv.entities.boats[i].leash;
                lp.common.lv.entities.boats.update(i, |b| {
                    b.leash = Some(holder);
                    b.leash_knot_id = knot_id;
                    b.leash_player = player;
                    b.leash_pending = None;
                });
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
    pub fn detach_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        target: Target,
        drop: bool,
    ) -> bool {
        match target {
            Target::Mob(id) => {
                let held = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .any(|m| m.core.id == id && m.extra.leash.is_some());
                if held {
                    self.break_leash(lp, id, drop, false);
                }
                held
            }
            Target::Boat(id) => {
                let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .boats
                    .iter()
                    .position(|b| b.core.id == id)
                else {
                    return false;
                };
                let held = lp.common.lv.entities.boats[i].leash.is_some();
                self.release_stored_boat_leash(lp, i, drop);
                held
            }
            _ => false,
        }
    }
    /// `break_leash` by the acting player's use (untying it, shears).
    pub(in crate::game) fn break_leash_used(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        drop: bool,
    ) {
        self.drop_leash(lp, id, drop, false, true);
    }
    pub(in crate::game::server_side) fn drop_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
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
        let Some((at, kind, holder)) = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|m| m.core.id == id)
            .and_then(|m| {
                let holder = m.extra.leash;
                sunrise_sim::mobs::leash::remove(m)?;
                Some((
                    [m.core.position.x, m.core.position.y, m.core.position.z],
                    sunrise_gameplay_common::game::native_hooks::mob_kind(m),
                    holder,
                ))
            })
        else {
            return;
        };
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
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        source: Option<Target>,
    ) -> bool {
        if let Some(fence) = self.natural_knot(lp, id) {
            let at = leash::knot_state(fence).position.components();
            lp.lv.knot_state.knot_ids.remove(&fence);
            #[cfg(feature = "state-digest")]
            if crate::game::state_transcript::is_recording()
                && lp.common.lv.entities.knots.iter().any(|k| k.id == id)
            {
                crate::game::state_transcript::record_departure(
                    lp.common.lv.dim(),
                    id,
                    "minecraft:leash_knot",
                    Some("killed"),
                );
            }
            lp.common.lv.entities.knots.retain(|k| k.id != id);
            if !lp.lv.knot_state.broken_knots.contains(&fence) {
                lp.lv.knot_state.broken_knots.push(fence);
            }
            self.entity_killed_event_by(lp, at, source);
            self.lead_sound("untied", at);
            return true;
        }
        if let Some(i) = lp
            .lv
            .others
            .0
            .iter()
            .position(|o| o.id == id && o.kind == "minecraft:leash_knot")
        {
            let knot = lp.lv.others.0.remove(i);
            crate::game::record_departure!(
                lp.common.lv.dim(),
                knot.id,
                "minecraft:leash_knot",
                Some("killed")
            );
            let at = knot.position.components();
            self.entity_killed_event_by(lp, at, source);
            self.lead_sound("untied", at);
            return true;
        }
        false
    }
    /// Holders read from a save become real once the entity is found; a
    /// holder that never shows up drops the lead after 100 ticks.
    pub fn tick_leads(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if !lp.lv.knot_state.broken_knots.is_empty() {
            let fences = std::mem::take(&mut lp.lv.knot_state.broken_knots);
            let drop = self
                .common
                .ui
                .rules
                .bool_at(sunrise_game_data::gamerules::vanilla::ENTITY_DROPS);
            for fence in fences {
                let live_id = lp.lv.knot_state.knot_ids.get(&fence).copied();
                let mobs: Vec<u32> = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .filter(|m| {
                        !m.removed
                            && m.extra.leash == Some(Holder::Knot(fence))
                            && (live_id.is_none() || m.extra.leash_knot_id != live_id)
                    })
                    .map(|m| m.core.id)
                    .collect();
                for mob_id in mobs {
                    self.break_leash(lp, mob_id, drop, false);
                }
                let boats: Vec<usize> = self
                    .boats_on(lp, Holder::Knot(fence))
                    .into_iter()
                    .filter(|&i| {
                        live_id.is_none() || lp.common.lv.entities.boats[i].leash_knot_id != live_id
                    })
                    .collect();
                for boat_idx in boats {
                    self.release_stored_boat_leash(lp, boat_idx, drop);
                }
            }
        }
        // A corpse gone without dropping its lead takes its killer along.
        // Only this level's: the others' mobs aren't in place.
        if !self.server.lead_killers.is_empty() {
            let (mobs, dim) = (&lp.common.lv.entities.mobs, lp.common.lv.dim());
            self.server.lead_killers.retain(|id, (_, at)| {
                *at != dim || mobs.iter().any(|m| m.core.id == *id && !m.removed)
            });
        }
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
        for i in 0..lp.common.lv.entities.mobs.len() {
            let Some(pending) = lp.common.lv.entities.mobs[i].extra.leash_pending else {
                continue;
            };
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
                let m = &mut lp.common.lv.entities.mobs[i];
                if h == Holder::Player {
                    m.extra.leash_player = player;
                }
                m.extra.leash = Some(h);
                m.extra.leash_knot_id = knot_id;
                m.extra.leash_pending = None;
            } else if lp.common.lv.entities.mobs[i].age > 100 {
                lp.common.lv.entities.mobs[i].extra.leash_pending = None;
                let at = [
                    lp.common.lv.entities.mobs[i].core.position.x,
                    lp.common.lv.entities.mobs[i].core.position.y,
                    lp.common.lv.entities.mobs[i].core.position.z,
                ];
                self.drop_lead_item(lp, at);
            }
        }
    }
    /// The `leash` tag of a mob about to be saved.
    pub(in crate::game::server_side) fn write_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        tag: &mut Tag,
        id: u32,
    ) {
        let Some(m) = self.common.mob_object(&lp.common, id) else {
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
    pub fn interact_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        item: &str,
    ) -> bool {
        self.interact_leash_with_item_context(lp, index, item)
            .is_some()
    }
    /// `LeadItem.useOn` on the fence the crosshair hits.
    pub(in crate::game::server_side) fn interact_knot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> bool {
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
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        item: &str,
    ) -> Option<LeashInteraction> {
        let sneaking = self.server_acting_sneak(lp);
        let id = lp.common.lv.entities.mobs[index].core.id;
        let at = lp.common.lv.entities.mobs[index].center();
        if !lp.common.lv.entities.mobs[index].alive() {
            return None;
        }
        // Sneaking with mobs in hand: tie them to this one.
        if sneaking
            && leash::can_be_leashed(&lp.common.lv.entities.mobs[index])
            && !lp.common.lv.entities.mobs[index].is_baby()
        {
            let b = lp.common.lv.entities.mobs[index].bounds();
            let (lo, hi) = (b.min_position(), b.max_position());
            let center = glam::DVec3::new(
                (lo.x + hi.x) / 2.0,
                (lo.y + hi.y) / 2.0,
                (lo.z + hi.z) / 2.0,
            );
            if self.tie_player_leads(lp, center, Holder::Mob(id), Some(index)) {
                self.lead_game_event(lp, "minecraft:entity_action", at);
                self.lead_sound("tied", at);
                return Some(LeashInteraction::WithoutItem);
            }
        }
        if self.held_shears(lp, SHEARS_HARVEST) {
            let mut dropped = false;
            if lp.common.lv.entities.mobs[index].extra.leash.is_some() {
                self.break_leash_used(lp, id, true);
                dropped = true;
            }
            let others: Vec<u32> = lp
                .common
                .lv
                .entities
                .mobs
                .iter()
                .filter(|m| m.extra.leash == Some(Holder::Mob(id)))
                .map(|m| m.core.id)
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
        if held_by_acting_player(
            lp.common.lv.entities.mobs[index].extra.leash,
            lp.common.lv.entities.mobs[index].extra.leash_player,
            acting,
        ) {
            let creative = lp.common.pl.creative;
            self.break_leash_used(lp, id, !creative);
            self.lead_game_event(lp, "minecraft:entity_interact", at);
            self.lead_sound("untied", at);
            return Some(LeashInteraction::WithoutItem);
        }
        if item == "minecraft:lead" {
            let center = self.player_center(lp);
            if self.can_attach_lead(lp, index, center) {
                if lp.common.lv.entities.mobs[index].extra.leash.is_some() {
                    self.break_leash_used(lp, id, true);
                }
                let holder = self.acting_player_uuid(lp);
                // LeashData.setLeashHolder: a holder still waiting in the save
                // is forgotten, so it can neither take over nor drop a lead.
                let extra = &mut lp.common.lv.entities.mobs[index].extra;
                extra.leash = Some(Holder::Player);
                extra.leash_pending = None;
                extra.leash_player = Some(holder);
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
    pub fn use_knot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        knot_pos: [i32; 3],
        knot_hit: bool,
    ) -> bool {
        let knot = leash::knot_state(knot_pos).center;
        let center = glam::DVec3::new(knot.x, knot.y, knot.z);
        let at = [center.x, center.y, center.z];
        let existing: Vec<usize> = (0..lp.common.lv.entities.mobs.len())
            .filter(|&i| lp.common.lv.entities.mobs[i].extra.leash == Some(Holder::Knot(knot_pos)))
            .collect();
        let existing_boats = self.boats_on(lp, Holder::Knot(knot_pos));
        let held_item = self.common.held(&lp.common).map(|s| s.item.to_string());
        let sneaking = self.server_acting_sneak(lp);
        // Shears snip every lead on the knot.
        if knot_hit && self.held_shears(lp, SHEARS_HARVEST) {
            for i in existing {
                let id = lp.common.lv.entities.mobs[i].core.id;
                self.break_leash_used(lp, id, true);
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
        for j in in_hand {
            if self.can_attach_lead(lp, j, center) {
                lp.common.lv.entities.mobs[j].extra.leash = Some(Holder::Knot(knot_pos));
                attached_mobs.push(j);
                attached = true;
            }
        }
        if attached {
            let knot_id = self.tie_knot(lp, knot_pos);
            for j in attached_mobs {
                lp.common.lv.entities.mobs[j].extra.leash_knot_id = Some(knot_id);
            }
            for i in self.boats_on(lp, Holder::Knot(knot_pos)) {
                if lp.common.lv.entities.boats[i].leash_knot_id.is_none() {
                    lp.common
                        .lv
                        .entities
                        .boats
                        .update(i, |b| b.leash_knot_id = Some(knot_id));
                }
            }
        }
        if !attached && !sneaking && knot_hit {
            let player = self.player_center(lp);
            let holder = self.acting_player_uuid(lp);
            for i in existing {
                if self.can_attach_lead(lp, i, player) {
                    lp.common.lv.entities.mobs[i].extra.leash = Some(Holder::Player);
                    lp.common.lv.entities.mobs[i].extra.leash_player = Some(holder);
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
