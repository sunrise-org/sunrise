//! A client mod's UDP datagram socket, opened for the mod whose call this is
//! (`crash::current_native_mod`) and closed when the client leaves or the
//! connection ends (`connection_left` / `connection_ended`). Dropping the
//! handle, as mod unload does, closes it too.
use crate::game::ClientGame;
use mod_api::{UdpRefusal, UdpSocketRef};

impl ClientGame<'_> {
    /// Opens a UDP socket on an ephemeral local port for
    /// [`mod_api::prelude::NetworkClientHost::open_udp_socket`].
    ///
    /// Owner-scoped to the calling native mod: a call from no identified mod
    /// opens nothing. A per-mod `udp_socket` manifest declaration is the
    /// intended gate, but no declaration mechanism is reachable from the
    /// client host yet, so that check is left as an open question in the
    /// host method's doc rather than inventing a manifest format here.
    pub(in crate::game) fn open_udp_socket(&self) -> Result<UdpSocketRef, UdpRefusal> {
        if !self.common.native_window() {
            return Err(UdpRefusal::OnServer);
        }
        let owner = mod_api::content::crash::current_native_mod();
        self.client.native_udp_sockets.open(owner)
    }
}
