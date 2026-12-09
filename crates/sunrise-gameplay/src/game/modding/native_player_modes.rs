//! A player's permission level for native server mods, through a
//! `PlayerRef` (docs/modding/src/how-to/native-mods.md): the `Player` reads the handle's game
//! mode reads don't give, and what the player may do to blocks and other
//! players (`mayUseItemAt`, `mayInteract`, `canHarmPlayer`). They return None for a stale
//! handle or a player who isn't online here.
use crate::game::ServerGame;
use mod_api::{BlockFace, GameMode, PlayerRef};
use sunrise_core::position::BlockPos;
use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
use sunrise_gameplay_common::game::native_server::PlayerRead;
use sunrise_gameplay_common::game::native_world_read_common::block_face_direction;
use sunrise_items::items::ItemStack;

impl ServerGame<'_> {
    /// The player's permission level, 0 to 4 (`Player.permissions()`,
    /// `PlayerList.getProfilePermissions`): an op's level, the
    /// single-player owner's 4 with commands allowed. A displaced connected
    /// player keeps their permission level even while their body is unavailable.
    /// None for a stale or unavailable player.
    pub fn player_permission_level(&self, player: PlayerRef) -> Option<u8> {
        let read = self
            .player_handle_read(player)
            .or_else(|| self.online_player_record(player).map(PlayerRead::Guest))?;
        Some(match read {
            PlayerRead::Guest(g) => g.permission,
            // The command being executed keeps its source snapshot in `ui.registries`.
            // A live handle instead sees the same permission as the outgoing tree.
            PlayerRead::Acting { .. } => match self.server.lan_acting {
                Some(conn) => self.command_guest(conn)?.permission,
                None if self.common.allow_commands() => 4,
                None => 0,
            },
        })
    }
    /// `Player.hasInfiniteMaterials`: the `instabuild` ability, which
    /// creative mode gives.
    pub(in crate::game) fn player_has_infinite_materials(&self, player: PlayerRef) -> Option<bool> {
        Some(self.player_handle_read(player)?.instabuild())
    }
    /// `Player.canUseGameMasterBlocks`: `abilities.instabuild` and a permission
    /// level of at least 2, as command blocks, structure blocks and jigsaws ask.
    pub(in crate::game) fn player_can_use_game_master_blocks(
        &self,
        player: PlayerRef,
    ) -> Option<bool> {
        let instabuild = self.player_handle_read(player)?.instabuild();
        Some(instabuild && self.player_permission_level(player)? >= 2)
    }
    /// `ServerPlayerGameMode.getPreviousGameModeForPlayer`: the mode the
    /// player last left (`previousPlayerGameType`, saved with the player), or
    /// `Some(None)` when they never changed mode. None for a stale or
    /// unavailable player.
    pub fn player_previous_game_mode(&self, player: PlayerRef) -> Option<Option<GameMode>> {
        Some(match self.player_handle_read(player)? {
            // The acting player's own: a guest's turn swaps theirs in.
            PlayerRead::Acting { .. } => self.common.previous_mode,
            PlayerRead::Guest(guest) => guest.previous_game_mode.and_then(GameMode::from_id),
        })
    }
    /// `Player.mayUseItemAt(pos, face, stack)`: the game's own check for an
    /// item used on a block (`Game::may_use_item_at`), with the player's
    /// `mayBuild` as the handle reads it. None for a stale or unavailable
    /// player, and for a guest in another level than the one in place, whose
    /// blocks it can't test.
    pub(in crate::game) fn player_may_use_item_at(
        &self,
        player: PlayerRef,
        pos: [i32; 3],
        face: BlockFace,
        stack: &ItemStack,
    ) -> Option<bool> {
        if let PlayerRead::Guest(guest) = self.player_handle_read(player)?
            && guest.dimension != self.common.dim.id()
        {
            return None;
        }
        let may_build = self.player_may_build(player)?;
        Some(self.may_use_item_at(may_build, pos, block_face_direction(face), stack))
    }
    /// `ServerLevel.mayInteract(player, pos)`: whether the player may change
    /// the block at `pos` in the level in place, as the game's own block use,
    /// buckets and breaks ask (`may_interact_at` for the acting player). A
    /// guest's spawn protection comes from `spawn_protection_for`. Loads no
    /// chunks. None for a stale or unavailable player, and for a guest in
    /// another level than the one in place.
    pub(in crate::game) fn player_may_interact(
        &self,
        player: PlayerRef,
        pos: [i32; 3],
    ) -> Option<bool> {
        let spawn_protection = match self.player_handle_read(player)? {
            PlayerRead::Acting { .. } => self.server.lan_acting_spawn_protection,
            PlayerRead::Guest(guest) if guest.dimension != self.common.dim.id() => return None,
            PlayerRead::Guest(guest) => self
                .server
                .lan
                .as_ref()
                .and_then(|host| self.spawn_protection_for(host, guest.uuid)),
        };
        Some(self.may_interact_under(spawn_protection, BlockPos::new(pos[0], pos[1], pos[2])))
    }
    /// `ServerPlayer.canHarmPlayer(other)`: the `pvp` rule and the two
    /// players' teams, as an attack, an arrow or a trident asks them
    /// (`player_may_harm`). None when either handle is stale or unavailable.
    pub(in crate::game) fn player_can_harm(
        &self,
        player: PlayerRef,
        other: PlayerRef,
    ) -> Option<bool> {
        self.player_handle_read(player)?;
        self.player_handle_read(other)?;
        let attacker = self.native_target_team(self.native_entity_target(player.entity())?)?;
        let victim = self.native_target_team(self.native_entity_target(other.entity())?)?;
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

    #[ignore = "daily"]
    #[test]
    fn survival_with_instabuild_and_creative_without_instabuild_follow_instabuild() {
        mod_platform::__private::test_platform::install();
        with_guests(|game| {
            let (a, b) = (game.player(12).unwrap(), game.player(13).unwrap());
            game.server.lan.as_mut().unwrap().hub.guests.update(0, |g| {
                g.game_mode = 0;
                g.permission = 2;
                g.abilities.update_for_mode(0);
                g.abilities.instabuild = true;
            });
            assert_eq!(a.has_infinite_materials(&*game), Some(true));
            assert_eq!(a.can_use_game_master_blocks(&*game), Some(true));
            assert_eq!(
                game.as_guest(12, |game| (
                    a.has_infinite_materials(&*game),
                    a.can_use_game_master_blocks(&*game),
                ))
                .unwrap(),
                (Some(true), Some(true))
            );

            game.server.lan.as_mut().unwrap().hub.guests.update(1, |g| {
                g.game_mode = 1;
                g.permission = 2;
                g.abilities.update_for_mode(1);
                g.abilities.instabuild = false;
            });
            assert_eq!(b.has_infinite_materials(&*game), Some(false));
            assert_eq!(b.can_use_game_master_blocks(&*game), Some(false));
            assert_eq!(
                game.as_guest(13, |game| (
                    b.has_infinite_materials(&*game),
                    b.can_use_game_master_blocks(&*game),
                ))
                .unwrap(),
                (Some(false), Some(false))
            );
        });
    }
}

