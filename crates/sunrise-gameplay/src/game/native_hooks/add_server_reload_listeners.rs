/// The hook points. Each does nothing in Sunrise.
use sunrise_gameplay_common::game::native_hooks::add_server_reload_listeners::native_add_server_reload_listeners;

impl crate::game::ServerGame<'_> {
    /// Register server data reload listeners after packs are selected. The
    /// host gives registry access at registration, as
    /// `AddServerReloadListenersEvent.getRegistryAccess` does.
    pub(in crate::game) fn native_add_server_reload_listeners(
        &self, lp: &mut crate::game::server_side::ServerTurn,
        listeners: &mut mod_api::ServerListenerRegistry,
    ) {
        native_add_server_reload_listeners(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp }, |listen| listeners.register_listener(listen));
    }
}
