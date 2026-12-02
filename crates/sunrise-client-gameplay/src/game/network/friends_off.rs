//! Play with Friends left out of the build (the `friends` feature off, as in the server build):
//! no world is shared, the pause menu has no Friends button (`friends_shown` is false, as on
//! another server) and the Driver's `friends` says it isn't there. game/friends.rs is the real one.
use super::Screen;
use sunrise_client::hud::HudBatch;
use sunrise_game_data::Result;

/// The pause menu's Friends icon is vanilla's, drawn inactive: its name for the widget tree.
pub const TITLE: &str = "Play with Friends";
pub(in crate::game::client_side) fn title() -> String {
    sunrise_game_data::lang::get_or("sunrise.friends.title", TITLE)
}

#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    pub(in crate::game) fn friends_lan_closed(&mut self) {}

    pub(in crate::game) fn tick_friends(&mut self) {}

    /// Only reached by naming the screen (`sunrise-ctl`): back to the pause menu.
    pub(in crate::game::client_side) fn draw_friends_screen(&mut self, batch: &mut HudBatch) {
        self.draw_screen_phase(batch, sunrise_client::screen_draw::RenderPhase::Background);
        self.draw_screen_phase(batch, sunrise_client::screen_draw::RenderPhase::Foreground);
        self.set_screen(Screen::Paused);
    }

    pub(in crate::game) fn friends_screen_press_child(&mut self, _tag: u64) -> bool {
        false
    }

    pub(in crate::game::client_side) fn friends_screen_click(&mut self) -> bool {
        false
    }

    pub(in crate::game::client_side) fn friends_shown(&self) -> bool {
        false
    }

    /// Play with Friends' requests: refused, as this build has none.
    pub(in crate::game::client_side) fn friends_request(
        &mut self,
        _request: sunrise_sim::driver::FriendsRequest,
    ) -> Result<sunrise_sim::driver::Report> {
        Err(NO_FRIENDS.into())
    }
}

const NO_FRIENDS: &str = "this build has no Play with Friends (the `friends` feature)";
