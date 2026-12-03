use crate::game::ServerGame;

impl ServerGame<'_> {
    pub(in crate::game) fn server_update_spawner_display(&mut self, _key: (i32, i32, i32)) -> bool {
        false
    }

    /// `PlayerList.isOp` for the player acting now: a server's guest by their
    /// own level, else the window's player.
    pub(in crate::game) fn acting_player_is_op(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> bool {
        lp.pl
            .lan_acting
            .map_or(self.common.ui.registries.permission, |_| lp.pl.permission)
            > 0
    }
}
