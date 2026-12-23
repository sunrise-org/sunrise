//! A client mod's UDP datagram socket handle: [`UdpSocketRef`] sends and receives datagrams on an
//! ephemeral local port bound when the socket opens.
//!
//! One datagram per send, no stream framing and no payload inspection: the mod owns its protocol.
//! A send larger than [`MAX_UDP_DATAGRAM`] is refused, [`poll`](UdpSocketRef::poll) returns at most
//! [`MAX_UDP_POLL`] datagrams per call, and one owner holds at most [`MAX_UDP_SOCKETS_PER_MOD`]
//! open sockets. Sockets are tracked weakly per owner by [`UdpSocketRegistry`], so a disconnect
//! can close every socket of every owner.
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{Arc, Mutex, Weak},
};

/// The largest datagram payload, in bytes, that [`UdpSocketRef::send_to`] accepts and
/// [`UdpSocketRef::poll`] returns.
pub const MAX_UDP_DATAGRAM: usize = 2048;
/// The most datagrams [`UdpSocketRef::poll`] returns from one call.
pub const MAX_UDP_POLL: usize = 64;
/// The most UDP sockets one owner may hold open at once through [`UdpSocketRegistry::open`].
pub const MAX_UDP_SOCKETS_PER_MOD: usize = 4;

/// One datagram received by [`UdpSocketRef::poll`], with the address it came from.
// no wire: received datagrams are read locally by the owning client mod
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UdpDatagram {
    /// The source address the datagram was received from.
    pub source: SocketAddr,
    /// The datagram payload, at most [`MAX_UDP_DATAGRAM`] bytes.
    pub payload: Vec<u8>,
}

/// Why a UDP socket request was refused. This is a local result, not a remote protocol error.
// no wire: UDP refusals report local host or socket conditions
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UdpRefusal {
    /// This is a server: it has no client UDP socket.
    OnServer,
    /// Called outside `ClientSetup` or later, or the host has no client network.
    Unavailable,
    /// The calling mod did not declare `udp_socket` in its own manifest. Another mod's
    /// declaration does not count. Reserved: no per-mod declaration mechanism is reachable
    /// from the client host yet, so opening is owner-scoped only and this is not returned.
    NotDeclared,
    /// The caller could not be identified as a loaded native mod.
    Unidentified,
    /// The owner already holds [`MAX_UDP_SOCKETS_PER_MOD`] open sockets.
    TooMany,
    /// Binding the ephemeral local port failed, or the socket could not be made nonblocking.
    BindFailed,
    /// The socket was closed, explicitly or by disconnect or mod unload.
    Closed,
    /// The payload is larger than [`MAX_UDP_DATAGRAM`].
    Oversized,
    /// The destination host did not resolve to an address.
    Unresolvable,
    /// The operating system refused the send.
    Io,
}

impl std::fmt::Display for UdpRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OnServer => "a server has no client UDP socket",
            Self::Unavailable => "UDP sockets are unavailable in this phase",
            Self::NotDeclared => "the mod did not declare the udp_socket capability",
            Self::Unidentified => "the caller is not an identified native mod",
            Self::TooMany => "the owner holds too many open UDP sockets",
            Self::BindFailed => "binding an ephemeral UDP port failed",
            Self::Closed => "the UDP socket is closed",
            Self::Oversized => "the datagram is larger than 2048 bytes",
            Self::Unresolvable => "the destination did not resolve to an address",
            Self::Io => "the operating system refused the UDP send",
        })
    }
}

impl std::error::Error for UdpRefusal {}

struct UdpSocketInner {
    socket: Mutex<Option<UdpSocket>>,
    bound: SocketAddr,
}

impl UdpSocketInner {
    fn close(&self) {
        let socket = self.socket.lock().unwrap().take();
        drop(socket);
    }
}

/// Tracks open UDP sockets weakly per owner, enforcing [`MAX_UDP_SOCKETS_PER_MOD`] and closing
/// every socket of an owner on disconnect.
///
/// An owner is the calling native mod's identity. A host that cannot identify the caller passes
/// `None` and gets [`UdpRefusal::Unidentified`]. Sockets are held by the owning mod's handle, so
/// dropping the handle, unloading the mod, or [`close_owner`](Self::close_owner) all release the
/// OS socket. Entries stay weak: the registry never keeps a socket alive.
// no wire: the registry is client-local bookkeeping behind the host
#[derive(Default)]
pub struct UdpSocketRegistry {
    sockets: Mutex<HashMap<String, Vec<Weak<UdpSocketInner>>>>,
}

