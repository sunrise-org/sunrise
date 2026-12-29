//! The client half of 26.4's login options, shared by everything that logs in.
use super::Connection;
use crate::{Error, Result, packets::login, x25519::SessionCipherPair};

/// Compression and encryption a server has announced but not yet switched on
/// (`ClientHandshakePacketListenerImpl.applyConnectionOptions`).
#[derive(Default)]
pub struct ClientLoginOptions {
    threshold: i32,
    ciphers: Option<SessionCipherPair>,
}

impl ClientLoginOptions {
    /// `SetupCompression` only stages the threshold: the wire stays as it is until [`Self::apply`].
    pub fn stage_compression(&mut self, packet: &login::Compression) {
        self.threshold = packet.threshold;
    }

    /// The keys agreed in the key exchange, for the packet that turns encryption on.
    pub fn stage_encryption(&mut self, ciphers: SessionCipherPair) {
        self.ciphers = Some(ciphers);
    }

    /// Turn on `options` for what arrives, send `response` as the wire was, then turn them on for
    /// what is sent.
    pub fn apply(
        &mut self,
        connection: &mut Connection,
        options: i8,
        response: &login::Serverbound,
    ) -> Result<()> {
        let ciphers = if options & login::FLAG_ENCRYPTION != 0 {
            let ciphers = self.ciphers.take();
            Some(ciphers.ok_or_else(|| Error::new("Key not initialized"))?)
        } else {
            None
        };
        // Without a SetupCompression vanilla's field is still 0; a negative threshold compresses all.
        let threshold = (options & login::FLAG_COMPRESSION != 0)
            .then(|| usize::try_from(self.threshold).unwrap_or(0));
        if let Some(pair) = &ciphers {
            connection
                .enable_inbound_encryption(&pair.server_to_client_key, &pair.server_to_client_iv);
        }
        if let Some(threshold) = threshold {
            connection.reader.threshold = Some(threshold);
        }
        connection.send(&response.encode())?;
        if let Some(pair) = &ciphers {
            connection
                .enable_outbound_encryption(&pair.client_to_server_key, &pair.client_to_server_iv);
        }
        if let Some(threshold) = threshold {
            connection.writer.threshold = Some(threshold);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::Empty;
    use std::net::{TcpListener, TcpStream};

    fn pair() -> (Connection, Connection) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        for stream in [&client, &server] {
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
        }
        (
            Connection::from_stream(client).unwrap(),
            Connection::from_stream(server).unwrap(),
        )
    }

    fn ciphers() -> SessionCipherPair {
        SessionCipherPair {
            server_to_client_key: [1; 16],
            server_to_client_iv: [2; 16],
            client_to_server_key: [3; 16],
            client_to_server_iv: [4; 16],
        }
    }

    const ACK: login::Serverbound = login::Serverbound::LoginAcknowledged(Empty);

    /// The answer travels as the wire was before; both directions change right after it.
    #[test]
    fn the_response_is_plain_and_everything_after_it_uses_the_options() {
        for staged in [Some(64), Some(-5), None] {
            let (mut client, mut server) = pair();
            let mut options = ClientLoginOptions::default();
            if let Some(threshold) = staged {
                options.stage_compression(&login::Compression { threshold });
            }
            options.stage_encryption(ciphers());
            // Staging changes nothing: a packet still goes plain.
            client.send(&[9, 1]).unwrap();
            assert_eq!(server.recv().unwrap(), (9, vec![1]));
            options
                .apply(
                    &mut client,
                    login::FLAG_ENCRYPTION | login::FLAG_COMPRESSION,
                    &ACK,
                )
                .unwrap();
            client.send(&[7; 200]).unwrap();
            let (id, body) = server.recv().unwrap();
            assert_eq!(login::Serverbound::decode(id, &body).unwrap(), ACK);
            let keys = ciphers();
            server.enable_directional_encryption(
                &keys.server_to_client_key,
                &keys.server_to_client_iv,
                &keys.client_to_server_key,
                &keys.client_to_server_iv,
            );
            server.set_compression(staged.unwrap_or(0).max(0));
            assert_eq!(server.recv().unwrap(), (7, vec![7; 199]), "{staged:?}");
            server.send(&[5; 200]).unwrap();
            assert_eq!(client.recv().unwrap(), (5, vec![5; 199]), "{staged:?}");
        }
    }

    #[test]
    fn a_staged_threshold_waits_for_its_flag_and_encryption_needs_a_key() {
        let (mut client, mut server) = pair();
        let mut options = ClientLoginOptions::default();
        options.stage_compression(&login::Compression { threshold: 0 });
        options.apply(&mut client, 0, &ACK).unwrap();
        client.send(&[8; 300]).unwrap();
        server.recv().unwrap();
        assert_eq!(server.recv().unwrap(), (8, vec![8; 299]));
        assert!(
            options
                .apply(&mut client, login::FLAG_ENCRYPTION, &ACK)
                .is_err()
        );
    }
}
