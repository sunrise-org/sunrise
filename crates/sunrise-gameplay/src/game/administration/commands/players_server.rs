use super::Target;
use crate::game::server_side::levels::LevelId;
use sunrise_command::args::Selector;
use sunrise_game_data::text::Text;

impl crate::game::ServerGame<'_> {
    /// The exact loaded level the guest `conn` is in, or None with one warning.
    pub(in crate::game) fn guest_level_id(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        conn: u32,
    ) -> Option<LevelId> {
        let guest = self.server.lan.as_ref()?.hub.guest(conn)?;
        let level = super::super::Dim::try_from_id(&guest.dimension)
            .and_then(|dim| LevelId::loaded(lp, self, dim));
        if level.is_none() {
            log::warn!(
                "guest {conn} is in {}, which is not loaded",
                guest.dimension
            );
        }
        level
    }
    /// Run `f` for the player `t`: in place, or with the guest's state swapped
    /// in, in their level, as their own turn. Return `None` if the target is
    /// not a reachable player or their level cannot be entered.
    /// What `f` tells the player (`system_message`) goes to their chat; the
    /// command's own feedback is the caller's to send.
    pub fn for_player<T>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        t: Target,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> T,
    ) -> Option<T> {
        let conn = match t {
            Target::Player => return Some(f(self, lp)),
            // Their body is in place, but a nested call can be in another level: run in theirs.
            Target::Guest(conn) if self.server.players.actor_conn() == Some(conn) => {
                let theirs = self.guest_level_id(lp, conn)?;
                return match self.run_in_level_exact(lp, theirs, f) {
                    Ok(out) => Some(out),
                    Err(e) => {
                        log::warn!("could not enter {}: {e}", theirs.key.dim.id());
                        None
                    }
                };
            }
            Target::Guest(conn) => conn,
            _ => return None,
        };
        let back = lp.common.lv.dim();
        let theirs = self.guest_level_id(lp, conn)?;
        // One scope around the swap and messages: the caller's level comes back when it ends.
        let turn = self.run_in_level_exact(lp, theirs, |game, lp| -> Option<T> {
            let mut messages = Vec::new();
            let swapped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                game.with_player_swap(lp, conn, back, |game, lp| {
                    game.capture_guest_messages(lp, &mut messages, f)
                })
            }));
            // Messages reach the guest in their level, before the caller's level comes back.
            game.send_guest_messages(conn, messages);
            match swapped {
                Ok(out) => out,
                // Resumed inside the scope so the guard restores under its own catch.
                Err(payload) => std::panic::resume_unwind(payload),
            }
        });
        match turn {
            Ok(out) => out,
            Err(e) => {
                log::warn!("could not enter {}: {e}", theirs.key.dim.id());
                None
            }
        }
    }
    /// The guests a selector looks at, in join order (`PlayerList.getPlayers`),
    /// the one in place as `Target::Player`: all of them, or those in the
    /// source's level when it limits the search to a place
    /// (`isWorldLimited`); with only the `Entity::isAlive` ones when
    /// `alive_only` (the built-in `@e` and `@n`).
    pub(in crate::game::server_side) fn player_candidates(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        s: &Selector,
        alive_only: bool,
    ) -> Vec<Target> {
        let limited = s.distance.is_some()
            || s.pos.iter().any(Option::is_some)
            || s.delta.iter().any(Option::is_some);
        let here = lp.common.lv.dim().id();
        let in_place = self
            .server
            .players
            .actor_conn()
            .filter(|_| lp.common.pl.player.is_some());
        let players = crate::game::server_side::players::ServerPlayersRef::new(
            &self.server.players,
            &lp.common.pl,
            &lp.pl,
        );
        self.server
            .lan
            .iter()
            .flat_map(|h| h.hub.online_players())
            .filter(|g| self.native_command_player_available(lp, g))
            .filter(|g| !limited || g.dimension == here || Some(g.conn) == in_place)
            .filter(|g| {
                !alive_only
                    || sunrise_sim::lan::GuestRead::of(g, &players)
                        .is_some_and(|g| !g.body.death.dead && g.body.body.health() > 0.0)
            })
            .map(|g| {
                if Some(g.conn) == in_place {
                    Target::Player
                } else {
                    Target::Guest(g.conn)
                }
            })
            .collect()
    }
    /// `PlayerList.getPlayerByName`: names are not case sensitive. Sunrise:
    /// on a server where a mod gave players nicknames
    /// (`native_set_nickname`), a name no player has finds the player going
    /// by it, without its `~` or with it (quoted), so `/msg` and `/tell`
    /// reach a player by the name chat shows. No nickname, no change.
    pub(in crate::game::server_side) fn player_named(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        name: &str,
    ) -> Option<Target> {
        if !self.server.players.actor_fake()
            && lp.common.pl.player.is_some()
            && name.eq_ignore_ascii_case(self.acting_player_name(lp))
        {
            return Some(Target::Player);
        }
        self.command_players(lp)
            .find(|g| g.name.eq_ignore_ascii_case(name))
            .map(|g| Target::Guest(g.conn))
            .or_else(|| self.player_nicknamed(lp, name))
    }
    /// The name of the server's own source: "Rcon" for a command an RCON client sent
    /// (`RconConsoleSource`), "Server" otherwise (`MinecraftServer.createCommandSourceStack`).
    pub(in crate::game::server_side) fn server_name(&self) -> Text {
        Text::literal(if self.server.rcon_source {
            "Rcon"
        } else {
            "Server"
        })
    }
    /// `CommandSourceStack.getDisplayName`: the executing entity's name, the
    /// command block's or minecart's own name when the source has no entity,
    /// or the server's.
    pub(in crate::game::server_side) fn source_display_name(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Text {
        match &self.server.command_source {
            Some(source) => match source.entity {
                Some(target) => self.target_name(lp, target),
                None => source
                    .block
                    .and_then(|pos| match lp.common.lv.world.block_entities.get(&pos) {
                        Some(sunrise_level::containers::BlockEntity::CommandBlock(block)) => {
                            Some(block.name())
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        source.cart.and_then(|id| {
                            lp.common
                                .lv
                                .entities
                                .carts
                                .iter()
                                .find(|cart| cart.core.id == id)
                                .map(|cart| cart.command.name())
                        })
                    })
                    .unwrap_or_else(|| self.server_name()),
            },
            None => self.player_display_name(lp),
        }
    }
    /// The entity the command runs as (`CommandSourceStack.getEntity`): a
    /// command typed by the player in place runs as them, the server
    /// console's as nobody.
    pub fn source_entity(&self, lp: &crate::game::server_side::ServerTurn) -> Option<Target> {
        match &self.server.command_source {
            Some(s) => s.entity,
            None => lp.common.pl.player.is_some().then_some(Target::Player),
        }
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
