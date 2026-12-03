#[cfg(any(test, feature = "test-support"))]
impl crate::game::ServerGame<'_> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn tick_guests(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        use crate::game::server_side::lan_actions_server::building_cache;
        building_cache(
            self.server.lan.as_ref(),
            &crate::game::server_side::players::ServerPlayersRef::new(
                &self.server.players,
                &lp.common.pl,
                &lp.pl,
            ),
        );
        self.tick_guests_inner(lp);
        building_cache(
            None,
            &crate::game::server_side::players::ServerPlayersRef::new(
                &self.server.players,
                &lp.common.pl,
                &lp.pl,
            ),
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "tests/dig_tick_order_tests.rs"]
pub mod dig_tick_order_tests;
