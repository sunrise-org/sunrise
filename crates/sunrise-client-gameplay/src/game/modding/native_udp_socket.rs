//! A client mod's UDP datagram socket, opened for the mod whose call this is
//! (`crash::current_native_mod`) after that mod's own manifest declaration and
//! the player's permission, and closed when the client leaves or the
//! connection ends (`connection_left` / `connection_ended`). Dropping the
//! handle closes it too.
use crate::game::ClientGame;
use mod_api::{UdpRefusal, UdpSocketRef, UdpSocketRegistry};

/// Closes every open UDP socket whose owner the player has denied.
pub(in crate::game) fn close_denied_udp_sockets(
    registry: &UdpSocketRegistry,
    mods: &sunrise_client::mod_list::ModList,
) {
    for (id, allowed) in &mods.udp_socket_permissions {
        if !*allowed {
            registry.close_owner(id);
        }
    }
}

/// Pending UDP permission notices that have not yet toasted this client session.
///
/// Each mod prompts once ever per client session. The notified set is not reset
/// when permission later changes.
pub(in crate::game) fn first_udp_permission_notices(
    pending: std::collections::BTreeSet<String>,
    notified: &mut std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    pending
        .into_iter()
        .filter(|id| notified.insert(id.clone()))
        .collect()
}

impl ClientGame<'_> {
    /// Opens a UDP socket on an ephemeral local port for
    /// [`mod_api::prelude::NetworkClientHost::open_udp_socket`].
    ///
    /// Checks, in order: Sunrise extras are on; this is a client; the caller is
    /// an identified native mod; that mod's own package declares
    /// `[native] udp_socket = true`; the player allowed that mod. Another mod's
    /// declaration never counts. An undecided permission queues a first-use
    /// notice for the Mods screen.
    pub(in crate::game) fn open_udp_socket(&self) -> Result<UdpSocketRef, UdpRefusal> {
        if !sunrise_client::options_ui::sunrise_extras() {
            return Err(UdpRefusal::Unavailable);
        }
        if !self.common.native_window() {
            return Err(UdpRefusal::OnServer);
        }
        let Some(owner) = mod_api::content::crash::current_native_mod() else {
            return Err(UdpRefusal::Unidentified);
        };
        let declared = self.common.mods.native.packages().iter().any(|package| {
            package.manifest.id == owner
                && package
                    .manifest
                    .native
                    .as_ref()
                    .is_some_and(|native| native.udp_socket)
        });
        if !declared {
            return Err(UdpRefusal::NotDeclared);
        }
        match self.client.settings.mods.udp_socket_permission(owner) {
            Some(true) => self.client.native_udp_sockets.open(Some(owner)),
            Some(false) => Err(UdpRefusal::NotAllowed),
            None => {
                self.client
                    .udp_socket_permission_notices
                    .lock()
                    .unwrap()
                    .insert(owner.to_owned());
                Err(UdpRefusal::NotAllowed)
            }
        }
    }

    /// Takes the mod ids whose first UDP open was refused because permission is still undecided.
    pub(in crate::game) fn take_udp_socket_permission_notices(
        &self,
    ) -> std::collections::BTreeSet<String> {
        std::mem::take(&mut *self.client.udp_socket_permission_notices.lock().unwrap())
    }

    /// Shows one system toast per mod, once per client session, whose first UDP
    /// open is still waiting on the player.
    pub(in crate::game) fn admit_udp_socket_permission_notices(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        let pending = self.take_udp_socket_permission_notices();
        let ids =
            first_udp_permission_notices(pending, &mut self.client.udp_socket_permission_notified);
        for id in ids {
            let name = self
                .client
                .settings
                .mods
                .info
                .get(&id)
                .map(|info| info.name.clone())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| id.clone());
            let undecided =
                sunrise_client::lang::get("sunrise.mods.udp_permission.state.undecided");
            let toast = sunrise_client::toasts::SystemToast::new(
                sunrise_client::text::Text::tr("sunrise.mods.udp_permission.title", &[&undecided]),
                Some(sunrise_client::text::Text::tr(
                    "sunrise.mods.udp_permission.notice",
                    &[&name],
                )),
            );
            self.add_system_toast(lp, None, toast);
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "sunrise-extras")]
    use super::close_denied_udp_sockets;
    use super::first_udp_permission_notices;
    #[cfg(feature = "sunrise-extras")]
    use sunrise_client::mod_list::ModList;

    #[test]
    fn each_mod_prompts_once_per_client_session() {
        let mut notified = std::collections::BTreeSet::new();
        let first = first_udp_permission_notices(
            ["chat".into(), "voice".into()].into_iter().collect(),
            &mut notified,
        );
        assert_eq!(first, ["chat".into(), "voice".into()].into_iter().collect());
        let retry =
            first_udp_permission_notices(["voice".into()].into_iter().collect(), &mut notified);
        assert!(retry.is_empty());
        let later =
            first_udp_permission_notices(["other".into()].into_iter().collect(), &mut notified);
        assert_eq!(later, ["other".into()].into_iter().collect());
    }

    /// Opening binds a real ephemeral port, so this is a daily network test.
    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn deny_closes_open_sockets_of_that_owner_only() {
        let registry = mod_api::UdpSocketRegistry::new();
        let denied = registry.open(Some("denied-mod")).unwrap();
        let allowed = registry.open(Some("allowed-mod")).unwrap();
        let mut mods = ModList::default();
        mods.set_udp_socket_permission("denied-mod", Some(false));
        mods.set_udp_socket_permission("allowed-mod", Some(true));
        close_denied_udp_sockets(&registry, &mods);
        assert!(!denied.is_open());
        assert!(denied.bound_addr().is_none());
        assert!(allowed.is_open());
        assert!(allowed.bound_addr().is_some());
    }
}
