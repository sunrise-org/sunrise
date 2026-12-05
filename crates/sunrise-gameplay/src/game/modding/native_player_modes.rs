//! A player's permission level for native server mods, through a
//! `PlayerRef` (docs/modding/src/how-to/native-mods.md): the `Player` reads the handle's game
//! mode reads don't give, and what the player may do to blocks and other
//! players (`mayUseItemAt`, `canHarmPlayer`). They return None for a stale
//! handle or a player who isn't online here.
use crate::game::ServerGame;
use mod_api::{BlockFace, GameMode, PlayerRef};
use sunrise_gameplay_common::game::native_server::PlayerRead;
use sunrise_gameplay_common::game::native_world_read_common::block_face_direction;
use sunrise_items::items::ItemStack;

impl ServerGame<'_> {
    /// The player's permission level, 0 to 4 (`Player.permissions()`,
    /// `PlayerList.getProfilePermissions`): an op's level, the
    /// single-player owner's 4 with commands allowed. A suspended player and a
    /// bodyless console keep their permission level. None for a stale player.
    pub fn player_permission_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
    ) -> Option<u8> {
        Some(match self.player_handle_read(lp, player) {
            Some(PlayerRead::Guest(g)) => g.mode.permission,
            // The command being executed keeps its source snapshot in `ui.registries`.
            // A live handle instead sees the same permission as the outgoing tree.
            Some(PlayerRead::Acting { .. }) => match self.server.players.actor_conn() {
                Some(_) => lp.pl.permission,
                None if self.common.allow_commands() => 4,
                None => 0,
            },
            None => {
                let key = self
                    .player_handle_key(lp, player)
                    .or_else(|| self.online_player_record(lp, player).map(|g| g.player))?;
                let players = crate::game::server_side::players::ServerPlayersRef::new(
                    &self.server.players,
                    &lp.common.pl,
                    &lp.pl,
                );
                sunrise_sim::lan::PlayerRecords::mode_view(&players, key)?.permission
            }
        })
    }
    /// `Player.hasInfiniteMaterials`: the `instabuild` ability, which
    /// creative mode gives.
    pub(in crate::game) fn player_has_infinite_materials(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
    ) -> Option<bool> {
        Some(self.player_handle_read(lp, player)?.instabuild())
    }
    /// `Player.canUseGameMasterBlocks`: `abilities.instabuild` and a permission
    /// level of at least 2, as command blocks, structure blocks and jigsaws ask.
    pub(in crate::game) fn player_can_use_game_master_blocks(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
    ) -> Option<bool> {
        let instabuild = self.player_handle_read(lp, player)?.instabuild();
        Some(instabuild && self.player_permission_level(lp, player)? >= 2)
    }
    /// `ServerPlayerGameMode.getPreviousGameModeForPlayer`: the mode the
    /// player last left (`previousPlayerGameType`, saved with the player), or
    /// `Some(None)` when they never changed mode. None for a stale or
    /// unavailable player.
    pub fn player_previous_game_mode(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
    ) -> Option<Option<GameMode>> {
        Some(match self.player_handle_read(lp, player)? {
            // The acting player's own: a guest's turn swaps theirs in.
            PlayerRead::Acting { .. } => lp.common.pl.previous_mode,
            PlayerRead::Guest(guest) => guest.mode.previous_mode,
        })
    }
    /// `Player.mayUseItemAt(pos, face, stack)`: the game's own check for an
    /// item used on a block (`Game::may_use_item_at`), with the player's
    /// `mayBuild` as the handle reads it. None for a stale or unavailable
    /// player, and for a guest in another level than the one in place, whose
    /// blocks it can't test.
    pub(in crate::game) fn player_may_use_item_at(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
        pos: [i32; 3],
        face: BlockFace,
        stack: &ItemStack,
    ) -> Option<bool> {
        if let PlayerRead::Guest(guest) = self.player_handle_read(lp, player)?
            && guest.dimension != lp.common.lv.dim().id()
        {
            return None;
        }
        let may_build = self.player_may_build(lp, player)?;
        Some(self.may_use_item_at(lp, may_build, pos, block_face_direction(face), stack))
    }
    /// `ServerPlayer.canHarmPlayer(other)`: the `pvp` rule and the two
    /// players' teams, as an attack, an arrow or a trident asks them
    /// (`player_may_harm`). None when either handle is stale or unavailable.
    pub(in crate::game) fn player_can_harm(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
        other: PlayerRef,
    ) -> Option<bool> {
        self.player_handle_read(lp, player)?;
        self.player_handle_read(lp, other)?;
        let attacker =
            self.native_target_team(lp, self.native_entity_target(lp, player.entity())?)?;
        let victim = self.native_target_team(lp, self.native_entity_target(lp, other.entity())?)?;
        Some(self.player_may_harm(
            player.entity().id() as i32,
            other.entity().id() as i32,
            attacker,
            victim,
        ))
    }
}

use sunrise_gameplay_common::game::game_mode_common::GameModeCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::native_server::NativeServerGameExt1 as _;

#[cfg(test)]
mod instabuild_tests {
    use super::*;
    use crate::game::native_guest_turn_tests::with_guests;
    use sunrise_gameplay_common::game::SideGame;

    #[ignore = "daily"]
    #[test]
    fn survival_with_instabuild_and_creative_without_instabuild_follow_instabuild() {
        mod_platform::__private::test_platform::install();
        with_guests(|game| {
            game.with_turn(|game, lp| {
                let (a, b) = (game.player(lp, 12).unwrap(), game.player(lp, 13).unwrap());
                let set = |game: &mut ServerGame<'_>, conn: u32, mode: GameMode, instabuild| {
                    let host = game.server.lan.as_ref().unwrap();
                    let mut parts = game
                        .server
                        .players
                        .by_conn_mut(host, conn)
                        .unwrap()
                        .mode_parts();
                    parts.set_mode(mode);
                    *parts.permission = 2;
                    parts.abilities.update_for_mode(mode.id());
                    parts.abilities.instabuild = instabuild;
                };
                set(game, 12, GameMode::Survival, true);
                assert_eq!(
                    a.has_infinite_materials(&SideGame::at_ref(&*game, lp)),
                    Some(true)
                );
                assert_eq!(
                    a.can_use_game_master_blocks(&SideGame::at_ref(&*game, lp)),
                    Some(true)
                );
                assert_eq!(
                    game.as_player(lp, 12, |game, lp| (
                        a.has_infinite_materials(&SideGame::at_ref(&*game, lp)),
                        a.can_use_game_master_blocks(&SideGame::at_ref(&*game, lp)),
                    ))
                    .unwrap(),
                    (Some(true), Some(true))
                );

                set(game, 13, GameMode::Creative, false);
                assert_eq!(
                    b.has_infinite_materials(&SideGame::at_ref(&*game, lp)),
                    Some(false)
                );
                assert_eq!(
                    b.can_use_game_master_blocks(&SideGame::at_ref(&*game, lp)),
                    Some(false)
                );
                assert_eq!(
                    game.as_player(lp, 13, |game, lp| (
                        b.has_infinite_materials(&SideGame::at_ref(&*game, lp)),
                        b.can_use_game_master_blocks(&SideGame::at_ref(&*game, lp)),
                    ))
                    .unwrap(),
                    (Some(false), Some(false))
                );
            });
        });
    }
}