impl UdpSocketRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds an ephemeral local UDP port for `owner` and returns a nonblocking handle.
    ///
    /// The caller's own manifest declaration is checked by the host before it reaches here; this
    /// registry enforces owner scoping and the per-owner cap. The socket resolves each send
    /// destination, so no address is fixed at open time.
    pub fn open(&self, owner: Option<&str>) -> Result<UdpSocketRef, UdpRefusal> {
        let Some(owner) = owner else {
            return Err(UdpRefusal::Unidentified);
        };
        let mut sockets = self.sockets.lock().unwrap();
        let live = sockets.entry(owner.to_owned()).or_default();
        live.retain(|weak| weak.strong_count() > 0);
        if live.len() >= MAX_UDP_SOCKETS_PER_MOD {
            return Err(UdpRefusal::TooMany);
        }
        let socket = UdpSocket::bind(("0.0.0.0", 0)).map_err(|_| UdpRefusal::BindFailed)?;
        socket
            .set_nonblocking(true)
            .map_err(|_| UdpRefusal::BindFailed)?;
        let bound = socket.local_addr().map_err(|_| UdpRefusal::BindFailed)?;
        let inner = Arc::new(UdpSocketInner {
            socket: Mutex::new(Some(socket)),
            bound,
        });
        live.push(Arc::downgrade(&inner));
        Ok(UdpSocketRef { inner })
    }

    /// Closes every open socket of `owner`, for example when its mod unloads.
    pub fn close_owner(&self, owner: &str) {
        let mut sockets = self.sockets.lock().unwrap();
        if let Some(live) = sockets.remove(owner) {
            for inner in live.into_iter().filter_map(|weak| weak.upgrade()) {
                inner.close();
            }
        }
    }

    /// Closes every open socket of every owner, for example on disconnect. No socket survives.
    pub fn close_all(&self) {
        let mut sockets = self.sockets.lock().unwrap();
        for inner in sockets
            .drain()
            .flat_map(|(_, live)| live)
            .filter_map(|weak| weak.upgrade())
        {
            inner.close();
        }
    }
}

/// An owning handle to one UDP socket on this client, bound to an ephemeral local port.
///
/// Send one datagram to a host and port with [`send_to`](Self::send_to), which resolves the host
/// on every send, and collect waiting datagrams with source addresses without blocking using
/// [`poll`](Self::poll). [`close`](Self::close) or dropping the handle releases the OS socket.
/// The mod owns its protocol: the client does not inspect payloads.
///
/// Destination policy is an open question for maintainers: this API allows arbitrary outbound
/// destinations once the mod declares `udp_socket`, rather than restricting sends to the current
/// server host.
// exhaustive: its field is private, so mods cannot build or destructure it
pub struct UdpSocketRef {
    inner: Arc<UdpSocketInner>,
}

impl UdpSocketRef {
    /// The local address the socket is bound to, or `None` after [`close`](Self::close).
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        let socket = self.inner.socket.lock().unwrap();
        socket.as_ref().map(|_| self.inner.bound)
    }

    /// Sends `payload` as one datagram to `host:port`, resolving `host` now.
    ///
    /// Refused with [`UdpRefusal::Oversized`] when `payload` is larger than [`MAX_UDP_DATAGRAM`],
    /// [`UdpRefusal::Unresolvable`] when `host` resolves to no address, and
    /// [`UdpRefusal::Closed`] after [`close`](Self::close).
    pub fn send_to(&self, host: &str, port: u16, payload: &[u8]) -> Result<(), UdpRefusal> {
        if payload.len() > MAX_UDP_DATAGRAM {
            return Err(UdpRefusal::Oversized);
        }
        let socket = self.inner.socket.lock().unwrap();
        let Some(socket) = socket.as_ref() else {
            return Err(UdpRefusal::Closed);
        };
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|_| UdpRefusal::Unresolvable)?
            .next()
            .ok_or(UdpRefusal::Unresolvable)?;
        socket
            .send_to(payload, addr)
            .map(|_| ())
            .map_err(|_| UdpRefusal::Io)
    }

    /// Returns up to [`MAX_UDP_POLL`] datagrams that are waiting, without blocking.
    ///
    /// An empty result means no datagram is ready, or the socket is closed. Each datagram carries
    /// its source address and at most [`MAX_UDP_DATAGRAM`] payload bytes; anything the OS queued
    /// beyond that stays queued for the next call.
    pub fn poll(&self) -> Vec<UdpDatagram> {
        let mut out = Vec::new();
        let socket = self.inner.socket.lock().unwrap();
        let Some(socket) = socket.as_ref() else {
            return out;
        };
        let mut buf = [0u8; MAX_UDP_DATAGRAM];
        while out.len() < MAX_UDP_POLL {
            match socket.recv_from(&mut buf) {
                Ok((len, source)) => out.push(UdpDatagram {
                    source,
                    payload: buf[..len].to_vec(),
                }),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        out
    }

    /// Whether the socket is still open; `false` after [`close`](Self::close), disconnect, or mod
    /// unload.
    pub fn is_open(&self) -> bool {
        self.inner.socket.lock().unwrap().is_some()
    }

    /// Closes the socket and releases the OS port. Idempotent, and also called on drop.
    pub fn close(&self) {
        self.inner.close();
    }
}

impl std::fmt::Debug for UdpSocketRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpSocketRef")
            .field("bound_addr", &self.bound_addr())
            .finish()
    }
}

