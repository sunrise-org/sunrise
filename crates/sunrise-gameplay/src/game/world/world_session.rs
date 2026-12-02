use super::world_loading;
use sunrise_game_data::Result;

#[cfg(any(test, feature = "test-support"))]
impl crate::game::ServerGame<'_> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_world(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        request: world_loading::WorldRequest,
    ) -> Result<()> {
        let prepared = self.prepare_world_and_rules(request)?;
        self.finish_open_world(lp, prepared).map(|_| ())
    }
}