#[cfg(test)]
mod may_interact_tests {
    use super::*;
    use crate::game::native_guest_turn_tests::{with_guests, with_guests_for_role};
    use sunrise_gameplay_common::game::{
        execution_role::ExecutionRole, test_fixtures::fixture_root,
    };

    /// The world spawn at the origin, a spawn protection radius of 4 and guest 12 an operator:
    /// guest 13 is the one vanilla's `DedicatedServer.isUnderSpawnProtection` protects against.
    fn protect_spawn(game: &mut crate::game::ServerGame<'_>, radius: i32) {
        game.level.world_spawn = Some([0, 64, 0]);
        game.set_spawn_protection(radius);
        game.server.lan.as_mut().unwrap().hub.ops.insert(12, 4);
    }

    #[ignore = "daily"]
    #[test]
    fn a_dedicated_servers_spawn_protection_and_the_border_refuse_a_player() {
        mod_platform::__private::test_platform::install();
        with_guests_for_role(fixture_root(), ExecutionRole::DedicatedServer, |game| {
            assert_eq!(game.dim.id(), "minecraft:overworld");
            protect_spawn(game, 4);
            let (op, player) = (game.player(12).unwrap(), game.player(13).unwrap());
            let (inside, edge, outside) = ([4, 70, -4], [-4, 0, 4], [5, 64, 0]);
            for pos in [inside, edge] {
                assert_eq!(op.may_interact(&*game, pos), Some(true), "an operator");
                assert_eq!(
                    player.may_interact(&*game, pos),
                    Some(false),
                    "a non-operator"
                );
            }
            assert_eq!(player.may_interact(&*game, outside), Some(true));
            // In their own turn the player gets the answer the game's own block use reads.
            let acting = game
                .as_guest(13, |game| {
                    let at = sunrise_core::position::BlockPos::new(4, 70, -4);
                    (
                        player.may_interact(&*game, inside),
                        game.may_interact_at(at),
                    )
                })
                .unwrap();
            assert_eq!(acting, (Some(false), false));

            // Past the world border (half of 59999968 from the origin) no one may.
            let past_border = [29_999_984, 64, 0];
            assert_eq!(op.may_interact(&*game, past_border), Some(false));
            assert_eq!(player.may_interact(&*game, [29_999_983, 64, 0]), Some(true));
            assert_eq!(player.may_interact(&*game, past_border), Some(false));

            game.set_spawn_protection(0);
            assert_eq!(player.may_interact(&*game, inside), Some(true), "radius 0");

            let entity = player.entity();
            let stale = mod_api::__private::game::player_ref(
                mod_api::EntityRef::new(entity.epoch(), entity.id() + 100),
                player.uuid(),
            );
            assert_eq!(stale.may_interact(&*game, inside), None);
        });
    }

    #[ignore = "daily"]
    #[test]
    fn an_integrated_server_has_no_spawn_protection() {
        mod_platform::__private::test_platform::install();
        with_guests(|game| {
            protect_spawn(game, 4);
            let player = game.player(13).unwrap();
            assert_eq!(player.may_interact(&*game, [4, 70, -4]), Some(true));
            assert_eq!(
                player.may_interact(&*game, [29_999_984, 64, 0]),
                Some(false)
            );
        });
    }
}
