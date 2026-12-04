use super::*;
use crate::game::server_side::players::{
    Member, ServerPlayersRef, Suspension, turn_body_parts, turn_body_view, turn_mode_view,
};
#[cfg(test)]
use crate::game::server_side::server_lifecycle::interrupted_turn_tests::{
    Cut as TurnCut, indexed_return_probe, probe as turn_probe,
};
use crate::game::server_side::{Players, ServerPlayers, ServerTurn};
use sunrise_sim::lan::guest::Guest;
use sunrise_sim::lan::{GuestRead, HealthApply, PlayerBodies as _, PlayerProgress as _};

/// Restores the suspended player's ender chest block entity and open state.
fn restore_outer_ender(
    players: &mut Players,
    outer: Member,
    world: &mut sunrise_level::world::World,
    host_ender: Option<(i32, i32, i32)>,
) {
    let Some(key) = host_ender else {
        return;
    };
    if world.block_entities.get(&key).is_none() {
        world
            .block_entities
            .insert(key, BlockEntity::Chest(vec![None; 27]));
    }
    players
        .record_mut(outer)
        .expect("a guest turn keeps its outer player's record")
        .server
        .ender_open = Some(key);
}

// Drop a lower-priority panic payload inside a fence so a panicking destructor cannot unwind or mask the primary fault.
#[cold]
fn dispose_panic_payload(payload: ExitFault) {
    if let Err(secondary) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        std::mem::forget(secondary);
    }
}

fn keep_primary_fault(
    primary: Option<ExitFault>,
    secondary: Option<ExitFault>,
) -> Option<ExitFault> {
    match (primary, secondary) {
        (Some(keep), Some(discard)) => {
            dispose_panic_payload(discard);
            Some(keep)
        }
        (Some(keep), None) | (None, Some(keep)) => Some(keep),
        (None, None) => None,
    }
}

/// How far a turn's setup got, in the order it ran; an unwinding setup undoes the stages reached, last first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Setup {
    Lent,
    Extracted,
    Parked,
    Loaned,
    Attached,
    OuterOut,
    OuterLoaned,
    Settled,
    Acting,
}

/// What a guest's body held when its turn began; the resting body goes back to it at exit.
#[derive(Clone, Copy)]
struct ActionBaseline {
    position: [f64; 3],
    on_ground: bool,
    yaw: f32,
    pitch: f32,
    sprinting: bool,
    vehicle: Option<u32>,
    teleports: i32,
    mode: GameMode,
    abilities: sunrise_sim::lan::abilities::PlayerAbilities,
}

