use super::*;
use crate::game::server_side::players::{ServerPlayersRef, turn_body_parts, turn_body_view};
use crate::game::server_side::{Players, ServerPlayers, ServerTurn};
use sunrise_sim::lan::guest::Guest;
use sunrise_sim::lan::{GuestRead, HealthApply, PlayerBodies as _};

/// The record of the player the acting turn put aside: the actor's, or the console's.
fn outer_of(players: &mut Players) -> &mut PlayerRecord {
    players
        .outer_record_mut()
        .expect("a guest turn keeps its outer player's record")
}

/// Bring a value in from the hub row for a turn: the row takes the lender's, the outer box the guest box's stale one.
fn rotate_in<T>(guest: &mut T, outer: &mut T, row: &mut T) {
    std::mem::swap(row, outer);
    std::mem::swap(outer, guest);
}

/// The reverse of `rotate_in`: the lender's value back to its box, the guest's to the row.
fn rotate_out<T>(guest: &mut T, outer: &mut T, row: &mut T) {
    std::mem::swap(outer, row);
    std::mem::swap(row, guest);
}

/// Exchange a suspended guest's own values with what its hub row holds while that guest is
/// the player in place: its boxes hold the lender's (the host's) and its row its own, or the
/// reverse. Used when a nested turn puts the guest aside and when it comes back.
fn swap_rested_fields(
    boxes: &mut PlayerRecord,
    level: &mut sunrise_gameplay_common::game::Level,
    g: &mut Guest,
) {
    let c = &mut *boxes.common;
    std::mem::swap(&mut c.adv_progress, &mut g.advancements);
    std::mem::swap(&mut c.adv_changed, &mut g.advancements_changed);
    std::mem::swap(&mut c.adv_unlocked, &mut g.recipes_unlocked);
    std::mem::swap(&mut c.potion_effects, &mut g.effects);
    swap_book(level, g);
}

/// The recipe book, saved NBT and last death the level holds, against the guest's.
fn swap_book(level: &mut sunrise_gameplay_common::game::Level, g: &mut Guest) {
    std::mem::swap(&mut level.recipe_book, &mut g.recipe_book);
    std::mem::swap(&mut level.player_extra, &mut g.saved);
    std::mem::swap(&mut level.last_death, &mut g.last_death);
}

#[derive(Clone, Copy)]
enum Way {
    In,
    Out,
}

fn rotate<T>(way: Way, guest: &mut T, outer: &mut T, row: &mut T) {
    match way {
        Way::In => rotate_in(guest, outer, row),
        Way::Out => rotate_out(guest, outer, row),
    }
}

/// The guest's potion effects, against the outer player's and its row's.
fn rotate_effects(way: Way, lp: &mut ServerTurn, outer: &mut PlayerRecord, g: &mut Guest) {
    let (lc, c) = (&mut *lp.common.pl, &mut *outer.common);
    rotate(
        way,
        &mut lc.potion_effects,
        &mut c.potion_effects,
        &mut g.effects,
    );
}

/// The guest's advancement progress, changes and unlocked recipes, against the outer player's and its row's.
fn rotate_progress(way: Way, lp: &mut ServerTurn, outer: &mut PlayerRecord, g: &mut Guest) {
    let (lc, c) = (&mut *lp.common.pl, &mut *outer.common);
    rotate(
        way,
        &mut lc.adv_progress,
        &mut c.adv_progress,
        &mut g.advancements,
    );
    rotate(
        way,
        &mut lc.adv_changed,
        &mut c.adv_changed,
        &mut g.advancements_changed,
    );
    rotate(
        way,
        &mut lc.adv_unlocked,
        &mut c.adv_unlocked,
        &mut g.recipes_unlocked,
    );
}

/// The outer player's row-held state back from its roster row, when it is a guest.
fn resume_outer_row(
    host: &mut LanHost,
    players: &mut Players,
    level: &mut sunrise_gameplay_common::game::Level,
    outer_conn: Option<u32>,
) {
    if let Some(ai) = outer_conn.and_then(|a| host.hub.guests.connection_index(a)) {
        host.hub.guests.update(ai, |ga| {
            swap_rested_fields(outer_of(players), level, ga);
        });
    }
}

/// The outer player's ender chest open again where it was, and its record no longer parked.
fn reopen_outer_ender(
    players: &mut Players,
    world: &mut sunrise_level::world::World,
    host_ender: Option<(i32, i32, i32)>,
) {
    let outer = outer_of(players);
    if let Some(key) = host_ender {
        world
            .block_entities
            .insert(key, BlockEntity::Chest(outer.server.ender_items.clone()));
        outer.server.ender_open = Some(key);
    }
    outer.server.parked_in = None;
}

/// The outer player's turn state in `lp` with the guest's body in it, the guest's boxes in the outer record.
fn view_as_outer(players: &mut Players, lp: &mut ServerTurn) {
    let outer = outer_of(players);
    std::mem::swap(&mut outer.common, &mut lp.common.pl);
    std::mem::swap(&mut outer.server, &mut lp.pl);
    std::mem::swap(&mut outer.common.player, &mut lp.common.pl.player);
    players.set_outer_view(true);
}

/// The reverse of `view_as_outer`.
fn view_as_guest(players: &mut Players, lp: &mut ServerTurn) {
    players.set_outer_view(false);
    let outer = outer_of(players);
    std::mem::swap(&mut outer.common.player, &mut lp.common.pl.player);
    std::mem::swap(&mut outer.server, &mut lp.pl);
    std::mem::swap(&mut outer.common, &mut lp.common.pl);
}

/// How far a turn's setup got, in the order it ran; an unwinding setup undoes the stages reached, last first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Setup {
    Lent,
    Extracted,
    Parked,
    OuterRow,
    Projected,
    Loaned,
    Attached,
    Mounted,
    Effected,
    OuterOut,
    Booked,
    OuterLoaned,
    Settled,
    Acting,
}

/// What a guest's body held when its turn began; the resting body goes back to it at exit.
struct TurnBaseline {
    position: [f64; 3],
    on_ground: bool,
    yaw: f32,
    pitch: f32,
    sprinting: bool,
    vehicle: Option<u32>,
    teleports: i32,
}

impl TurnBaseline {
    fn of(lp: &ServerTurn, teleports: i32) -> Self {
        let body = turn_body_view(&lp.common.pl, &lp.pl).body;
        Self {
            position: body.position(),
            on_ground: body.on_ground(),
            yaw: lp.common.pl.yaw,
            pitch: lp.common.pl.pitch,
            sprinting: body.sprinting(),
            vehicle: lp.common.pl.riding,
            teleports,
        }
    }

    /// Where the resting body belongs: the position the hub corrected the guest to during the turn, else the turn's start.
    fn rest(&self, row: &Guest) -> [f64; 3] {
        if row.teleport_counter == self.teleports {
            self.position
        } else {
            row.last_reported.0
        }
    }

    /// The body goes back to `at` and the baseline's ground flag.
    fn restore(&self, body: &mut PlayerMotion, at: [f64; 3]) {
        let [x, y, z] = at;
        body.position = Vec3::new(x, y, z);
        body.ground.on_ground = self.on_ground;
    }
}

#[cfg(test)]
thread_local! {
    static FAULT_AFTER: std::cell::Cell<Option<Setup>> = const { std::cell::Cell::new(None) };
}

/// Records that the setup reached `next`; a test can make it fault right there.
fn reach(stage: &mut Setup, next: Setup) {
    *stage = next;
    #[cfg(test)]
    {
        if FAULT_AFTER.get() == Some(next) {
            FAULT_AFTER.set(None);
            std::panic::panic_any("setup fault");
        }
    }
}

type ExitFault = Box<dyn std::any::Any + Send>;

