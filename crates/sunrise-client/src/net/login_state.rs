//! `ClientHandshakePacketListenerImpl.State`: how far the login has come, and what may follow.
use super::{Event, Reason, ingress, status, tr};
use sunrise_protocol::text::Language;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoginState {
    Connecting,
    Authorizing,
    Encrypting,
    Joining,
}

impl LoginState {
    /// The status line of the connecting screen while in this state.
    fn message(self) -> &'static str {
        match self {
            Self::Connecting => "connect.connecting",
            Self::Authorizing => "connect.authorizing",
            Self::Encrypting => "connect.encrypting",
            Self::Joining => "connect.joining",
        }
    }
    /// The states this one may follow.
    fn prior_states(self) -> &'static [Self] {
        match self {
            Self::Connecting => &[],
            Self::Authorizing => &[Self::Connecting],
            Self::Encrypting => &[Self::Authorizing],
            Self::Joining => &[Self::Encrypting, Self::Connecting],
        }
    }
    /// `switchState`: a packet out of turn is an exception in its handler, which ends the login.
    pub(super) fn switch(
        &mut self,
        to: Self,
        lang: &Language,
        send: &ingress::Producer<Event>,
    ) -> Result<(), Reason> {
        let from_states = to.prior_states();
        if !from_states.contains(self) {
            let error = format!(
                "java.lang.IllegalStateException: Tried to switch to {} from {}, but expected one of {}",
                format!("{to:?}").to_uppercase(),
                format!("{self:?}").to_uppercase(),
                format!("{from_states:?}").to_uppercase(),
            );
            return Err(Reason::generic_exception(error, lang));
        }
        *self = to;
        status(send, &tr(lang, to.message()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{LocalInventory, Session, event_channel, tests::empty_item_data},
        *,
    };
    use std::{sync::Arc, time::Duration};
    use sunrise_protocol::{
        connection::{Connection, Pipe},
        packets::{Empty, configuration, login},
        x25519::{DEFAULT_SERVER_ID, X25519KeyPair},
    };

    fn language() -> Language {
        [("disconnect.genericReason".to_owned(), "%s".to_owned())]
            .into_iter()
            .collect()
    }

    #[test]
    fn only_vanillas_transitions_are_allowed() {
        use LoginState::{Authorizing, Connecting, Encrypting, Joining};
        let (send, _events) = event_channel();
        let allowed = [
            (Connecting, Authorizing),
            (Authorizing, Encrypting),
            (Encrypting, Joining),
            (Connecting, Joining),
        ];
        let states = [Connecting, Authorizing, Encrypting, Joining];
        for (from, to) in states.iter().flat_map(|&f| states.map(|t| (f, t))) {
            let mut state = from;
            let switched = state.switch(to, &language(), &send).is_ok();
            assert_eq!(
                switched,
                allowed.contains(&(from, to)),
                "{from:?} -> {to:?}"
            );
            assert_eq!(state, if switched { to } else { from });
        }
    }

    /// The login ends on the packet that is out of turn, or that the login protocol has no id for.
    #[test]
    fn a_login_packet_out_of_turn_ends_the_connection() {
        let hello = || {
            login::Clientbound::Hello(login::Hello {
                salt: 1,
                server_id: DEFAULT_SERVER_ID.to_owned(),
                public_key: X25519KeyPair::generate().unwrap().public_der().to_vec(),
                should_authenticate: false,
            })
            .encode()
        };
        let apply =
            |options| login::Clientbound::ApplyOptions(login::ApplyOptions { options }).encode();
        for (first, second, expected) in [
            (
                Some(hello()),
                hello(),
                "Tried to switch to AUTHORIZING from ENCRYPTING, but expected one of [CONNECTING]",
            ),
            (None, apply(login::FLAG_ENCRYPTION), "Key not initialized"),
            (None, vec![0x70, 0], "Received unknown packet id 112"),
        ] {
            let (root, data) = empty_item_data("login-state");
            let (client, server) = Pipe::pair();
            let session = Session::connect_local(
                client,
                "Tester",
                None,
                configuration::ClientInformation::new(8),
                Arc::new(language()),
                data,
                Arc::default(),
                LocalInventory::default(),
            );
            let mut server = Connection::local(server);
            let timeout = Duration::from_secs(20);
            server.reader.set_read_timeout(Some(timeout)).unwrap();
            server.recv().unwrap(); // intention
            server.recv().unwrap(); // profile
            if let Some(first) = first {
                server.send(&first).unwrap();
                let (id, body) = server.recv().unwrap();
                assert!(matches!(
                    login::Serverbound::decode(id, &body).unwrap(),
                    login::Serverbound::Key(_)
                ));
            }
            server.send(&second).unwrap();
            let reason = loop {
                let (event, _credit) = session
                    .events
                    .recv_timeout_owned(timeout)
                    .unwrap()
                    .into_parts();
                if let Event::Disconnected {
                    reason,
                    after_login,
                    ..
                } = event
                {
                    assert!(!after_login);
                    break reason;
                }
            };
            assert!(reason.contains(expected), "{reason}");
            let ack = login::Serverbound::OptionsApplied(Empty).encode();
            while let Ok((id, _)) = server.recv() {
                assert_ne!(id, i32::from(ack[0]), "nothing answers the refused packet");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