impl Drop for UdpSocketRef {
    fn drop(&mut self) {
        self.inner.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recv_until(socket: &UdpSocketRef, want: usize) -> Vec<UdpDatagram> {
        let mut got = Vec::new();
        for _ in 0..200 {
            got = socket.poll();
            if got.len() >= want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        got
    }

    #[test]
    fn udp_refusal_display() {
        assert_eq!(
            UdpRefusal::OnServer.to_string(),
            "a server has no client UDP socket"
        );
        assert_eq!(
            UdpRefusal::NotDeclared.to_string(),
            "the mod did not declare the udp_socket capability"
        );
        assert_eq!(
            UdpRefusal::Unidentified.to_string(),
            "the caller is not an identified native mod"
        );
        assert_eq!(
            UdpRefusal::TooMany.to_string(),
            "the owner holds too many open UDP sockets"
        );
        assert_eq!(UdpRefusal::Closed.to_string(), "the UDP socket is closed");
        assert_eq!(
            UdpRefusal::Oversized.to_string(),
            "the datagram is larger than 2048 bytes"
        );
        assert_eq!(
            UdpRefusal::Unresolvable.to_string(),
            "the destination did not resolve to an address"
        );
        assert_eq!(
            UdpRefusal::Io.to_string(),
            "the operating system refused the UDP send"
        );
    }

    #[test]
    #[ignore = "daily"]
    fn loopback_sockets_exchange_datagrams_both_ways() {
        let registry = UdpSocketRegistry::new();
        let a = registry.open(Some("mod-a")).unwrap();
        let b = registry.open(Some("mod-b")).unwrap();
        let a_addr = a.bound_addr().unwrap();
        let b_addr = b.bound_addr().unwrap();
        assert_eq!(a_addr.ip(), std::net::Ipv4Addr::UNSPECIFIED);
        assert_ne!(a_addr.port(), 0);
        assert_ne!(a_addr.port(), b_addr.port());

        a.send_to("127.0.0.1", b_addr.port(), b"ping").unwrap();
        let got = recv_until(&b, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, b"ping");
        assert_eq!(got[0].source.port(), a_addr.port());
        assert!(got[0].source.ip().is_loopback());

        b.send_to("127.0.0.1", a_addr.port(), b"pong").unwrap();
        let got = recv_until(&a, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, b"pong");
        assert_eq!(got[0].source.port(), b_addr.port());
        assert!(got[0].source.ip().is_loopback());

        assert!(a.poll().is_empty());
    }

    #[test]
    #[ignore = "daily"]
    fn close_refuses_later_sends_and_clears_address() {
        let registry = UdpSocketRegistry::new();
        let socket = registry.open(Some("mod-a")).unwrap();
        assert!(socket.bound_addr().is_some());
        assert!(socket.is_open());

        socket.close();
        assert!(!socket.is_open());
        assert_eq!(socket.bound_addr(), None);
        assert_eq!(
            socket.send_to("127.0.0.1", 9, b"late"),
            Err(UdpRefusal::Closed)
        );
        assert!(socket.poll().is_empty());

        socket.close();
        assert!(!socket.is_open());
    }

    #[test]
    #[ignore = "daily"]
    fn oversized_and_unresolvable_sends_refuse() {
        let registry = UdpSocketRegistry::new();
        let socket = registry.open(Some("mod-a")).unwrap();
        let oversized = vec![0u8; MAX_UDP_DATAGRAM + 1];
        assert_eq!(
            socket.send_to("127.0.0.1", 9, &oversized),
            Err(UdpRefusal::Oversized)
        );
        assert_eq!(
            socket.send_to("", 9, b"nowhere"),
            Err(UdpRefusal::Unresolvable)
        );
        assert!(socket.is_open());
    }

    #[test]
    #[ignore = "daily"]
    fn per_mod_cap_refuses_fifth_socket() {
        let registry = UdpSocketRegistry::new();
        let mut held = Vec::new();
        for _ in 0..MAX_UDP_SOCKETS_PER_MOD {
            held.push(registry.open(Some("mod-a")).unwrap());
        }
        assert_eq!(registry.open(Some("mod-a")).unwrap_err(), UdpRefusal::TooMany);
        assert!(registry.open(Some("mod-b")).is_ok());

        held.pop();
        assert!(registry.open(Some("mod-a")).is_ok());
    }

    #[test]
    fn unidentified_caller_refused() {
        let registry = UdpSocketRegistry::new();
        assert_eq!(registry.open(None).unwrap_err(), UdpRefusal::Unidentified);
    }

    #[test]
    #[ignore = "daily"]
    fn close_all_and_close_owner_release_sockets() {
        let registry = UdpSocketRegistry::new();
        let a = registry.open(Some("mod-a")).unwrap();
        let b = registry.open(Some("mod-b")).unwrap();

        registry.close_owner("mod-a");
        assert!(!a.is_open());
        assert!(b.is_open());

        registry.close_all();
        assert!(!b.is_open());
    }
}