impl crate::game::ServerGame<'_> {
    /// `as_player`, with the system messages the guest's action earns (the
    /// `player::sendSystemMessage` of a packet handler) sent to that guest.
    pub fn as_player_messaged<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        // The outer capture comes back even when `f` panics (a native callback can), so later
        // feedback isn't trapped in this guest's capture. What the guest was already told still
        // reaches them before the panic goes on, after `as_player` has restored the swap.
        let (result, lines) =
            self.as_player(lp, conn, |game, lp| game.capture_guest_messages(lp, f))?;
        self.send_guest_messages(conn, lines);
        match result {
            Ok(result) => self.server.lan.is_some().then_some(result),
            Err(payload) => {
                // `f`'s panic was caught inside the turn, which ended cleanly: record it here.
                self.record_interrupted_turn(conn);
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Restore the outer chat capture before the guest swap is unwound.
    pub(in crate::game) fn capture_guest_messages<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> (std::thread::Result<R>, Vec<sunrise_game_data::text::Text>) {
        let outer = self.server.chat_capture.replace(Vec::new());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, lp)));
        let lines = std::mem::replace(&mut self.server.chat_capture, outer).unwrap_or_default();
        (result, lines)
    }
    pub(in crate::game) fn send_guest_messages(
        &self,
        conn: u32,
        lines: Vec<sunrise_game_data::text::Text>,
    ) {
        if let Some(host) = self.server.lan.as_ref() {
            for line in lines {
                host.hub.send_to(
                    conn,
                    &C::SystemChat(play::SystemChat {
                        content: sunrise_sim::lan::data::component_nbt(&line.component()),
                        overlay: false,
                    }),
                );
            }
        }
    }

    /// Resolve a recorded player entity id even when a nested turn has put that player
    /// aside: a suspended guest is a parked guest in the hub (see [`Self::outer_depth`]); the
    /// host's or console's player is the spare.
    pub fn combat_player(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<CombatPlayer<'_>> {
        if lp
            .common
            .pl
            .player
            .as_ref()
            .is_some_and(|p| p.entity_id as u32 == id)
        {
            return Some(CombatPlayer::InPlace);
        }
        let host = self.server.lan.as_ref()?;
        if let Some(spare) = self.server.players.console().filter(|spare| {
            spare
                .common
                .player
                .as_ref()
                .is_some_and(|p| p.entity_id as u32 == id)
        }) {
            return Some(CombatPlayer::Spare(spare));
        }
        host.hub
            .guests
            .iter()
            .find(|g| g.entity_id as u32 == id)
            .and_then(|g| GuestRead::of(g, &self.server.players))
            .map(CombatPlayer::Parked)
    }
    /// How far out an open turn has put the guest `conn` aside: the outer player of the
    /// turn at that depth (0 is the host's or console's player). None for a guest that is
    /// not suspended in a turn.
    pub(in crate::game) fn outer_depth(&self, conn: u32) -> Option<usize> {
        let swaps = &self.server.lan_guest_swaps;
        let at = swaps.iter().position(|&c| c == conn)?;
        (at + 1 < swaps.len()).then_some(at + 1)
    }
    /// A parked guest's boxes in the host, unless an open turn has put the guest aside: the
    /// record of a guest's combat is read only where the guest is not mid-turn.
    pub(in crate::game) fn resting_boxes(&self, conn: u32) -> Option<&PlayerRecord> {
        if self.outer_depth(conn).is_some() {
            return None;
        }
        self.server.players.by_conn(self.server.lan.as_ref()?, conn)
    }
    /// The depth of a player [`Self::combat_player`] found, when it is suspended in a turn.
    pub(in crate::game) fn displaced_depth(&self, player: &CombatPlayer<'_>) -> Option<usize> {
        match player {
            CombatPlayer::InPlace => None,
            CombatPlayer::Spare(_) => Some(0),
            CombatPlayer::Parked(guest) => self.outer_depth(guest.conn),
        }
    }
    /// The boxes of the player suspended `depth` turns out.
    pub(in crate::game) fn outer_boxes(&self, depth: usize) -> Option<&PlayerRecord> {
        let host = self.server.lan.as_ref()?;
        match depth.checked_sub(1) {
            None => self.server.players.console(),
            Some(out) => self
                .server
                .players
                .by_conn(host, *self.server.lan_guest_swaps.get(out)?),
        }
    }
    pub(in crate::game) fn outer_boxes_mut(&mut self, depth: usize) -> Option<&mut PlayerRecord> {
        let out = depth
            .checked_sub(1)
            .map(|out| self.server.lan_guest_swaps.get(out).copied());
        match out {
            None => self.server.players.console_mut(),
            Some(conn) => self
                .server
                .players
                .by_conn_mut(self.server.lan.as_ref()?, conn?),
        }
    }
    /// The body of the player suspended `depth` turns out, in its boxes.
    pub(in crate::game) fn outer_body(&self, depth: usize) -> Option<&PlayerMotion> {
        self.outer_boxes(depth)?.common.player.as_deref()
    }
    /// The guest whose hub row holds the effects, advancements and recipes of the player suspended `depth` turns out.
    pub(in crate::game) fn outer_items_conn(&self, depth: usize) -> Option<u32> {
        match depth.checked_sub(1) {
            None => self.server.lan_guest_swaps.last().copied(),
            Some(out) => self.server.lan_guest_swaps.get(out).copied(),
        }
    }
    /// The connection of the turn at `depth`: the guest whose turn put the outer player aside.
    pub(in crate::game) fn borrower_at(&self, depth: usize) -> Option<u32> {
        self.server.lan_guest_swaps.get(depth).copied()
    }
    /// `ServerLevel.players()` in turn: the host's own player, then each
    /// guest in the level in place with their state swapped in (`as_player`).
    /// What reaches the players around a point (a beacon's powers, a splash
    /// potion, a warden's darkness, an elder guardian's curse) lands on each
    /// of them, not only on the host. A server has no player of its own.
    pub fn for_each_player(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut f: impl FnMut(&mut Self, &mut crate::game::server_side::ServerTurn),
    ) {
        if lp.common.pl.player.is_some() && !lp.pl.lan_acting_fake {
            f(self, lp);
        }
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let conns: Vec<u32> = host
            .hub
            .guests
            .iter()
            .filter(|g| {
                host.hub.here(g)
                    && g.loaded
                    && players.body_view(g.player).is_some_and(|b| !b.death.dead)
            })
            .map(|g| g.conn)
            .collect();
        for conn in conns {
            self.as_player(lp, conn, &mut f);
        }
    }
    /// A guest's turn, type-erased so every caller shares it: its state in place, the outer player's back on every exit.
    pub(in crate::game) fn guest_turn(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        conn: u32,
        outer_dimension: Dim,
        run: &mut dyn FnMut(&mut Self, &mut crate::game::server_side::ServerTurn),
    ) -> Result<Option<ExitFault>, TurnRefused> {
        let spawn_protection = self.server.lan.as_ref().and_then(|host| {
            host.hub
                .guests
                .get(i)
                .and_then(|g| self.spawn_protection_for(host, g.uuid))
        });
        let outer_body = BuildingPlayer {
            conn: lp.pl.lan_acting,
            dimension: outer_dimension,
            bounds: lp
                .common
                .pl
                .player
                .as_ref()
                .filter(|p| {
                    !lp.pl.lan_acting_fake
                        && !self.common.spectator(&lp.common)
                        && !p.health.dead_or_dying()
                })
                .map(|p| PlayerMotion::bounds(p)),
            borrowed: true,
        };
        // Joined-shell tests still install console bodies directly.
        if cfg!(not(any(test, feature = "test-support"))) {
            self.debug_assert_console_lease(lp);
        }
        let Some(host) = self.server.lan.as_mut() else {
            return Err(TurnRefused::Gone);
        };
        if host.hub.guests.get(i).is_none_or(|g| g.conn != conn) {
            return Err(TurnRefused::Gone);
        }
        // An active guest's row holds an outer player's effects, advancements and recipes, not theirs.
        if self.server.lan_guest_swaps.contains(&conn) {
            return Err(TurnRefused::Nested);
        }
        let other_boxes = lp.pl.lan_building_boxes.0.for_turn(
            conn,
            Some(outer_body),
            building_players(
                host,
                &crate::game::server_side::players::ServerPlayersRef::new(
                    &self.server.players,
                    &lp.common.pl,
                    &lp.pl,
                ),
            ),
        );
        let player_key = host.hub.guests[i].player;
        let at_rest = self.server.players.body_view(player_key);
        let fresh = at_rest.is_some_and(|b| b.body.motion().is_none());
        let loaded_cooldown = (fresh && at_rest.is_some_and(|b| b.carry.loaded_body.is_some()))
            .then(|| {
                host.hub.guests[i]
                    .saved
                    .as_ref()
                    .and_then(|tag| sunrise_sim::save::number(tag.get("PortalCooldown")))
                    .unwrap_or(0) as i32
            });
        let carry_before = at_rest.filter(|_| fresh).map(|b| b.carry.clone());
        if fresh && let Some(mut body) = self.server.players.body_parts(player_key) {
            super::guest_body::initialize(self.common.motion, &host.hub.guests[i], &mut body);
        }
        // Refusal must leave canonical records and loan state untouched.
        if self
            .server
            .players
            .body_view(player_key)
            .is_none_or(|b| b.body.motion().is_none())
        {
            return Err(TurnRefused::Gone);
        }
        let outer_conn = lp.pl.lan_acting;
        let Ok(ticket) = self.server.players.enter(player_key, lp) else {
            return Err(TurnRefused::Gone);
        };
        self.server.lan_guest_swaps.push(conn);
        // `ServerPlayer.permissions()`: the guest's own command level for its
        // turn, so game-master checks see it (not the host's).
        let permission = std::mem::replace(
            &mut self.common.ui.registries.permission,
            host.hub.guests[i].permission,
        );
        // The guest's boxes are in the game's place and the outer player's in its slot.
        let (outer_reach, swings, host_ender) = {
            let outer = outer_of(&mut self.server.players);
            (
                (outer.common.entity_reach, outer.common.block_reach),
                outer.common.swings_started,
                outer.server.ender_open,
            )
        };
        let level_spawn = self.common.level.spawn;
        // Each stage the setup reaches is undone, last first, if it unwinds.
        let mut stage = Setup::Lent;
        let mut baseline = None;
        let mut projection = None;
        let region = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            host.hub.guests[i].residency.extract();
            reach(&mut stage, Setup::Extracted);
            {
                let outer = outer_of(&mut self.server.players);
                outer.server.parked_in = Some(outer_dimension);
                crate::game::server_side::storage_server::close_ender_chest_of(
                    &mut lp.common.lv.world,
                    &mut outer.server,
                );
            }
            reach(&mut stage, Setup::Parked);
            match outer_conn.and_then(|a| host.hub.guests.connection_index(a)) {
                Some(ai) => host.hub.guests.update(ai, |ga| {
                    let outer = outer_of(&mut self.server.players);
                    swap_rested_fields(outer, &mut self.common.level, ga);
                }),
                None => debug_assert!(outer_conn.is_none(), "an acting guest is in the hub"),
            }
            reach(&mut stage, Setup::OuterRow);
            projection = Some((
                self.common.level.player_impulse_grace.take(),
                self.common.level.player_fall_particles.take(),
            ));
            reach(&mut stage, Setup::Projected);
            lp.common.pl.hook.begin_loan();
            reach(&mut stage, Setup::Loaned);
            if let Some(cooldown) = loaded_cooldown {
                lp.common.pl.portal_player.cooldown = cooldown;
            }
            if fresh {
                // A new body (joined, respawned, changed level): nothing on it yet,
                // its effects' modifiers and armor protection included.
                lp.pl.last_equipment = None;
                lp.common.pl.potion_protection_for = Default::default();
                lp.common.pl.potion_enchant_modifiers = Default::default();
                lp.pl.sculk_steps = Default::default();
                lp.pl.sculk_last_health = Default::default();
                lp.pl.sculk_mount = Default::default();
                // A new ServerPlayer has everything to record again.
                lp.pl.score_recorded = Default::default();
            }
            lp.common.pl.player_attachments =
                std::mem::take(host.hub.guests.attachments_mut(conn).unwrap());
            reach(&mut stage, Setup::Attached);
            self.server.sculk.exchange_player_mount(
                &mut lp.pl.sculk_mount,
                &mut outer_of(&mut self.server.players).server.sculk_mount,
            );
            reach(&mut stage, Setup::Mounted);
            // The guest's own CombatTracker: damage to them is not the host's.
            // A new body starts with no record of the last one.
            if fresh {
                lp.pl.combat.0.start_over();
            } else {
                lp.pl.combat.0.start();
            }
            host.hub.guests.update(i, |g| {
                rotate_effects(Way::In, lp, outer_of(&mut self.server.players), g)
            });
            reach(&mut stage, Setup::Effected);
            let g = &host.hub.guests[i];
            let (yaw, pitch) = (lp.common.pl.yaw, lp.common.pl.pitch);
            let abilities = g.abilities;
            let spectator = g.spectator();
            // `ServerPlayer.isInvulnerableTo`'s connection term, as of now.
            let client_loaded = g.client_loaded(turn_body_view(&lp.common.pl, &lp.pl));
            let motion = lp
                .common
                .pl
                .player
                .as_mut()
                .expect("a guest takes its turn with a body");
            motion.entity_id = g.entity_id;
            motion.yaw = yaw;
            motion.pitch = pitch;
            motion.spectator = spectator;
            motion.local_spectator = spectator;
            motion.may_fly = abilities.may_fly;
            motion.flying = abilities.flying;
            motion.flying_speed = abilities.flying_speed;
            // A player frozen for a hand-over must keep its saved record unchanged.
            motion.invulnerable = abilities.invulnerable || g.handover.is_some();
            motion.client_loaded = client_loaded;
            // The mods' collision exclusions are the guest's (#3717).
            motion
                .collision_exclusions
                .clone_from(&lp.pl.presence.collision_exclusions);
            // A pending max-health change has not reached onAttributeUpdated, so only a differing health is set.
            turn_body_parts(&mut lp.common.pl, &mut lp.pl)
                .body
                .settle(HealthApply::IfChanged);
            baseline = Some(TurnBaseline::of(lp, host.hub.guests[i].teleport_counter));
            match outer_conn {
                Some(acting) => {
                    if let Some(guest) = host.hub.guest(acting) {
                        guest.residency.extract();
                    }
                }
                None => self.common.resident_entities.local_player.extract(),
            }
            reach(&mut stage, Setup::OuterOut);
            let g = &host.hub.guests[i];
            let eye = g.eye_height(turn_body_view(&lp.common.pl, &lp.pl));
            lp.common.pl.eye = eye as f32;
            lp.pl.acting_abilities = Some(g.abilities);
            // Until the reach is worked out below, the turn sees the outer player's.
            (lp.common.pl.entity_reach, lp.common.pl.block_reach) = outer_reach;
            let (game_mode, guest_previous) = (g.game_mode, g.previous_game_mode);
            self.set_mode_raw(lp, game_mode);
            self.common.sync_main_hand(&mut lp.common);
            lp.common.pl.previous_mode = guest_previous.map(crate::game::game_mode::mode_from_id);
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            let g = &host.hub.guests[i];
            lp.common.pl.experience = Experience {
                level: g.xp_level,
                progress: g.xp_progress,
                total: g.xp_total,
            };
            lp.common.pl.player_score = g.score;
            // The host's held keys stay theirs: the guest holds only sneak, and a
            // screen the guest opens (`keys.clear()`) leaves the host walking.
            let sneaking = lp.pl.presence.sneaking;
            let sprinting = turn_body_view(&lp.common.pl, &lp.pl).body.sprinting();
            // The window's screens are the host's: a sign, book, command block or
            // mount menu the guest's action opens is not drawn over the host's
            // world (#687). The guest's client opens its own.
            self.server_replace_pending_guest_ui(
                lp,
                crate::game::server_side::acting_state::ServerPendingGuestUi::default(),
            );
            // The host's crafting grid stays theirs; a crafting table the guest
            // opens shows as the 3x3 size.
            lp.common.pl.craft_size = 2;
            lp.pl.craft_table = None;
            lp.common.pl.craft_grid.clear();
            lp.common.pl.craft_grid.resize(9, None);
            lp.common.pl.container = None;
            self.server_set_acting_input(
                lp,
                crate::game::server_side::acting_state::ServerActingInput {
                    sneak: sneaking,
                    attack: lp.pl.digging.is_some(),
                    use_item: lp.common.pl.using.is_some(),
                    sprint: sprinting,
                },
            );
            // `Entity.isPassenger()` from the guest's vehicle: its body keeps no swim (`Entity.updateSwimming`).
            let passenger = lp.common.pl.riding.is_some();
            if let Some(p) = lp.common.pl.player.as_mut() {
                p.is_passenger = passenger;
            }
            // Entity.collide: the guest's body collides with the level's world
            // border too, as it is this turn (it moves with /worldborder).
            self.common.player_border(&mut lp.common);
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            let g = &host.hub.guests[i];
            lp.common.pl.station = None;
            // The guest's bed, sleep counter and respawn point; the host's
            // respawn point, anchor and action bar stay theirs.
            lp.common.pl.sleeping = g.bed;
            lp.common.pl.sleep_timer = g.sleep_timer;
            lp.common.pl.spawn = g.spawn.map(|s| Vec3::new(s[0], s[1], s[2]));
            lp.pl.respawn_config = g
                .respawn_elsewhere
                .as_ref()
                .and_then(RespawnConfig::from_saved);
            let simulated = host.hub.guests[i].participates_in_player_simulation();
            // The guest's advancements, recipe book and statistics.
            if simulated {
                self.advancement_tree();
            }
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            host.hub.guests.update(i, |g| {
                rotate_progress(Way::In, lp, outer_of(&mut self.server.players), g);
                swap_book(&mut self.common.level, g);
            });
            reach(&mut stage, Setup::Booked);
            let g = &host.hub.guests[i];
            outer_of(&mut self.server.players).common.hook.begin_loan();
            reach(&mut stage, Setup::OuterLoaned);
            lp.common.pl.adv_loaded = true;
            lp.pl.lan_acting = Some(conn);
            lp.pl.lan_acting_permission = Some(g.permission);
            lp.pl.lan_acting_entity = Some(g.entity_id as u32);
            lp.pl.lan_acting_spawn_protection = spawn_protection;
            lp.pl.lan_acting_name = Some(g.name.clone());
            lp.pl.lan_acting_uuid = Some(g.uuid);
            lp.pl.lan_acting_fake = !g.participates_online();
            // The guest's swings are counted from the outer player's count.
            lp.common.pl.swings_started = swings;
            g.residency.put_back();
            lp.common.pl.hook.finish_loan();
            reach(&mut stage, Setup::Settled);
            self.bind_current_hook_residency(lp);
            // The player's effects are on the new body before anything it does
            // (the movement that brought it, a landing): vanilla keeps the same
            // entity through a level change, with its attributes and effects.
            if fresh {
                self.apply_effect_status(lp);
            }
            lp.common.pl.entity_reach = self.common.interaction_range(
                &mut lp.common,
                "minecraft:entity_interaction_range",
                3.0,
                5.0,
            );
            lp.common.pl.block_reach = self.common.interaction_range(
                &mut lp.common,
                "minecraft:block_interaction_range",
                4.5,
                5.0,
            );
            lp.pl.lan_building_boxes.0 = other_boxes;

            reach(&mut stage, Setup::Acting);
            run(self, lp);
        }));
        let region_fault = region.err();
        if region_fault.is_some() {
            self.record_open_turns();
        }
        // A setup that stopped part-way undoes the stages it reached, last first, before its panic goes on.
        if stage < Setup::Acting
            && let Some(payload) = region_fault
        {
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            if stage >= Setup::Settled {
                host.hub.guests[i].residency.extract();
                lp.common.pl.hook.begin_loan();
            }
            if let Some(base) = &baseline
                && let Some(m) = lp.common.pl.player.as_mut()
            {
                base.restore(m, base.position);
            }
            // A body this turn made starts over on the retry, with the inputs it took back in the carry.
            if fresh {
                let mut body = turn_body_parts(&mut lp.common.pl, &mut lp.pl);
                body.body.take();
                if let Some(carry) = carry_before {
                    *body.carry = carry;
                }
            }
            host.hub.guests.update(i, |g| {
                let outer = outer_of(&mut self.server.players);
                if stage >= Setup::Booked {
                    rotate_progress(Way::Out, lp, outer, g);
                    swap_book(&mut self.common.level, g);
                }
                if stage >= Setup::Effected {
                    rotate_effects(Way::Out, lp, outer, g);
                }
                if stage >= Setup::Attached {
                    g.attachments = std::mem::take(&mut lp.common.pl.player_attachments);
                }
            });
            if stage >= Setup::Mounted {
                let outer_mount = &mut outer_of(&mut self.server.players).server.sculk_mount;
                self.server
                    .sculk
                    .exchange_player_mount(outer_mount, &mut lp.pl.sculk_mount);
            }
            if let Some((grace, particles)) = projection {
                self.common.level.player_impulse_grace = grace;
                self.common.level.player_fall_particles = particles;
            }
            if stage >= Setup::OuterRow {
                resume_outer_row(
                    host,
                    &mut self.server.players,
                    &mut self.common.level,
                    outer_conn,
                );
            }
            if stage >= Setup::Parked {
                reopen_outer_ender(
                    &mut self.server.players,
                    &mut lp.common.lv.world,
                    host_ender,
                );
            }
            self.common.level.spawn = level_spawn;
            self.common.ui.registries.permission = permission;
            lp.pl.guest_player_sounds.clear();
            lp.pl.guest_block_sounds.clear();
            let finished = self.server.lan_guest_swaps.pop();
            debug_assert_eq!(finished, Some(conn));
            self.server.players.exit(ticket, lp);
            if stage >= Setup::Extracted {
                host.hub.guests[i].residency.put_back();
            }
            if stage >= Setup::Loaned {
                self.server
                    .players
                    .get_mut(player_key)
                    .expect("a guest turn leaves its record home")
                    .common
                    .hook
                    .finish_loan();
            }
            if stage >= Setup::OuterOut {
                match outer_conn {
                    Some(outer) => {
                        if let Some(guest) = host.hub.guest(outer) {
                            guest.residency.put_back();
                        }
                    }
                    None => self.common.resident_entities.local_player.put_back(),
                }
            }
            if stage >= Setup::OuterLoaned {
                lp.common.pl.hook.finish_loan();
            }
            std::panic::resume_unwind(payload);
        }

        // Commit the guest's changes and put the outer player back.
        let Some(host) = self.server.lan.as_ref() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        debug_assert_eq!(host.hub.guests.get(i).map(|g| g.conn), Some(conn));
        let turn_events = lp
            .common
            .pl
            .player
            .as_mut()
            .map(|p| std::mem::take(&mut p.events))
            .unwrap_or_default();
        // Catch exit-hook panics so the guest swap is restored before the caller chooses which fault to propagate.
        let callbacks = if region_fault.is_some() {
            Ok(())
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !turn_events.is_empty() {
                    self.record_combat(lp, &turn_events);
                    self.wear_armor(lp, &turn_events);
                }
                // The mods hear the food level the turn changed, once, with the guest's state swapped in; they may change or undo it.
                if let Some(now) = lp.common.pl.player.as_ref().map(|p| p.health.food.food)
                    && now != lp.pl.food_heard.0
                    && let Some((uuid, name)) = self
                        .server
                        .lan
                        .as_ref()
                        .and_then(|host| host.hub.guests.get(i))
                        .map(|g| (g.uuid, g.name.clone()))
                {
                    let (from, saturation) = lp.pl.food_heard;
                    let (mut to, mut cancel) = (now, false);
                    self.native_food_level_changed(lp, uuid, &name, from, &mut to, &mut cancel);
                    if let Some(p) = lp.common.pl.player.as_mut() {
                        if cancel {
                            p.health.food.food = from;
                            p.health.food.saturation = saturation;
                        } else if to != now {
                            p.health.food.food = to.clamp(0, 20);
                            p.health.food.saturation =
                                p.health.food.saturation.min(p.health.food.food as f32);
                        }
                    }
                }
                // Player.playSound: everyone near but the guest, in the players' source,
                // through `ServerLevel.playSeededSound` like any level sound.
                for (name, at, volume, pitch) in std::mem::take(&mut lp.pl.guest_player_sounds) {
                    let sound =
                        LevelSound::new(&name, at, volume, pitch).in_source(SoundSource::Players);
                    self.send_level_sound(lp, sound, Some(conn));
                }
                // Block-source sounds exclude the acting player, like player sounds.
                for (name, at, volume, pitch) in std::mem::take(&mut lp.pl.guest_block_sounds) {
                    let sound =
                        LevelSound::new(&name, at, volume, pitch).in_source(SoundSource::Blocks);
                    self.send_level_sound(lp, sound, Some(conn));
                }
            }))
        };
        let panic = callbacks.err();
        if panic.is_some() {
            self.record_open_turns();
        }
        // What the mods heard, or a setter wrote silently, is what the turn ends with, faulted or not.
        if let Some(p) = lp.common.pl.player.as_ref() {
            lp.pl.food_heard = (p.health.food.food, p.health.food.saturation);
        }
        lp.pl.guest_player_sounds.clear();
        lp.pl.guest_block_sounds.clear();
        // `ServerPlayer.permissions()` back to the host's after the turn.
        self.common.ui.registries.permission = permission;
        {
            let outer_mount = &mut outer_of(&mut self.server.players).server.sculk_mount;
            self.server
                .sculk
                .exchange_player_mount(outer_mount, &mut lp.pl.sculk_mount);
        }
        // The guest's swings are theirs: the outer player's own count stays theirs.
        lp.pl.swings += lp.common.pl.swings_started.wrapping_sub(swings);
        let outgoing = std::mem::take(&mut lp.pl.guest_packets);
        let Some(host) = self.server.lan.as_mut() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        if host.hub.guests[i].participates_online() {
            for packet in outgoing {
                host.hub.send_to(conn, &packet);
            }
        }
        // ServerPlayer.connection.send: the guest's own entity events.
        let entity_id = host.hub.guests[i].entity_id;
        let outgoing_events = std::mem::take(&mut lp.pl.guest_entity_events);
        if host.hub.guests[i].participates_online() {
            for event in outgoing_events {
                host.hub.send_to(
                    conn,
                    &C::EntityEvent(play::EntityEvent {
                        id: entity_id,
                        event,
                    }),
                );
            }
        }
        // LivingEntity.onEquippedItemBroken: `broadcastEntityEvent`, the guest too.
        for event in std::mem::take(&mut lp.pl.guest_equipment_breaks) {
            host.hub.entity_event(entity_id, event);
        }
        // ServerItemCooldowns.onCooldownStarted: the guest's own cooldown.
        let outgoing_cooldowns = std::mem::take(&mut lp.pl.guest_cooldowns);
        if host.hub.guests[i].participates_online() {
            for (group, duration) in outgoing_cooldowns {
                host.hub.send_to(
                    conn,
                    &C::Cooldown(play::Cooldown {
                        group: group.to_string(),
                        duration,
                    }),
                );
            }
        }
        host.hub.guests[i].residency.extract();
        lp.common.pl.hook.begin_loan();
        // An ender chest the guest opened: the menu shows their inventory
        // itself (lan_open_container), not a stand-in block entity.
        self.close_ender_chest(lp);

        // What the action opened: handed to the guest instead of the host.
        let opened = lp.common.pl.container.take();
        let guest_table = lp.pl.craft_table.take();
        let opened_table = (lp.common.pl.craft_size == 3)
            .then_some(guest_table)
            .flatten();
        let opened_station = lp.common.pl.station.take();
        let bed = lp.common.pl.sleeping;
        let guest_sleep_timer = lp.common.pl.sleep_timer;
        let guest_spawn = lp.common.pl.spawn.map(|s| [s.x, s.y, s.z]);
        let guest_respawn = lp.pl.respawn_config.take();
        self.common.level.spawn = level_spawn;
        let guest_vehicle = lp.common.pl.riding;
        let crate::game::server_side::acting_state::ServerPendingGuestUi {
            sign_editor: guest_sign,
            lectern: guest_lectern,
            command_block: guest_command_block,
            mount: guest_mount,
        } = self.server_replace_pending_guest_ui(lp, Default::default());
        let new_mode = self.common.mode_id(&lp.common);
        let turn_previous = lp.common.pl.previous_mode;
        let turn_abilities = lp.pl.acting_abilities.take();
        // ServerPlayer.removeVehicle: the player who got out hears who still rides the vehicle,
        // in their order (`ClientboundSetPassengersPacket(oldVehicle)`), not an empty list.
        let baseline = baseline.expect("a turn that ran its action captured its baseline");
        let leaving = self.server.lan.as_ref().and_then(|h| {
            baseline
                .vehicle
                .filter(|_| guest_vehicle.is_none())
                .map(|v| (v, h.hub.guests[i].entity_id as u32))
        });
        let aboard = match leaving {
            None => Ok(Vec::new()),
            Some((v, me)) => {
                view_as_outer(&mut self.server.players, lp);
                let aboard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.seated_passengers(lp, v)
                        .into_iter()
                        .filter(|&(_, id, _)| id != me)
                        .map(|(_, id, _)| id as i32)
                        .collect::<Vec<i32>>()
                }));
                view_as_guest(&mut self.server.players, lp);
                aboard
            }
        };
        let (still_aboard, aboard_fault) = match aboard {
            Ok(aboard) => (aboard, None),
            Err(payload) => (Vec::new(), Some(payload)),
        };
        if aboard_fault.is_some() {
            self.record_open_turns();
        }
        let panic = panic.or(aboard_fault);
        let (grace, particles) =
            projection.expect("a turn that ran its action saved the level's projection");
        let Some(host) = self.server.lan.as_mut() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        enum TurnTeleport {
            Command([f64; 3], [bool; 3]),
            Position([f64; 3]),
            Rider([f64; 3], [bool; 3]),
        }
        let released_vehicle = baseline.vehicle.filter(|id| Some(*id) != guest_vehicle);
        let (stat_events, name, teleport) = host.hub.guests.update(i, |g| {
            let outer = outer_of(&mut self.server.players);
            let mut teleport = None;
            g.attachments = std::mem::take(&mut lp.common.pl.player_attachments);
            let left_vehicle = baseline.vehicle.filter(|_| guest_vehicle.is_none());
            if guest_vehicle.is_none() {
                g.vehicle_good = None;
            }
            let fell_asleep = bed.is_some() && g.bed.is_none();
            (g.bed, g.sleep_timer, g.spawn) = (bed, guest_sleep_timer, guest_spawn);
            g.respawn_elsewhere = RespawnConfig::kept(g.respawn_elsewhere.take(), guest_respawn);
            g.sleeping = g.bed.is_some();
            if fell_asleep {
                g.woke_from = None;
            }
            rotate_progress(Way::Out, lp, outer, g);
            swap_book(&mut self.common.level, g);
            self.common.level.player_impulse_grace = grace;
            self.common.level.player_fall_particles = particles;
            let stat_events = std::mem::take(&mut lp.common.pl.stats.events);
            let name = g.name.clone();
            rotate_effects(Way::Out, lp, outer, g);
            g.xp_level = lp.common.pl.experience.level;
            g.xp_progress = lp.common.pl.experience.progress;
            g.xp_total = lp.common.pl.experience.total;
            g.score = lp.common.pl.player_score;
            // A teleport with a rotation (commands) turns the guest. `/rotate`
            // (ServerPlayer.forceSetRotation) sends the rotation alone, rider or not.
            let forced = std::mem::take(&mut self.server.rotation_forced);
            let (yaw, pitch) = (lp.common.pl.yaw, lp.common.pl.pitch);
            let turned = !forced && [yaw, pitch] != [baseline.yaw, baseline.pitch];
            if forced {
                g.send(&C::PlayerRotation(play::PlayerRotation {
                    yaw,
                    relative_yaw: false,
                    pitch,
                    relative_pitch: false,
                }));
            }
            if let Some(m) = lp.common.pl.player.as_mut() {
                // A teleport (commands, a pearl) moves the guest; a pearl's is
                // sent even to where they stand (ServerPlayer.teleport).
                let at = [m.position.x, m.position.y, m.position.z];
                // A hit with extra knockback stopped the sprint (Player.causeExtraKnockback's setSprinting(false)).
                m.sprinting = baseline.sprinting && m.sprinting;
                // ServerPlayer.indicateDamage: the hit's direction to the player.
                if let Some(yaw) = m.health.indicated_dir.take() {
                    g.send(&C::HurtAnimation(play::HurtAnimation {
                        id: g.entity_id,
                        yaw,
                    }));
                }
                let teleported = std::mem::take(&mut m.teleported);
                let teleported_delta = m.teleported_delta;
                m.teleported_delta = [false; 3];
                let rest = baseline.rest(g);
                let moved: f64 = (0..3).map(|k| (at[k] - rest[k]).powi(2)).sum();
                // The resting body stays where the turn began or the hub put it; the hub's teleport moves it.
                baseline.restore(m, rest);
                // The pearl and the bed took the rider out of its vehicle at their
                // source (`stop_riding`), so `left_vehicle` already says so.
                // ServerPlayer.dismountTo: the client hears it is out of the
                // vehicle before the teleport beside it, with the riders still
                // aboard. A rider sits where its vehicle puts it (lan_vehicles.rs),
                // with no teleport.
                if let Some(vehicle) = left_vehicle {
                    g.send(&C::SetPassengers(play::SetPassengers {
                        vehicle: vehicle as i32,
                        passengers: still_aboard.clone(),
                    }));
                }
                if guest_vehicle.is_none() && (moved > 0.0001 || turned || teleported) {
                    // A command's teleport carries its relative axes as the
                    // packet's DELTA flags; any other move is absolute.
                    if teleported {
                        teleport = Some(TurnTeleport::Command(at, teleported_delta));
                    } else {
                        teleport = Some(TurnTeleport::Position(at));
                    }
                } else if teleported {
                    // ServerPlayer.startRiding and an asPassenger transition also
                    // teleport the rider. Retain its mount and publish its body.
                    teleport = Some(TurnTeleport::Rider(at, teleported_delta));
                }
            }
            (stat_events, name, teleport)
        });
        // The outer player comes back: its row-held state, then its boxes into the game's place.
        resume_outer_row(
            host,
            &mut self.server.players,
            &mut self.common.level,
            outer_conn,
        );
        reopen_outer_ender(
            &mut self.server.players,
            &mut lp.common.lv.world,
            host_ender,
        );
        let guest_digging =
            lp.pl.digging.is_some() || lp.pl.delayed.is_some() || lp.pl.destroy_pos.is_some();
        // The outer player's boxes back in the game's place, the guest's in its slot.
        self.server.players.exit(ticket, lp);
        let finished = self.server.lan_guest_swaps.pop();
        debug_assert_eq!(finished, Some(conn));
        debug_assert_eq!(
            self.server.lan_guest_swaps.len(),
            self.server.players.depth() as usize
        );
        host.hub.guests[i].residency.put_back();
        self.server
            .players
            .get_mut(player_key)
            .expect("a guest turn leaves its record home")
            .common
            .hook
            .finish_loan();
        match outer_conn {
            Some(outer) => {
                if let Some(guest) = host.hub.guest(outer) {
                    guest.residency.put_back();
                }
            }
            None => self.common.resident_entities.local_player.put_back(),
        }
        lp.common.pl.hook.finish_loan();
        // Everything below publishes to the clients and the mods, with the turn already restored.
        let post = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            crate::game::server_side::players::failpoint::hit(
                crate::game::server_side::players::failpoint::At::PostExit,
            );
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
            let mut players =
                ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl);
            match teleport {
                Some(TurnTeleport::Command(at, delta)) => {
                    host.hub.teleport_command(i, at, delta, &mut players)
                }
                Some(TurnTeleport::Position(at)) => host.hub.teleport(i, Some(at), &mut players),
                Some(TurnTeleport::Rider(at, delta)) => {
                    host.hub.teleport_rider(i, at, delta, false, &mut players)
                }
                None => {}
            }
            let g = &host.hub.guests[i];
            if new_mode != g.game_mode {
                let guest_conn = g.conn;
                host.hub.set_game_mode(
                    guest_conn,
                    new_mode,
                    &lp.common.lv.world,
                    Some(self.common.collision),
                    &mut players,
                );
            }
            // The turn's previous mode as `Game::set_mode` kept it: the mode left by its last change.
            host.hub.guests.update(i, |g| {
                g.previous_game_mode = turn_previous.map(GameMode::id);
                // The turn's abilities: the mode change's flags first, then a mod's writes, as in vanilla.
                if let Some(now) = turn_abilities
                    && now != g.abilities
                {
                    g.abilities = now;
                    g.send(&g.abilities_packet());
                }
            });
            let guest_dead = self
                .server
                .players
                .body_view(player_key)
                .is_some_and(|b| b.death.dead);
            let ended_digging = guest_dead && guest_digging;
            if let Some(vehicle) = released_vehicle {
                self.release_removed_vehicle(lp, vehicle);
            }
            self.bind_current_hook_residency(lp);
            if ended_digging {
                self.guest_forget_digging(lp, conn);
            }
            for event in turn_events {
                match event {
                    MotionEvent::Health(sunrise_sim::health::HealthEvent::DamageBroadcast {
                        source,
                    }) => self.guest_damage_broadcast(lp, conn, source),
                    MotionEvent::HurtSound(sound) => self.guest_hurt_sound(lp, conn, sound),
                    _ => {}
                }
            }
            self.stat_criteria_changed(&name, stat_events);
            if let Some(pos) = opened {
                self.lan_open_container(lp, conn, pos);
            }
            if let Some(station) = opened_station {
                self.lan_station_opened(lp, conn, station);
            }
            if let Some(edit) = guest_sign {
                // `edit: PendingSignEditor`; callee moved to `sign_edit_server.rs`
                self.lan_open_sign_editor(lp, conn, edit);
            }
            if let Some(key) = guest_lectern {
                self.lan_open_lectern(lp, conn, key);
            }
            if let Some(pos) = guest_command_block {
                self.lan_open_command_block(lp, conn, pos);
            }
            if let Some(pos) = opened_table {
                self.lan_open_crafting(lp, conn, pos);
            }
            if let Some(mob) = guest_mount {
                self.lan_open_mount(lp, conn, mob);
            }
            // An ender chest a mod opened for them in the turn (`player_open_ender_chest`).
            self.open_turn_ender_menus(lp, conn);
            self.drain_menu_opens(lp, conn);
            // The turn's teleports are in the hub now: the mods hear them.
            self.flush_teleport_notes(lp);
            if let Some(host) = self.server.lan.as_ref() {
                refresh_building_player(
                    host,
                    conn,
                    &crate::game::server_side::players::ServerPlayersRef::new(
                        &self.server.players,
                        &lp.common.pl,
                        &lp.pl,
                    ),
                );
            }
            // An inner turn can move, kill, or change the mode of a hub-owned body.
            if let (Some(actor), Some(host)) = (lp.pl.lan_acting, self.server.lan.as_ref()) {
                lp.pl.lan_building_boxes.0 = lp.pl.lan_building_boxes.0.for_turn(
                    actor,
                    None,
                    building_players(
                        host,
                        &crate::game::server_side::players::ServerPlayersRef::new(
                            &self.server.players,
                            &lp.common.pl,
                            &lp.pl,
                        ),
                    ),
                );
            }
        }));
        let post_fault = post.err();
        if post_fault.is_some() {
            self.server.players.mark_fault(player_key);
        }
        // The body's fault outranks the exit callbacks', which outrank what the delivery after them raised.
        if let Some(payload) = region_fault {
            std::panic::resume_unwind(payload);
        }
        Ok(panic.or(post_fault))
    }
    /// The host can be parked below a projectile victim's guest turn.
    pub(in crate::game) fn projectile_player_owner_id(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        conn: Option<u32>,
    ) -> Option<u32> {
        self.player_entity_id_by_connection(lp, conn)
            .map(|id| id as u32)
            .or_else(|| {
                conn.is_none().then_some(())?;
                Some(self.outer_body(0)?.entity_id as u32)
            })
    }
    /// Record that a panic interrupted `conn`'s turn: the crash save keeps that player's last
    /// saved file. The record clears at the start of the next server tick.
    pub(in crate::game::server_side) fn record_interrupted_turn(&mut self, conn: u32) {
        let key = self
            .server
            .lan
            .as_ref()
            .and_then(|host| Players::key_of(host, conn));
        if let Some(key) = key {
            self.server.players.mark_fault(key);
        }
    }
    /// Record every turn still open: a panic going through them leaves each of their players'
    /// state displaced or half-done.
    pub(in crate::game) fn record_open_turns(&mut self) {
        self.server.players.mark_open_turns_faulted();
    }
    /// Record the shot on its shooter, not on the victim whose damage turn is in place.
    pub(in crate::game) fn remember_player_projectile_target(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        shooter: u32,
        target: Option<u32>,
    ) {
        match self.combat_player(lp, shooter) {
            Some(CombatPlayer::InPlace) => self.remember_player_target(lp, target),
            Some(CombatPlayer::Spare(_)) => {
                if let Some(body) = self
                    .outer_boxes_mut(0)
                    .and_then(|spare| spare.common.player.as_mut())
                {
                    body.health.last_hurt_mob = target.map(|id| (id, body.health.tick_count));
                }
            }
            Some(CombatPlayer::Parked(guest)) => {
                let key = guest.row.player;
                if let Some(mut parts) = self.server.players.body_parts(key) {
                    if let Some(body) = parts.body.motion_mut() {
                        body.health.last_hurt_mob = target.map(|id| (id, body.health.tick_count));
                    } else if let Some(tick) = parts.carry.carried_tick_count {
                        parts.carry.carried_last_hurt_mob = target.map(|id| (id, tick));
                    }
                }
            }
            None => {}
        }
    }
    /// Run `f` with the LAN host and every player record, resolving the acting player via `lp`.
    pub fn with_lan_records<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        f: impl FnOnce(
            &mut LanHost,
            &mut ServerPlayers<'_>,
            &sunrise_items::items::Items,
            &sunrise_level::world::World,
        ) -> Option<R>,
    ) -> Option<R> {
        f(
            self.server.lan.as_mut()?,
            &mut ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl),
            server_world_items!(self),
            &lp.common.lv.world,
        )
    }

    /// Run `f` as the guest `conn`: the host's player state is swapped for theirs.
    /// Returns `None` if the guest is missing or already active in a nested turn.
    pub fn as_player<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        let gi = self.guest_index(conn)?;
        self.as_player_at(lp, gi, conn, f).ok()
    }

    /// `as_player`, except that a guest whose turn this already is runs `f` where it stands:
    /// the pickups a mod asks for in a guest's own turn reach the same code the pass uses.
    pub(in crate::game) fn as_player_here<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        if lp.pl.lan_acting == Some(conn) {
            return Some(f(self, lp));
        }
        self.as_player(lp, conn, f)
    }

    /// `as_player` for the guest at `gi` in the hub's list, which a caller that already found it
    /// passes with its `conn`: the turn starts without another scan, and is refused when the
    /// guest there isn't `conn`.
    pub fn as_player_at<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        gi: usize,
        conn: u32,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Result<R, TurnRefused> {
        let (result, exit_fault) =
            self.with_player_swap_at(lp, gi, conn, lp.common.lv.dim(), |game, lp| {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let dimension = (game.server.serving.is_some()
                        || game.options.dedicated.is_some())
                    .then_some(lp.common.lv.dim().id());
                    let result =
                        sunrise_sim::block_contact::in_level(game.tick, dimension, || f(game, lp));
                    game.drain_entity_inside(lp);
                    result
                }));
                // The restore clears the acting marker, so teardown learns of all interrupted turns
                // from the record (#2704).
                if result.is_err() {
                    game.record_open_turns();
                }
                result
            })?;
        // The guest's progress and the outer player were restored before propagating a panic.
        // When the body and the turn's exit work both unwound, the body's fault is the one
        // that propagates, as it would without the exit work.
        match (result, exit_fault) {
            (Ok(result), None) => Ok(result),
            (Err(payload), _) | (Ok(_), Some(payload)) => std::panic::resume_unwind(payload),
        }
    }

    /// Where guest `conn` is in the hub's list.
    pub fn guest_index(&self, conn: u32) -> Option<usize> {
        self.server.lan.as_ref()?.hub.guests.connection_index(conn)
    }

    /// Run a command or fixture with the guest's player state in place, without the
    /// packet/tick turn's block-contact scope or handling a panic from `f`. When the caller
    /// has changed levels, the outer body is still in `outer_dimension`.
    pub fn with_player_swap<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        outer_dimension: Dim,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        let i = self.guest_index(conn)?;
        let (result, exit_fault) = self
            .with_player_swap_at(lp, i, conn, outer_dimension, f)
            .ok()?;
        if let Some(payload) = exit_fault {
            std::panic::resume_unwind(payload);
        }
        Some(result)
    }

    pub(in crate::game) fn with_player_swap_at<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        i: usize,
        conn: u32,
        outer_dimension: Dim,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Result<(R, Option<ExitFault>), TurnRefused> {
        let mut f = Some(f);
        let mut result = None;
        let exit_fault = self.guest_turn(lp, i, conn, outer_dimension, &mut |game, lp| {
            result = Some(f.take().unwrap()(game, lp));
        })?;
        Ok((result.unwrap(), exit_fault))
    }

    /// `ServerLevel.broadcastDamageEvent` for a guest that took an unblocked hit.
    pub(in crate::game) fn guest_damage_broadcast(
        &mut self,
        lp: &ServerTurn,
        conn: u32,
        source: sunrise_world::damage_source::DamageTypeId,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let Some(g) = host.hub.guest(conn) else {
            return;
        };
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let Some(read) = GuestRead::of(g, &players) else {
            return;
        };
        let (id, at) = (read.entity_id, read.position());
        let kind = self
            .common
            .health_resources
            .damage
            .definition(source)
            .map_or("minecraft:generic", |d| d.name.as_str());
        host.hub.damage_event(id, kind, None, None, at, &players);
    }

    /// The game mode fields without `set_mode`'s side effects on the host.
    pub(in crate::game) fn set_mode_raw(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: i32,
    ) {
        lp.common.pl.mode = crate::game::game_mode::mode_from_id(id);
        lp.common.pl.creative = lp.common.pl.mode == GameMode::Creative;
    }

    /// `LivingEntity.playHurtSound` for a guest: the server's `Entity.playSound`
    /// reaches every player around but the hurt one, whose own client plays it
    /// from `handleDamageEvent` (#4149).
    pub(in crate::game) fn guest_hurt_sound(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        sound: &str,
    ) {
        let Some(at) = self
            .server
            .lan
            .as_ref()
            .and_then(|host| host.hub.guest(conn))
            .and_then(|g| GuestRead::of(g, &self.server.players))
            .map(|g| g.position())
        else {
            return;
        };
        self.send_level_sound(lp, LevelSound::new(sound, at, 1.0, 1.0), Some(conn));
    }
}

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::native_guest_turn_tests::with_guests;
    use crate::game::server_side::players::failpoint::{self, At};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use sunrise_sim::lan::PlayerRecords as _;

    const STAGES: [Setup; 12] = [
        Setup::Extracted,
        Setup::Parked,
        Setup::OuterRow,
        Setup::Projected,
        Setup::Loaned,
        Setup::Attached,
        Setup::Mounted,
        Setup::Effected,
        Setup::OuterOut,
        Setup::Booked,
        Setup::OuterLoaned,
        Setup::Settled,
    ];

    type Stacks = Vec<Option<sunrise_items::items::ItemStack>>;

    /// What a turn in place shows of the player acting and of each guest's row.
    #[derive(Debug, PartialEq)]
    struct Shown {
        depth: u32,
        swaps: Vec<u32>,
        acting: Option<u32>,
        body: Option<(i64, [f64; 3])>,
        inventory: Stacks,
        book: String,
        rows: Vec<(u32, Option<(bool, [f64; 3])>, Option<Stacks>)>,
    }

    fn shown(game: &crate::game::ServerGame<'_>, lp: &ServerTurn) -> Shown {
        let host = game.server.lan.as_ref().unwrap();
        Shown {
            depth: game.server.players.depth(),
            swaps: game.server.lan_guest_swaps.clone(),
            acting: lp.pl.lan_acting,
            body: lp.common.pl.player.as_ref().map(|p| {
                (
                    p.entity_id as i64,
                    [p.position.x, p.position.y, p.position.z],
                )
            }),
            inventory: lp.common.pl.inventory.clone(),
            book: format!("{:?}", game.common.level.recipe_book),
            rows: host
                .hub
                .guests
                .iter()
                .map(|g| {
                    let items = game.server.players.view(g.player);
                    let body = game
                        .server
                        .players
                        .body_view(g.player)
                        .map(|b| (b.body.motion().is_some(), b.body.position()));
                    (g.conn, body, items.map(|p| p.items.inventory.to_vec()))
                })
                .collect(),
        }
    }

    fn assert_rested(game: &crate::game::ServerGame<'_>, lp: &ServerTurn, conn: u32) {
        assert_eq!(game.server.players.depth(), 0);
        assert!(game.server.lan_guest_swaps.is_empty() && lp.pl.lan_acting.is_none());
        assert!(lp.pl.guest_player_sounds.is_empty() && lp.pl.guest_block_sounds.is_empty());
        let key = game
            .server
            .lan
            .as_ref()
            .unwrap()
            .hub
            .guest(conn)
            .unwrap()
            .player;
        let record = game
            .server
            .players
            .get(key)
            .expect("the guest's record is home");
        assert!(
            record.server.guest_player_sounds.is_empty()
                && record.server.guest_block_sounds.is_empty()
        );
    }

    fn queue_sounds_then_fault(_: &mut crate::game::ServerGame<'_>, lp: &mut ServerTurn) {
        let sound = (
            "minecraft:entity.generic.hurt".to_owned(),
            [0.0; 3],
            1.0,
            1.0,
        );
        lp.pl.guest_player_sounds.push(sound.clone());
        lp.pl.guest_block_sounds.push(sound);
        panic!("action fault");
    }

    /// A setup that faults at any stage of a nested turn leaves the outer player's turn as it was.
    #[test]
    #[ignore = "daily"]
    fn a_setup_fault_in_a_nested_turn_leaves_the_outer_turn_whole() {
        with_guests(|game| {
            game.with_turn(|game, lp| {
                // A body the row already holds, so a refused setup has nothing fresh to leave behind.
                game.as_player(lp, 13, |_, _| ())
                    .expect("guest 13 takes a turn");
                for stage in STAGES {
                    let nested = game.as_player(lp, 12, |game, lp| {
                        lp.common.pl.inventory[0] = Some(sunrise_items::items::ItemStack {
                            item: "minecraft:diamond".into(),
                            count: 3,
                            damage: 0,
                            extra: None,
                        });
                        let before = shown(game, lp);
                        FAULT_AFTER.set(Some(stage));
                        let fault = catch_unwind(AssertUnwindSafe(|| {
                            game.as_player(lp, 13, |_, _| ());
                        }))
                        .expect_err("the setup fault propagates out of the nested turn");
                        assert_eq!(
                            crate::game::dedicated::panic_message(fault.as_ref()),
                            "setup fault"
                        );
                        assert_eq!(FAULT_AFTER.get(), None, "{stage:?}: the fault was raised");
                        assert_eq!(shown(game, lp), before, "{stage:?}");
                    });
                    assert!(nested.is_some());
                    assert_rested(game, lp, 12);
                }
            });
        });
    }

    /// A setup that faults while it builds a guest's first body leaves the row without it and with its saved inputs, so the retry builds it again from them.
    #[test]
    #[ignore = "daily"]
    fn a_setup_fault_on_a_fresh_body_leaves_the_row_without_one() {
        use sunrise_sim::lan::guest::SavedBody;
        let saved = SavedBody {
            fire_ticks: 43,
            air: 173,
            fall_distance: 4.5,
            velocity: [0.25, -0.5, 0.75],
            food_exhaustion: 1.25,
            food_tick_timer: 17,
            ticks_frozen: 23,
            invulnerable: true,
            invulnerable_time: 7,
        };
        let key_of = |game: &crate::game::ServerGame<'_>| {
            game.server
                .lan
                .as_ref()
                .unwrap()
                .hub
                .guest(13)
                .unwrap()
                .player
        };
        let seeded = |game: &crate::game::ServerGame<'_>| {
            let carry = game.server.players.body_view(key_of(game)).unwrap().carry;
            carry.loaded_body == Some(saved)
                && carry.loaded_random.is_some()
                && carry.carried_tick_count == Some(5)
                && carry.carried_body_yaw == Some(1.5)
                && carry.saved_absorption == Some(3.0)
        };
        let has_body = |game: &crate::game::ServerGame<'_>| {
            let key = game
                .server
                .lan
                .as_ref()
                .unwrap()
                .hub
                .guest(13)
                .unwrap()
                .player;
            game.server
                .players
                .body_view(key)
                .expect("the guest's record is home")
                .body
                .motion()
                .is_some()
        };
        with_guests(|game| {
            game.with_turn(|game, lp| {
                let key = key_of(game);
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(13, |g| {
                        g.saved = Some(sunrise_core::nbt::Tag::compound([(
                            "PortalCooldown",
                            sunrise_core::nbt::Tag::Int(123),
                        )]));
                    })
                    .unwrap();
                let carry = game.server.players.get_mut(key).unwrap().body_parts().carry;
                carry.loaded_body = Some(saved);
                carry.loaded_random = Some(sunrise_core::random::EntityRandom::own(
                    sunrise_core::random::LegacyRandom::new(42),
                ));
                carry.carried_tick_count = Some(5);
                carry.carried_body_yaw = Some(1.5);
                carry.saved_absorption = Some(3.0);
                for stage in STAGES {
                    assert!(!has_body(game), "{stage:?}: the row starts without a body");
                    assert!(seeded(game), "{stage:?}: the row starts with its inputs");
                    let before = shown(game, lp);
                    FAULT_AFTER.set(Some(stage));
                    let fault = catch_unwind(AssertUnwindSafe(|| {
                        game.as_player(lp, 13, |_, _| ());
                    }))
                    .expect_err("the setup fault propagates");
                    assert_eq!(
                        crate::game::dedicated::panic_message(fault.as_ref()),
                        "setup fault"
                    );
                    assert!(!has_body(game), "{stage:?}: the half-built body is gone");
                    assert!(
                        seeded(game),
                        "{stage:?}: the saved inputs stay for the retry"
                    );
                    assert_eq!(shown(game, lp), before, "{stage:?}");
                    assert_rested(game, lp, 13);
                }
                let mut turn = None;
                assert!(
                    game.as_player(lp, 13, |_, lp| {
                        let body = lp.common.pl.player.as_ref().unwrap();
                        turn = Some((
                            lp.common.pl.portal_player.cooldown,
                            sunrise_sim::lan::guest::SavedBody::of(body),
                            body.health.tick_count,
                        ));
                    })
                    .is_some()
                );
                assert_eq!(
                    turn,
                    Some((123, saved, 5)),
                    "the retry builds the body from the saved inputs"
                );
                assert!(has_body(game), "the retry builds the body");
            });
        });
    }

    fn put_boat(lp: &mut ServerTurn, id: u32, at: [f64; 3]) {
        let boat = sunrise_gameplay_common::game::boats_common::Boat::new(
            id,
            "oak".into(),
            sunrise_core::geometry::Vec3::new(at[0], at[1], at[2]),
            0.0,
        );
        lp.common.lv.entities.boats.push(boat);
    }

    fn rest_at(game: &crate::game::ServerGame<'_>, conn: u32) -> [f64; 3] {
        let host = game.server.lan.as_ref().unwrap();
        let key = host.hub.guest(conn).unwrap().player;
        game.server.players.body_view(key).unwrap().body.position()
    }

    /// Boarding a vehicle across a chunk edge leaves the seat the hub published in place at exit, with one correction and the chunk the guest left held.
    #[test]
    #[ignore = "daily"]
    fn boarding_across_a_chunk_edge_keeps_the_published_seat() {
        with_guests(|game| {
            game.with_turn(|game, lp| {
                put_boat(lp, 700, [20.5, 64.0, 5.5]);
                let corrections = |game: &crate::game::ServerGame<'_>| {
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .teleport_counter
                };
                let before = corrections(game);
                game.as_player(lp, 12, |game, lp| game.start_riding(lp, 700))
                    .expect("guest 12 takes a turn");
                let at = rest_at(game, 12);
                assert!(
                    (16.0..32.0).contains(&at[0]),
                    "the resting body sits in the boat's chunk: {at:?}"
                );
                let g = game.server.lan.as_ref().unwrap().hub.guest(12).unwrap();
                assert_eq!(g.teleport_counter, before + 1, "one correction");
                assert_eq!(g.held_ticket_chunk, Some((0, 0)), "the chunk it left");
                assert_eq!(
                    g.awaiting_teleport.map(|(_, to)| to),
                    Some(at),
                    "the client was sent the seat the server keeps"
                );
            });
        });
    }

    /// A guest hurt, or killed mid-dig, by the acting guest publishes to the resumed outer guest without a fault.
    #[test]
    #[ignore = "daily"]
    fn an_inner_guests_publications_reach_the_resumed_outer_guest() {
        use crate::game::commands::Target;
        with_guests(|game| {
            game.with_turn(|game, lp| {
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(13, |g| {
                        g.loaded = true;
                        g.load_timeout = 0;
                    })
                    .unwrap();
                game.as_player(lp, 13, |_, _| ())
                    .expect("guest 13 takes a turn");
                game.as_player(lp, 12, |game, lp| {
                    let hurt = game.hurt_target_from_source(
                        lp,
                        Target::Guest(13),
                        1.0,
                        "minecraft:generic",
                        None,
                        None,
                        None,
                    );
                    assert!(hurt);
                    let host = game.server.lan.as_ref().unwrap();
                    let record = game.server.players.by_conn_mut(host, 13).unwrap();
                    record.server.digging = Some(([1, 64, 1], [0; 3]));
                    record.server.last_progress = 3;
                    game.guest_forget_digging(lp, 13);
                    let host = game.server.lan.as_ref().unwrap();
                    let record = game.server.players.by_conn(host, 13).unwrap();
                    assert!(record.server.digging.is_none());
                    assert_eq!(record.server.last_progress, -1);
                })
                .expect("guest 12 takes a turn");
                assert_rested(game, lp, 12);
            });
        });
    }

    /// A nested dismount tells the guest who got out the riders left in their own order, the outer guest's included.
    #[test]
    #[ignore = "daily"]
    fn a_nested_dismount_tells_the_riders_left_in_their_own_order() {
        use crate::game::native_guest_turn_tests::{add_fixture_guest_listening, with_guest_body};
        with_guests(|game| {
            game.with_turn(|game, lp| {
                put_boat(lp, 700, [3.5, 64.0, 5.5]);
                let heard = add_fixture_guest_listening(game, 14);
                for (conn, order) in [(13, 3), (14, 1)] {
                    with_guest_body(game, conn, |body| {
                        *body.vehicle = Some(700);
                        body.presence.vehicle_order = order;
                    });
                }
                game.as_player(lp, 12, |game, lp| {
                    lp.common.pl.riding = Some(700);
                    lp.pl.presence.vehicle_order = 5;
                    game.as_player(lp, 14, |_, lp| lp.common.pl.riding = None)
                        .expect("guest 14 takes a nested turn");
                })
                .expect("guest 12 takes a turn");
                let left = heard
                    .try_iter()
                    .flat_map(|out| match out {
                        sunrise_sim::lan::Out::Packet(body) => vec![body],
                        sunrise_sim::lan::Out::Packets(bodies) => bodies,
                        sunrise_sim::lan::Out::Disconnect(_) => Vec::new(),
                    })
                    .filter_map(|body| {
                        let mut r = sunrise_protocol::buf::Reader::new(&body);
                        let id = r.varint().unwrap();
                        match sunrise_protocol::packets::play::Clientbound::decode(id, r.rest())
                            .unwrap()
                        {
                            sunrise_protocol::packets::play::Clientbound::SetPassengers(p) => {
                                Some(p)
                            }
                            _ => None,
                        }
                    })
                    .last()
                    .expect("the guest who got out hears who still rides");
                assert_eq!((left.vehicle, left.passengers), (700, vec![13, 12]));
            });
        });
    }

    /// An acting guest riding a boat counts for the movement guard and the rider check.
    #[test]
    #[ignore = "daily"]
    fn an_acting_guest_riding_a_boat_is_counted_as_its_rider() {
        use sunrise_gameplay_common::game::side_ops::lan::LanSideGameExt as _;
        with_guests(|game| {
            game.with_turn(|game, lp| {
                put_boat(lp, 700, [3.5, 64.0, 5.5]);
                game.as_player(lp, 12, |game, lp| {
                    lp.common.pl.riding = Some(700);
                    assert!(!game.server_boat_can_simulate_movement(lp, 700));
                    assert!(game.guest_rides(lp, 700));
                    assert!(game.server_boat_can_simulate_movement(lp, 701));
                    assert!(!game.guest_rides(lp, 701));
                })
                .expect("guest 12 takes a turn");
            });
        });
    }

    /// The action's fault outranks the exit's and the publication's, whichever way the turn was entered.
    #[test]
    #[ignore = "daily"]
    fn an_action_fault_outranks_a_post_exit_fault_and_leaves_no_sounds_queued() {
        with_guests(|game| {
            game.with_turn(|game, lp| {
                for through_swap in [false, true] {
                    failpoint::arm(At::PostExit, "post-exit fault");
                    let dimension = lp.common.lv.dim();
                    let fault = catch_unwind(AssertUnwindSafe(|| {
                        if through_swap {
                            game.with_player_swap(lp, 12, dimension, queue_sounds_then_fault);
                        } else {
                            game.as_player(lp, 12, queue_sounds_then_fault);
                        }
                    }))
                    .expect_err("the action fault propagates");
                    assert_eq!(
                        crate::game::dedicated::panic_message(fault.as_ref()),
                        "action fault",
                        "through_swap: {through_swap}"
                    );
                    assert!(!failpoint::armed(), "the publication ran and faulted");
                    assert_rested(game, lp, 12);
                }
            });
        });
    }
}