impl ActionBaseline {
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
            mode: lp.common.pl.mode,
            abilities: lp.common.pl.abilities,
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
        let mut lines = Vec::new();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.as_player(lp, conn, |game, lp| {
                game.capture_guest_messages(lp, &mut lines, f)
            })
        }));
        match res {
            Ok(Some(result)) => {
                self.send_guest_messages(conn, lines);
                self.server.lan.is_some().then_some(result)
            }
            Ok(None) => None,
            Err(payload) => {
                self.send_guest_messages(conn, lines);
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Restore the outer chat capture before the guest swap is unwound.
    pub(in crate::game) fn capture_guest_messages<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        messages: &mut Vec<sunrise_game_data::text::Text>,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> R {
        let outer = self.server.chat_capture.replace(Vec::new());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, lp)));
        *messages = std::mem::replace(&mut self.server.chat_capture, outer).unwrap_or_default();
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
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

    /// Resolves a player entity id even when a nested turn suspended that player in its slot.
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
            return Some(CombatPlayer::Actor);
        }
        let host = self.server.lan.as_ref()?;
        let players = &self.server.players;
        if let Some(record) = players.console().filter(|record| {
            record
                .common
                .player
                .as_ref()
                .is_some_and(|p| p.entity_id as u32 == id)
        }) {
            return Some(CombatPlayer::Home {
                member: Member::Console,
                record,
                row: None,
            });
        }
        let g = host.hub.guests.iter().find(|g| g.entity_id as u32 == id)?;
        Some(CombatPlayer::Home {
            member: Member::Player(g.player),
            record: players.get(g.player)?,
            row: Some(GuestRead::of(g, players)?),
        })
    }

    /// A parked guest's boxes in the host, unless an open turn has suspended the guest.
    pub(in crate::game) fn resting_boxes(&self, conn: u32) -> Option<&PlayerRecord> {
        if self.server.players.conn_suspended(conn) {
            return None;
        }
        self.server.players.by_conn(self.server.lan.as_ref()?, conn)
    }

    /// Suspension metadata for a player resolved by [`Self::combat_player`], if suspended.
    pub(in crate::game) fn suspension_of(&self, player: &CombatPlayer<'_>) -> Option<Suspension> {
        match player {
            CombatPlayer::Actor => None,
            CombatPlayer::Home { member, .. } => self.server.players.suspension(*member),
        }
    }

    /// `ServerLevel.players()` in turn: the host's own player, then each guest in the level.
    pub fn for_each_player(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut f: impl FnMut(&mut Self, &mut crate::game::server_side::ServerTurn),
    ) {
        if lp.common.pl.player.is_some() && !self.server.players.actor_fake() {
            f(self, lp);
        }
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
        let level = lp.lv.hub_level();
        let conns: Vec<u32> = host
            .hub
            .guests
            .iter()
            .filter(|g| {
                host.hub.here(level, g)
                    && g.loaded
                    && players.body_view(g.player).is_some_and(|b| !b.death.dead)
            })
            .map(|g| g.conn)
            .collect();
        for conn in conns {
            self.as_player(lp, conn, &mut f);
        }
    }
    /// A guest's turn, type-erased so every caller shares it: its state in place, the prior actor's back on every exit.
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
        // A guest already in a turn has its record out of place and cannot start another.
        if self.server.players.conn_in_action(conn) {
            return Err(TurnRefused::Nested);
        }
        let player_key = host.hub.guests[i].player;
        let at_rest = self.server.players.body_view(player_key);
        let fresh = at_rest.is_some_and(|b| b.body.motion().is_none());
        let loaded_cooldown = (fresh && at_rest.is_some_and(|b| b.carry.loaded_body.is_some()))
            .then(|| {
                self.server
                    .players
                    .progress_view(player_key)
                    .and_then(|p| p.data.persistent.as_ref())
                    .and_then(|tag| sunrise_sim::save::number(tag.get("PortalCooldown")))
                    .unwrap_or(0) as i32
            });
        let carry_before = at_rest.filter(|_| fresh).map(|b| b.carry.clone());
        if fresh && let Some((_, mut body, progress, mode)) = self.server.players.all(player_key) {
            super::guest_body::initialize(
                self.common.motion,
                &host.hub.guests[i],
                &mut body,
                progress.as_ref(),
                mode.view(),
            );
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
        let g = &host.hub.guests[i];
        self.server.players.sync_identity(
            player_key,
            g.conn,
            g.uuid,
            g.entity_id,
            g.is_fake(),
            &g.name,
        );
        let outer_member = match self.server.players.actor() {
            Some(actor) => Member::Player(actor),
            None => Member::Console,
        };
        let outer_conn = self.server.players.actor_identity().map(|id| id.conn);
        debug_assert!(
            outer_conn.is_none_or(|a| host.hub.guests.connection_index(a).is_some()),
            "an acting guest is in the hub"
        );
        let Ok(ticket) = self.server.players.enter(player_key, lp, outer_dimension) else {
            return Err(TurnRefused::Gone);
        };
        // `ServerPlayer.permissions()`: the guest's own command level for its turn.
        let guest_permission = lp.pl.permission;
        // The guest's state is in place and the prior actor's is suspended in its slot.
        let (outer_reach, swings, host_ender) = {
            let outer = self
                .server
                .players
                .record(outer_member)
                .expect("a guest turn keeps its outer player's record");
            (
                (outer.common.entity_reach, outer.common.block_reach),
                outer.common.swings_started,
                outer.server.ender_open,
            )
        };
        // Each stage the setup reaches is undone, last first, if it unwinds.
        let mut stage = Setup::Lent;
        let mut baseline = None;
        let region = self.with_source_permission(guest_permission, |sg| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some(host) = sg.server.lan.as_mut() else {
                    unreachable!("LanHost dropped inside a guest turn; closes are deferred");
                };
                host.hub.guests[i].residency.extract();
                reach(&mut stage, Setup::Extracted);
                {
                    let outer = sg
                        .server
                        .players
                        .record_mut(outer_member)
                        .expect("a guest turn keeps its outer player's record");
                    crate::game::server_side::storage_server::close_ender_chest_of(
                        &mut lp.common.lv.world,
                        &mut outer.server,
                    );
                }
                reach(&mut stage, Setup::Parked);
                lp.common.pl.hook.begin_loan();
                reach(&mut stage, Setup::Loaned);
                if let Some(cooldown) = loaded_cooldown {
                    lp.common.pl.portal_player.cooldown = cooldown;
                }
                if fresh {
                    // A new body starts without prior equipment, effect, sculk, or score state.
                    lp.pl.last_equipment = None;
                    lp.common.pl.potion_protection_for = Default::default();
                    lp.pl.potion_enchant_modifiers = Default::default();
                    lp.pl.sculk_steps = Default::default();
                    lp.pl.sculk_last_health = Default::default();
                    lp.pl.sculk_mount = Default::default();
                    lp.pl.score_recorded = Default::default();
                }
                lp.common.pl.player_attachments =
                    std::mem::take(host.hub.guests.attachments_mut(conn).unwrap());
                reach(&mut stage, Setup::Attached);
                // A new body starts with no record of the last combat tracker.
                if fresh {
                    lp.pl.combat.0.start_over();
                } else {
                    lp.pl.combat.0.start();
                }
                let g = &host.hub.guests[i];
                let (yaw, pitch) = (lp.common.pl.yaw, lp.common.pl.pitch);
                let abilities = lp.common.pl.abilities;
                let spectator = turn_mode_view(&lp.common.pl, &lp.pl).spectator();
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
                lp.pl.out.silent_position = None;
                lp.pl.out.rotation_forced = false;
                baseline = Some(ActionBaseline::of(lp, host.hub.guests[i].teleport_counter));
                match outer_conn {
                    Some(acting) => {
                        if let Some(guest) = host.hub.guest(acting) {
                            guest.residency.extract();
                        }
                    }
                    None => sg.common.resident_entities.local_player.extract(),
                }
                reach(&mut stage, Setup::OuterOut);
                let g = &host.hub.guests[i];
                let eye = g.eye_height(
                    turn_body_view(&lp.common.pl, &lp.pl),
                    turn_mode_view(&lp.common.pl, &lp.pl),
                );
                lp.common.pl.eye = eye as f32;
                // Until the reach is worked out below, the turn sees the prior actor's.
                (lp.common.pl.entity_reach, lp.common.pl.block_reach) = outer_reach;
                sg.common.sync_main_hand(&mut lp.common);
                let sneaking = lp.pl.presence.sneaking;
                let sprinting = turn_body_view(&lp.common.pl, &lp.pl).body.sprinting();
                sg.server_replace_pending_guest_ui(
                    lp,
                    crate::game::server_side::acting_state::ServerPendingGuestUi::default(),
                );
                lp.common.pl.craft_size = 2;
                lp.pl.craft_table = None;
                lp.common.pl.craft_grid.clear();
                lp.common.pl.craft_grid.resize(9, None);
                lp.common.pl.container = None;
                sg.server_set_acting_input(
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
                sg.common.player_border(&mut lp.common);
                let Some(host) = sg.server.lan.as_mut() else {
                    unreachable!("LanHost dropped inside a guest turn; closes are deferred");
                };
                lp.common.pl.station = None;
                let simulated = host.hub.guests[i].participates_in_player_simulation();
                if simulated {
                    sg.advancement_tree();
                }
                let Some(host) = sg.server.lan.as_mut() else {
                    unreachable!("LanHost dropped inside a guest turn; closes are deferred");
                };
                let g = &host.hub.guests[i];
                sg.server
                    .players
                    .record_mut(outer_member)
                    .expect("a guest turn keeps its outer player's record")
                    .common
                    .hook
                    .begin_loan();
                reach(&mut stage, Setup::OuterLoaned);
                lp.common.pl.adv_loaded = true;
                lp.pl.action.spawn_protection = spawn_protection;
                // The guest's swings are counted from the prior actor's count.
                lp.common.pl.swings_started = swings;
                g.residency.put_back();
                lp.common.pl.hook.finish_loan();
                reach(&mut stage, Setup::Settled);
                sg.bind_current_hook_residency(lp);
                if fresh {
                    sg.apply_effect_status(lp);
                }
                #[cfg(test)]
                turn_probe(sg, lp, TurnCut::Entry);
                lp.common.pl.entity_reach = sg.common.interaction_range(
                    &mut lp.common,
                    "minecraft:entity_interaction_range",
                    3.0,
                    5.0,
                );
                lp.common.pl.block_reach = sg.common.interaction_range(
                    &mut lp.common,
                    "minecraft:block_interaction_range",
                    4.5,
                    5.0,
                );

                reach(&mut stage, Setup::Acting);
                run(sg, lp);
            }))
        });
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
            if stage >= Setup::Attached {
                host.hub.guests.update(i, |g| {
                    g.attachments = std::mem::take(&mut lp.common.pl.player_attachments);
                });
            }
            if stage >= Setup::Parked {
                restore_outer_ender(
                    &mut self.server.players,
                    outer_member,
                    &mut lp.common.lv.world,
                    host_ender,
                );
            }
            lp.pl.out.player_sounds.clear();
            lp.pl.out.block_sounds.clear();
            lp.pl.out.packets.clear();
            lp.pl.out.entity_events.clear();
            lp.pl.out.equipment_breaks.clear();
            lp.pl.out.cooldowns.clear();
            lp.pl.out.ender_menus.clear();
            lp.pl.out.rotation_forced = false;
            lp.pl.out.silent_position = None;
            lp.pl.out.pending_ui = Default::default();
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

        // Commit the guest's changes and restore the suspended actor.
        let Some(host) = self.server.lan.as_ref() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        debug_assert_eq!(host.hub.guests.get(i).map(|g| g.conn), Some(conn));
        let mut turn_events = Vec::new();
        if let Some(p) = lp.common.pl.player.as_mut()
            && !p.events.is_empty()
        {
            turn_events.append(&mut p.events);
        }
        // Catch exit-hook panics so the guest swap is restored before the caller chooses which fault to propagate.
        let callbacks = if region_fault.is_some() {
            Ok(())
        } else {
            self.with_source_permission(guest_permission, |sg| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if !turn_events.is_empty() {
                        sg.record_combat(lp, &turn_events);
                        sg.wear_armor(lp, &turn_events);
                    }
                    // The mods hear the food level the turn changed, once, with the guest's state swapped in; they may change or undo it.
                    if let Some(now) = lp.common.pl.player.as_ref().map(|p| p.health.food.food)
                        && now != lp.pl.food_heard.0
                        && let Some((uuid, name)) = sg
                            .server
                            .players
                            .actor_identity()
                            .map(|id| (id.uuid, id.name.clone()))
                    {
                        let (from, saturation) = lp.pl.food_heard;
                        let (mut to, mut cancel) = (now, false);
                        sg.native_food_level_changed(lp, uuid, &name, from, &mut to, &mut cancel);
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
                    sg.run_deferred(lp);
                    // Player.playSound: everyone near but the guest, in the players' source.
                    if !lp.pl.out.player_sounds.is_empty() {
                        let mut sounds = Vec::new();
                        sounds.append(&mut lp.pl.out.player_sounds);
                        for (name, at, volume, pitch) in sounds {
                            let sound = LevelSound::new(&name, at, volume, pitch)
                                .in_source(SoundSource::Players);
                            sg.send_level_sound(lp, sound, Some(conn));
                        }
                    }
                    // Block-source sounds exclude the acting player, like player sounds.
                    if !lp.pl.out.block_sounds.is_empty() {
                        let mut sounds = Vec::new();
                        sounds.append(&mut lp.pl.out.block_sounds);
                        for (name, at, volume, pitch) in sounds {
                            let sound = LevelSound::new(&name, at, volume, pitch)
                                .in_source(SoundSource::Blocks);
                            sg.send_level_sound(lp, sound, Some(conn));
                        }
                    }
                }))
            })
        };
        let panic = callbacks.err();
        if panic.is_some() {
            self.record_open_turns();
        }
        // What the mods heard, or a setter wrote silently, is what the turn ends with, faulted or not.
        if let Some(p) = lp.common.pl.player.as_ref() {
            lp.pl.food_heard = (p.health.food.food, p.health.food.saturation);
        }
        lp.pl.out.player_sounds.clear();
        lp.pl.out.block_sounds.clear();
        // The guest's swings are theirs: the prior actor's own count stays theirs.
        lp.pl.swings += lp.common.pl.swings_started.wrapping_sub(swings);
        let Some(host) = self.server.lan.as_mut() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        if host.hub.guests[i].participates_online() {
            for packet in lp.pl.out.packets.drain(..) {
                host.hub.send_to(conn, &packet);
            }
        } else {
            lp.pl.out.packets.clear();
        }
        // ServerPlayer.connection.send: the guest's own entity events.
        let entity_id = host.hub.guests[i].entity_id;
        if host.hub.guests[i].participates_online() {
            for event in lp.pl.out.entity_events.drain(..) {
                host.hub.send_to(
                    conn,
                    &C::EntityEvent(play::EntityEvent {
                        id: entity_id,
                        event,
                    }),
                );
            }
        } else {
            lp.pl.out.entity_events.clear();
        }
        // LivingEntity.onEquippedItemBroken: `broadcastEntityEvent`, the guest too.
        let level = lp.lv.hub_level();
        for event in lp.pl.out.equipment_breaks.drain(..) {
            host.hub.entity_event(level, entity_id, event);
        }
        // ServerItemCooldowns.onCooldownStarted: the guest's own cooldown.
        if host.hub.guests[i].participates_online() {
            for (group, duration) in lp.pl.out.cooldowns.drain(..) {
                host.hub.send_to(
                    conn,
                    &C::Cooldown(play::Cooldown {
                        group: String::from(&*group),
                        duration,
                    }),
                );
            }
        } else {
            lp.pl.out.cooldowns.clear();
        }
        #[cfg(test)]
        turn_probe(self, lp, TurnCut::BeforeBodyReturn);
        #[cfg(test)]
        let host = self.server.lan.as_mut().unwrap();
        host.hub.guests[i].residency.extract();
        lp.common.pl.hook.begin_loan();
        // An ender chest the guest opened shows their inventory itself, not a stand-in block entity.
        self.close_ender_chest(lp);

        // What the action opened: handed to the guest instead of the host.
        let opened = lp.common.pl.container.take();
        let guest_table = lp.pl.craft_table.take();
        let opened_table = (lp.common.pl.craft_size == 3)
            .then_some(guest_table)
            .flatten();
        let opened_station = lp.common.pl.station.take();
        let guest_vehicle = lp.common.pl.riding;
        let crate::game::server_side::acting_state::ServerPendingGuestUi {
            sign_editor: guest_sign,
            lectern: guest_lectern,
            command_block: guest_command_block,
            mount: guest_mount,
        } = self.server_replace_pending_guest_ui(lp, Default::default());
        let turn_mode = lp.common.pl.mode;
        let baseline = baseline.expect("a turn that ran its action captured its baseline");
        // Every rider reads from its own record: the guest is acting with no vehicle, the others rest or are suspended.
        let aboard = match baseline.vehicle.filter(|_| guest_vehicle.is_none()) {
            None => Ok(Vec::new()),
            Some(v) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.seated_passengers(lp, v)
                    .into_iter()
                    .map(|(_, id, _)| id as i32)
                    .collect::<Vec<i32>>()
            })),
        };
        let (still_aboard, aboard_fault) = match aboard {
            Ok(aboard) => (aboard, None),
            Err(payload) => (Vec::new(), Some(payload)),
        };
        if aboard_fault.is_some() {
            self.record_open_turns();
        }
        let panic = keep_primary_fault(panic, aboard_fault);
        let mut ender_menus = Vec::new();
        if !lp.pl.out.ender_menus.is_empty() {
            ender_menus.append(&mut lp.pl.out.ender_menus);
        }
        let Some(host) = self.server.lan.as_mut() else {
            unreachable!("LanHost dropped inside a guest turn; closes are deferred");
        };
        enum TurnTeleport {
            Command([f64; 3], [bool; 3]),
            Position([f64; 3]),
            Rider([f64; 3], [bool; 3]),
        }
        let released_vehicle = baseline.vehicle.filter(|id| Some(*id) != guest_vehicle);
        let (stat_events, teleport) = host.hub.guests.update(i, |g| {
            let mut teleport = None;
            g.attachments = std::mem::take(&mut lp.common.pl.player_attachments);
            let left_vehicle = baseline.vehicle.filter(|_| guest_vehicle.is_none());
            if guest_vehicle.is_none() {
                g.vehicle_good = None;
            }
            let mut stat_events = Vec::new();
            if !lp.common.pl.stats.events.is_empty() {
                stat_events.append(&mut lp.common.pl.stats.events);
            }
            // `/rotate` sends the rotation alone, per action, rider or not.
            let forced = std::mem::take(&mut lp.pl.out.rotation_forced);
            let silent = lp.pl.out.silent_position.take();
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
                let rest = if g.teleport_counter == baseline.teleports {
                    silent.unwrap_or(baseline.position)
                } else {
                    baseline.rest(g)
                };
                let moved: f64 = (0..3).map(|k| (at[k] - rest[k]).powi(2)).sum();
                // The resting body stays where the turn began or the hub put it; the hub's teleport moves it.
                baseline.restore(m, rest);
                if let Some(vehicle) = left_vehicle {
                    g.send(&C::SetPassengers(play::SetPassengers {
                        vehicle: vehicle as i32,
                        passengers: still_aboard.clone(),
                    }));
                }
                if guest_vehicle.is_none() && (moved > 0.0001 || turned || teleported) {
                    if teleported {
                        teleport = Some(TurnTeleport::Command(at, teleported_delta));
                    } else {
                        teleport = Some(TurnTeleport::Position(at));
                    }
                } else if teleported {
                    teleport = Some(TurnTeleport::Rider(at, teleported_delta));
                }
            }
            #[cfg(test)]
            indexed_return_probe();
            (stat_events, teleport)
        });
        // The suspended actor's ender chest comes back, then its state returns to place.
        restore_outer_ender(
            &mut self.server.players,
            outer_member,
            &mut lp.common.lv.world,
            host_ender,
        );
        let guest_digging =
            lp.pl.digging.is_some() || lp.pl.delayed.is_some() || lp.pl.destroy_pos.is_some();
        #[cfg(test)]
        turn_probe(self, lp, TurnCut::BeforePop);
        // The suspended actor's state returns to place, the guest's to its slot.
        self.server.players.exit(ticket, lp);
        // The guest has left the stack: a fault closing its loans still has to mark it.
        let loans = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(host) = self.server.lan.as_mut() else {
                unreachable!("LanHost dropped inside a guest turn; closes are deferred");
            };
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
            #[cfg(test)]
            turn_probe(self, lp, TurnCut::AfterPop);
        }));
        let loans_fault = loans.err();
        // Everything below publishes to the clients and the mods, with the turn already restored.
        let post = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if loans_fault.is_some() {
                return;
            }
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
            // The mode change's flags first, then a mod's writes, as in vanilla.
            host.hub.apply_game_mode_transition(
                conn,
                (baseline.mode, baseline.abilities),
                turn_mode,
                &lp.common.lv.world,
                Some(self.common.collision),
                &mut players,
            );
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
            #[cfg(test)]
            turn_probe(self, lp, TurnCut::Stats);
            if !stat_events.is_empty()
                && let Some(name) = self
                    .server
                    .players
                    .identity(player_key)
                    .map(|id| id.name.clone())
            {
                self.stat_criteria_changed(&name, stat_events);
            }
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
            self.open_turn_ender_menus(lp, conn, ender_menus);
            self.drain_menu_opens(lp, conn);
            // The turn's teleports are in the hub now: the mods hear them.
            self.flush_teleport_notes(lp);
        }));
        let post_fault = loans_fault.or(post.err());
        if post_fault.is_some() {
            self.server.players.mark_fault(player_key);
        }
        let exit_fault = keep_primary_fault(panic, post_fault);
        // The body's fault outranks the exit callbacks', which outrank what the delivery after them raised.
        if let Some(payload) = region_fault {
            if let Some(discard) = exit_fault {
                dispose_panic_payload(discard);
            }
            std::panic::resume_unwind(payload);
        }
        Ok(exit_fault)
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
                Some(
                    self.server
                        .players
                        .console()?
                        .common
                        .player
                        .as_deref()?
                        .entity_id as u32,
                )
            })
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
            Some(CombatPlayer::Actor) => self.remember_player_target(lp, target),
            Some(CombatPlayer::Home { row: None, .. }) => {
                if let Some(body) = self
                    .server
                    .players
                    .console_mut()
                    .and_then(|spare| spare.common.player.as_mut())
                {
                    body.health.last_hurt_mob = target.map(|id| (id, body.health.tick_count));
                }
            }
            Some(CombatPlayer::Home {
                row: Some(guest), ..
            }) => {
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
        let result = self.as_player_at(lp, gi, conn, f).ok();
        if result.is_some() && self.server.players.actor().is_none() && !lp.pl.deferred.is_empty() {
            self.run_deferred(lp);
        }
        result
    }

    /// `as_player`, except that a guest whose turn this already is runs `f` where it stands:
    /// the pickups a mod asks for in a guest's own turn reach the same code the pass uses.
    pub(in crate::game) fn as_player_here<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Option<R> {
        if self.server.players.actor_conn() == Some(conn) {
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
        // The guest's progress and the suspended actor were restored before propagating a panic.
        // When the body and the turn's exit work both unwound, the body's fault is the one
        // that propagates, as it would without the exit work.
        match (result, exit_fault) {
            (Ok(result), None) => Ok(result),
            (Err(payload), discard) => {
                if let Some(discard) = discard {
                    dispose_panic_payload(discard);
                }
                std::panic::resume_unwind(payload);
            }
            (Ok(_), Some(payload)) => std::panic::resume_unwind(payload),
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
        host.hub
            .damage_event(lp.lv.hub_level(), id, kind, None, None, at, &players);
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

    const STAGES: [Setup; 7] = [
        Setup::Extracted,
        Setup::Parked,
        Setup::Loaned,
        Setup::Attached,
        Setup::OuterOut,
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
            swaps: game.server.players.stack_conns().collect(),
            acting: game.server.players.actor_conn(),
            body: lp.common.pl.player.as_ref().map(|p| {
                (
                    p.entity_id as i64,
                    [p.position.x, p.position.y, p.position.z],
                )
            }),
            inventory: lp.common.pl.inventory.clone(),
            book: format!("{:?}", lp.pl.data.recipe_book),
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
        assert!(
            !game.server.players.in_player_action() && game.server.players.actor_conn().is_none()
        );
        assert!(
            lp.pl.out.player_sounds.is_empty()
                && lp.pl.out.block_sounds.is_empty()
                && lp.pl.out.ender_menus.is_empty()
        );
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
            record.server.out.player_sounds.is_empty()
                && record.server.out.block_sounds.is_empty()
                && record.server.out.ender_menus.is_empty()
        );
    }

    fn queue_sounds_and_ender_then_fault(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut ServerTurn,
        player: mod_api::PlayerRef,
    ) {
        let sound = (
            "minecraft:entity.generic.hurt".to_owned(),
            [0.0; 3],
            1.0,
            1.0,
        );
        lp.pl.out.player_sounds.push(sound.clone());
        lp.pl.out.block_sounds.push(sound);
        assert_eq!(
            game.player_open_ender_chest(
                lp,
                player,
                sunrise_game_data::text::Text::literal("faulted ender chest"),
            ),
            Ok(true)
        );
        panic!("action fault");
    }

    #[test]
    fn keep_primary_fault_contains_panicking_secondary_drop() {
        struct Boom;
        impl Drop for Boom {
            fn drop(&mut self) {
                panic!("secondary drop panic");
            }
        }
        let primary: ExitFault = Box::new("primary fault");
        let secondary: ExitFault = Box::new(Boom);
        let kept =
            keep_primary_fault(Some(primary), Some(secondary)).expect("primary payload survives");
        assert_eq!(
            crate::game::dedicated::panic_message(kept.as_ref()),
            "primary fault"
        );
    }

    /// The acting player resolves to `Actor`; the console, a resting guest and a suspended guest to `Home`.
    #[test]
    #[ignore = "daily"]
    fn combat_player_variants() {
        with_guests(|game| {
            game.with_turn(|game, lp| {
                let mut host_body = sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    sunrise_core::geometry::Vec3::new(0.0, 64.0, 0.0),
                );
                host_body.entity_id = 1;
                lp.common.pl.player = Some(Box::new(host_body));
                game.as_player(lp, 13, |_, _| ())
                    .expect("guest 13 takes a turn");
                let (id12, key12, id13, key13) = {
                    let host = game.server.lan.as_ref().unwrap();
                    let (g12, g13) = (host.hub.guest(12).unwrap(), host.hub.guest(13).unwrap());
                    (
                        g12.entity_id as u32,
                        g12.player,
                        g13.entity_id as u32,
                        g13.player,
                    )
                };
                let console_id = |game: &crate::game::ServerGame<'_>| {
                    game.server
                        .players
                        .console()
                        .and_then(|record| record.common.player.as_ref())
                        .map(|p| p.entity_id as u32)
                };
                game.as_player(lp, 12, |game, lp| {
                    let actor = lp.common.pl.player.as_ref().unwrap().entity_id as u32;
                    assert_eq!(actor, id12);
                    let found = game.combat_player(lp, actor).expect("the actor resolves");
                    assert!(matches!(found, CombatPlayer::Actor));
                    assert!(game.suspension_of(&found).is_none());

                    let console = console_id(game).expect("the console has a body");
                    let found = game
                        .combat_player(lp, console)
                        .expect("the console resolves");
                    assert!(matches!(
                        found,
                        CombatPlayer::Home {
                            member: Member::Console,
                            row: None,
                            ..
                        }
                    ));

                    let found = game
                        .combat_player(lp, id13)
                        .expect("a resting guest resolves");
                    assert!(matches!(
                        found,
                        CombatPlayer::Home { member: Member::Player(key), row: Some(_), .. }
                            if key == key13
                    ));
                    assert!(game.suspension_of(&found).is_none());

                    game.as_player(lp, 13, |game, lp| {
                        let found = game
                            .combat_player(lp, id12)
                            .expect("a suspended guest resolves");
                        assert!(matches!(
                            found,
                            CombatPlayer::Home { member: Member::Player(key), row: Some(_), .. }
                                if key == key12
                        ));
                        assert!(game.suspension_of(&found).is_some());
                    })
                    .expect("guest 13 takes a nested turn");
                })
                .expect("guest 12 takes a turn");
            });
        });
    }

    /// A setup that faults at any stage of a nested turn leaves the enclosing turn as it was.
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
                let record = game.server.players.get_mut(key).unwrap();
                record.server.data.persistent = Some(sunrise_core::nbt::Tag::compound([(
                    "PortalCooldown",
                    sunrise_core::nbt::Tag::Int(123),
                )]));
                let carry = record.body_parts().carry;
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

    /// Seating a guest on a general seat across a chunk edge holds the chunk it left and keeps the seat.
    #[test]
    #[ignore = "daily"]
    fn seating_across_a_chunk_edge_holds_the_origin_chunk() {
        with_guests(|game| {
            game.with_turn(|game, lp| {
                let stand = sunrise_sim::entities::ArmorStand::new(
                    850,
                    sunrise_core::geometry::Vec3::new(20.5, 64.0, 5.5),
                    0.0,
                );
                lp.common.lv.entities.armor_stands.push(stand);
                let before = game
                    .server
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .guest(12)
                    .unwrap()
                    .teleport_counter;
                let mut seat = None;
                game.as_player(lp, 12, |game, lp| {
                    let found = game.seat(lp, 850).expect("a stand is a seat");
                    seat = Some(found.player_seat());
                    game.board_seat(lp, 850, found);
                })
                .expect("guest 12 takes a turn");
                let seat = seat.unwrap();
                assert_eq!(rest_at(game, 12), [seat.x, seat.y, seat.z]);
                assert!(
                    (16.0..32.0).contains(&seat.x),
                    "the seat is across the edge"
                );
                let g = game.server.lan.as_ref().unwrap().hub.guest(12).unwrap();
                assert_eq!(g.teleport_counter, before + 1, "one correction");
                assert_eq!(g.held_ticket_chunk, Some((0, 0)), "the chunk it left");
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

    /// The riders the last `SetPassengers` heard on `rx` names.
    fn heard_passengers(rx: std::sync::mpsc::Receiver<sunrise_sim::lan::Out>) -> (i32, Vec<i32>) {
        let left = rx
            .try_iter()
            .flat_map(|out| match out {
                sunrise_sim::lan::Out::Packet(body) => vec![body],
                sunrise_sim::lan::Out::Packets(bodies) => bodies,
                sunrise_sim::lan::Out::Disconnect(_) => Vec::new(),
            })
            .filter_map(|body| {
                let mut r = sunrise_protocol::buf::Reader::new(&body);
                let id = r.varint().unwrap();
                match sunrise_protocol::packets::play::Clientbound::decode(id, r.rest()).unwrap() {
                    sunrise_protocol::packets::play::Clientbound::SetPassengers(p) => Some(p),
                    _ => None,
                }
            })
            .last()
            .expect("the guest who got out hears who still rides");
        (left.vehicle, left.passengers)
    }

    /// A nested dismount tells the guest who got out the riders left in their own order, the outer guest's and the console's included.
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
                lp.common.pl.riding = Some(700);
                game.server.riding_order = 4;
                let mut body = sunrise_sim::motion::PlayerMotion::new(
                    game.common.motion,
                    sunrise_core::geometry::Vec3::new(3.5, 64.0, 5.5),
                );
                body.entity_id = 1;
                let console = body.entity_id;
                lp.common.pl.player = Some(Box::new(body));
                game.as_player(lp, 12, |game, lp| {
                    lp.common.pl.riding = Some(700);
                    lp.pl.presence.vehicle_order = 5;
                    game.as_player(lp, 14, |_, lp| lp.common.pl.riding = None)
                        .expect("guest 14 takes a nested turn");
                })
                .expect("guest 12 takes a turn");
                assert_eq!(heard_passengers(heard), (700, vec![13, console, 12]));
            });
        });
    }

    /// A top-level dismount tells the guest who got out the riders left, the console's included.
    #[test]
    #[ignore = "daily"]
    fn a_top_level_dismount_keeps_the_console_among_the_riders_left() {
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
                lp.common.pl.riding = Some(700);
                game.server.riding_order = 4;
                let mut body = sunrise_sim::motion::PlayerMotion::new(
                    game.common.motion,
                    sunrise_core::geometry::Vec3::new(3.5, 64.0, 5.5),
                );
                body.entity_id = 1;
                let console = body.entity_id;
                lp.common.pl.player = Some(Box::new(body));
                game.as_player(lp, 14, |_, lp| lp.common.pl.riding = None)
                    .expect("guest 14 takes a turn");
                assert_eq!(heard_passengers(heard), (700, vec![13, console]));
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
                let uuid = game
                    .server
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .guest(12)
                    .unwrap()
                    .uuid;
                let player = {
                    use sunrise_gameplay_common::game::SideGame as _;
                    let at = game.at_ref(lp);
                    let host: &dyn mod_api::Host = &at;
                    host.player(uuid).expect("guest 12 handle")
                };
                for (through_swap, panic_on_drop) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    if panic_on_drop {
                        failpoint::arm_panic_on_drop(At::PostExit, "post-exit fault");
                    } else {
                        failpoint::arm(At::PostExit, "post-exit fault");
                    }
                    let dimension = lp.common.lv.dim();
                    let fault = catch_unwind(AssertUnwindSafe(|| {
                        if through_swap {
                            game.with_player_swap(lp, 12, dimension, |g, lp| {
                                queue_sounds_and_ender_then_fault(g, lp, player);
                            });
                        } else {
                            game.as_player(lp, 12, |g, lp| {
                                queue_sounds_and_ender_then_fault(g, lp, player);
                            });
                        }
                    }))
                    .expect_err("the action fault propagates");
                    assert_eq!(
                        crate::game::dedicated::panic_message(fault.as_ref()),
                        "action fault",
                        "through_swap: {through_swap}, panic_on_drop: {panic_on_drop}"
                    );
                    assert!(!failpoint::armed(), "the publication ran and faulted");
                    assert_rested(game, lp, 12);
                    game.as_player(lp, 12, |_, _| ()).expect("next turn runs");
                    assert!(
                        game.server
                            .lan
                            .as_ref()
                            .unwrap()
                            .hub
                            .guest(12)
                            .unwrap()
                            .menu
                            .is_none(),
                        "discarded ender menu must not open on the next turn"
                    );
                }
                // A clean action whose publication faults still drops its accepted ender menu.
                failpoint::arm(At::PostExit, "post-exit fault");
                let fault = catch_unwind(AssertUnwindSafe(|| {
                    game.as_player(lp, 12, |g, lp| {
                        assert_eq!(
                            g.player_open_ender_chest(
                                lp,
                                player,
                                sunrise_game_data::text::Text::literal("post-exit ender chest"),
                            ),
                            Ok(true)
                        );
                    });
                }))
                .expect_err("post-exit fault propagates");
                assert_eq!(
                    crate::game::dedicated::panic_message(fault.as_ref()),
                    "post-exit fault"
                );
                assert_rested(game, lp, 12);
                game.as_player(lp, 12, |_, _| ()).expect("next turn runs");
                assert!(
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .menu
                        .is_none(),
                    "post-exit fault must not leak ender menu into the next turn"
                );
                // Control: a non-faulting turn opens the requested ender chest menu.
                game.as_player(lp, 12, |g, lp| {
                    assert_eq!(
                        g.player_open_ender_chest(
                            lp,
                            player,
                            sunrise_game_data::text::Text::literal("ok ender chest"),
                        ),
                        Ok(true)
                    );
                })
                .expect("control turn runs");
                assert!(
                    game.server
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guest(12)
                        .unwrap()
                        .menu
                        .is_some(),
                    "control turn opens the ender chest menu"
                );
            });
        });
    }
}
