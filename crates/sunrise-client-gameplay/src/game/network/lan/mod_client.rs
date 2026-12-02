use crate::game::ClientGame;
#[cfg(feature = "friends")]
use sunrise_game_data::{Result, text::Text};
#[cfg(feature = "friends")]
use sunrise_gameplay_common::game::lan_common::LanSettings;

impl ClientGame<'_> {
    // Friends opens and closes the world to LAN; the agent mod uses the typed LAN calls.
    #[cfg(feature = "friends")]
    pub(in crate::game) fn client_lan_open(&mut self, settings: LanSettings) -> Result<()> {
        let server = self
            .client
            .integrated
            .as_ref()
            .ok_or("no world of this game to open")?;
        let port = server
            .ask(|reply| {
                sunrise_gameplay_common::game::owner_link::OwnerRequest::Publish(settings, reply)
            })
            .ok_or(sunrise_gameplay_common::game::integrated_link::NO_ANSWER)??;
        self.client_system_message(Text::translate(
            "menu.multiplayerOptions.publish.started.lan",
            &[Text::literal(port.to_string())],
        ));
        Ok(())
    }

    #[cfg(feature = "friends")]
    pub(in crate::game) fn client_lan_close(&mut self, announce: bool) {
        let Some(server) = &self.client.integrated else {
            self.friends_lan_closed();
            return;
        };
        let closed = server
            .ask(sunrise_gameplay_common::game::owner_link::OwnerRequest::Unpublish)
            .unwrap_or(false);
        if closed {
            self.friends_lan_closed();
            if announce {
                self.client_system_message(Text::translate(
                    "menu.multiplayerOptions.publish.stopped",
                    &[],
                ));
            }
        }
    }

    pub(in crate::game) fn lan_port(&self) -> Option<u16> {
        self.client
            .integrated
            .as_ref()
            .and_then(|server| server.published())
    }
}
