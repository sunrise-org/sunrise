//! A client mod's UDP datagram socket handle: [`UdpSocketRef`] sends and receives datagrams on an
//! ephemeral local port bound when the socket opens.
//!
//! One datagram per send, no stream framing and no payload inspection: the mod owns its protocol.
//! A send larger than [`MAX_UDP_DATAGRAM`] is refused, [`poll`](UdpSocketRef::poll) returns at most
//! [`MAX_UDP_POLL`] datagrams per call, one owner holds at most [`MAX_UDP_SOCKETS_PER_MOD`] open
//! sockets, and the registry holds at most [`MAX_UDP_SOCKETS_TOTAL`] open sockets,
//! [`MAX_UDP_SENDS_PER_SECOND`] sends per second, and [`MAX_UDP_RESOLVE_THREADS`] hostname lookups
//! in flight. Sockets are tracked weakly per owner by [`UdpSocketRegistry`], so leaving can close
//! every socket of every owner.
//! A vanilla build without `sunrise-extras` compiles no socket implementation: open refuses
//! [`UdpRefusal::Unavailable`].
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(feature = "sunrise-extras")]
use std::{
    io,
    net::{IpAddr, Ipv6Addr, SocketAddrV4, SocketAddrV6, ToSocketAddrs, UdpSocket},
};

/// The largest datagram payload, in bytes, that [`UdpSocketRef::send_to`] accepts and [`UdpSocketRef::poll`] returns.
pub const MAX_UDP_DATAGRAM: usize = 2048;
/// The most datagrams [`UdpSocketRef::poll`] returns from one call.
pub const MAX_UDP_POLL: usize = 64;
/// The most UDP sockets one owner may hold open at once through [`UdpSocketRegistry::open`].
pub const MAX_UDP_SOCKETS_PER_MOD: usize = 4;
/// The most UDP sockets the registry may hold open at once, across every owner.
pub const MAX_UDP_SOCKETS_TOTAL: usize = 16;
/// The most datagrams the registry may send in one second, across every owner.
pub const MAX_UDP_SENDS_PER_SECOND: usize = 1024;
/// The most hostname lookups the registry may run at once, across every owner.
pub const MAX_UDP_RESOLVE_THREADS: usize = 16;

/// How long a failed hostname lookup stays cached before the next send starts another lookup.
#[cfg(feature = "sunrise-extras")]
const RESOLVE_FAILURE_TTL: Duration = Duration::from_secs(1);
/// Receive buffer sized for a full UDP datagram: Windows fails the receive when the buffer is smaller than the datagram, so poll reads into this and truncates to [`MAX_UDP_DATAGRAM`] in code.
#[cfg(feature = "sunrise-extras")]
const RECV_BUF: usize = 65536;

/// One datagram received by [`UdpSocketRef::poll`], with the address it came from.
// no wire: received datagrams are read locally by the owning client mod
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UdpDatagram {
    /// The source address the datagram was received from, with an IPv4-mapped IPv6 address reported as IPv4.
    pub source: SocketAddr,
    /// The datagram payload, at most [`MAX_UDP_DATAGRAM`] bytes.
    pub payload: Vec<u8>,
    /// Whether the OS delivered more than [`MAX_UDP_DATAGRAM`] bytes; the remainder was discarded.
    pub truncated: bool,
}

/// Why a UDP socket request was refused. This is a local result, not a remote protocol error.
// no wire: UDP refusals report local host or socket conditions
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UdpRefusal {
    /// This is a server: it has no client UDP socket.
    OnServer,
    /// UDP sockets are unavailable: no extras build, leaving, or no client network in this phase.
    Unavailable,
    /// The calling mod did not declare `udp_socket` in its own manifest; another mod's declaration does not count.
    NotDeclared,
    /// The player has not allowed this mod to open UDP sockets.
    NotAllowed,
    /// The caller could not be identified as a loaded native mod.
    Unidentified,
    /// The owner already holds [`MAX_UDP_SOCKETS_PER_MOD`] open sockets, or the registry holds [`MAX_UDP_SOCKETS_TOTAL`].
    TooMany,
    /// Binding the ephemeral local port failed, or the socket could not be made nonblocking.
    BindFailed,
    /// The socket was closed, explicitly or by leaving.
    Closed,
    /// The payload is larger than [`MAX_UDP_DATAGRAM`].
    Oversized,
    /// The destination host did not resolve to an address.
    Unresolvable,
    /// A hostname lookup is in flight; retry the send later.
    Resolving,
    /// The registry already sent [`MAX_UDP_SENDS_PER_SECOND`] datagrams in the current second, or already has [`MAX_UDP_RESOLVE_THREADS`] hostname lookups in flight.
    RateLimited,
    /// The operating system refused the send or the receive.
    Io,
}

impl std::fmt::Display for UdpRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OnServer => "a server has no client UDP socket",
            Self::Unavailable => "UDP sockets are unavailable in this phase",
            Self::NotDeclared => "the mod did not declare the udp_socket capability",
            Self::NotAllowed => "the player has not allowed this mod to use UDP sockets",
            Self::Unidentified => "the caller is not an identified native mod",
            Self::TooMany => "too many UDP sockets are open",
            Self::BindFailed => "binding an ephemeral UDP port failed",
            Self::Closed => "the UDP socket is closed",
            Self::Oversized => "the datagram is larger than 2048 bytes",
            Self::Unresolvable => "the destination did not resolve to an address",
            Self::Resolving => "the destination hostname is still resolving",
            Self::RateLimited => "the UDP send rate limit was reached",
            Self::Io => "the operating system refused the UDP operation",
        })
    }
}

impl std::error::Error for UdpRefusal {}

/// Aggregate send-rate window shared by every socket of one registry.
#[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
struct SendLimiter {
    window_start: Instant,
    count: usize,
}

impl SendLimiter {
    fn new() -> Self {
        Self {
            window_start: Instant::now(),
            count: 0,
        }
    }

    /// Takes one send slot, or returns [`UdpRefusal::RateLimited`] when the current second is full.
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    fn take(&mut self) -> Result<(), UdpRefusal> {
        let now = Instant::now();
        if now.duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.count = 0;
        }
        if self.count >= MAX_UDP_SENDS_PER_SECOND {
            return Err(UdpRefusal::RateLimited);
        }
        self.count += 1;
        Ok(())
    }
}

#[cfg(feature = "sunrise-extras")]
enum ResolveState {
    InFlight,
    Ready(Vec<SocketAddr>),
    Failed { until: Instant },
}

/// Releases one in-flight resolver slot when the lookup thread ends, including early returns.
#[cfg(feature = "sunrise-extras")]
struct ResolveSlot(Arc<AtomicUsize>);

#[cfg(feature = "sunrise-extras")]
impl Drop for ResolveSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(feature = "sunrise-extras")]
fn try_acquire_resolver(resolvers: &AtomicUsize) -> bool {
    loop {
        let current = resolvers.load(Ordering::SeqCst);
        if current >= MAX_UDP_RESOLVE_THREADS {
            return false;
        }
        if resolvers
            .compare_exchange_weak(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return true;
        }
    }
}

struct UdpSocketInner {
    #[cfg(feature = "sunrise-extras")]
    socket: Mutex<Option<UdpSocket>>,
    bound: SocketAddr,
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    ipv6: bool,
    open: AtomicBool,
    #[cfg(feature = "sunrise-extras")]
    resolved: Mutex<HashMap<(String, u16), ResolveState>>,
}

impl UdpSocketInner {
    fn close(&self) {
        self.open.store(false, Ordering::SeqCst);
        #[cfg(feature = "sunrise-extras")]
        {
            let socket = self.socket.lock().unwrap().take();
            drop(socket);
        }
    }

    fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }
}

/// Tracks open UDP sockets weakly per owner, enforcing per-owner and total caps, counting only open sockets, and closing every socket on leaving until [`finish_leaving`](Self::finish_leaving) or [`session_started`](Self::session_started).
// no wire: the registry is client-local bookkeeping behind the host
// exhaustive: its fields are private, the game holds it, and mods cannot build or destructure it
pub struct UdpSocketRegistry {
    sockets: Mutex<HashMap<String, Vec<Weak<UdpSocketInner>>>>,
    leaving: AtomicBool,
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    limiter: Arc<Mutex<SendLimiter>>,
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    resolvers: Arc<AtomicUsize>,
}

impl Default for UdpSocketRegistry {
    fn default() -> Self {
        Self {
            sockets: Mutex::new(HashMap::new()),
            leaving: AtomicBool::new(false),
            limiter: Arc::new(Mutex::new(SendLimiter::new())),
            resolvers: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl UdpSocketRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds an ephemeral local UDP port for `owner` and returns a nonblocking handle, refusing [`UdpRefusal::Unavailable`] while leaving or without `sunrise-extras`.
    pub fn open(&self, owner: Option<&str>) -> Result<UdpSocketRef, UdpRefusal> {
        let Some(owner) = owner else {
            return Err(UdpRefusal::Unidentified);
        };
        if self.leaving.load(Ordering::SeqCst) {
            return Err(UdpRefusal::Unavailable);
        }
        #[cfg(not(feature = "sunrise-extras"))]
        {
            let _ = owner;
            Err(UdpRefusal::Unavailable)
        }
        #[cfg(feature = "sunrise-extras")]
        {
            let mut sockets = self.sockets.lock().unwrap();
            if self.leaving.load(Ordering::SeqCst) {
                return Err(UdpRefusal::Unavailable);
            }
            let mut total_open = 0usize;
            for live in sockets.values_mut() {
                live.retain(|weak| weak.upgrade().is_some_and(|inner| inner.is_open()));
                total_open += live.len();
            }
            let live = sockets.entry(owner.to_owned()).or_default();
            live.retain(|weak| weak.upgrade().is_some_and(|inner| inner.is_open()));
            if live.len() >= MAX_UDP_SOCKETS_PER_MOD || total_open >= MAX_UDP_SOCKETS_TOTAL {
                return Err(UdpRefusal::TooMany);
            }
            let (socket, ipv6) = bind_ephemeral()?;
            socket
                .set_nonblocking(true)
                .map_err(|_| UdpRefusal::BindFailed)?;
            let bound = socket.local_addr().map_err(|_| UdpRefusal::BindFailed)?;
            let inner = Arc::new(UdpSocketInner {
                socket: Mutex::new(Some(socket)),
                bound,
                ipv6,
                open: AtomicBool::new(true),
                resolved: Mutex::new(HashMap::new()),
            });
            live.push(Arc::downgrade(&inner));
            Ok(UdpSocketRef {
                inner,
                limiter: Arc::clone(&self.limiter),
                resolvers: Arc::clone(&self.resolvers),
            })
        }
    }

    /// Closes every open socket of `owner`.
    pub fn close_owner(&self, owner: &str) {
        let mut sockets = self.sockets.lock().unwrap();
        if let Some(live) = sockets.remove(owner) {
            for inner in live.into_iter().filter_map(|weak| weak.upgrade()) {
                inner.close();
            }
        }
    }

    /// Closes every open socket of every owner. No socket survives.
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

    /// Closes every socket and refuses [`open`](Self::open) until leaving finishes.
    pub fn begin_leaving(&self) {
        self.leaving.store(true, Ordering::SeqCst);
        self.close_all();
    }

    /// Clears the leaving gate so a later title screen or world can open sockets.
    pub fn finish_leaving(&self) {
        self.leaving.store(false, Ordering::SeqCst);
    }

    /// Clears the leaving gate when a new connection starts, including a transfer.
    pub fn session_started(&self) {
        self.finish_leaving();
    }
}

/// An owning handle to one UDP socket on this client, bound to an ephemeral local port; destinations are arbitrary and a hostname's first send returns [`UdpRefusal::Resolving`].
// exhaustive: its field is private, so mods cannot build or destructure it
pub struct UdpSocketRef {
    inner: Arc<UdpSocketInner>,
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    limiter: Arc<Mutex<SendLimiter>>,
    #[cfg_attr(not(feature = "sunrise-extras"), allow(dead_code))]
    resolvers: Arc<AtomicUsize>,
}

impl UdpSocketRef {
    /// The local address the socket is bound to, or `None` after [`close`](Self::close).
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.inner.is_open().then_some(self.inner.bound)
    }

    /// Sends `payload` as one datagram to `host:port`: IP literals send immediately; a hostname's first send starts a background lookup and returns [`UdpRefusal::Resolving`]; a failed lookup is cached for one second then [`UdpRefusal::Unresolvable`]; a new lookup is refused with [`UdpRefusal::RateLimited`] when the registry already has [`MAX_UDP_RESOLVE_THREADS`] lookups in flight; addresses are tried in resolver order, skipping unreachable families and falling through on send error.
    pub fn send_to(&self, host: &str, port: u16, payload: &[u8]) -> Result<(), UdpRefusal> {
        if payload.len() > MAX_UDP_DATAGRAM {
            return Err(UdpRefusal::Oversized);
        }
        if !self.inner.is_open() {
            return Err(UdpRefusal::Closed);
        }
        #[cfg(not(feature = "sunrise-extras"))]
        {
            let _ = (host, port, payload);
            Err(UdpRefusal::Unavailable)
        }
        #[cfg(feature = "sunrise-extras")]
        {
            let addrs = resolve_destination(&self.inner, &self.resolvers, host, port)?;
            self.limiter.lock().unwrap().take()?;
            send_candidates(&self.inner, payload, &addrs)
        }
    }

    /// Returns up to [`MAX_UDP_POLL`] waiting datagrams without blocking, after at most [`MAX_UDP_POLL`] receive attempts so ICMP resets cannot spin: `WouldBlock` is `Ok` of those collected so far, a connection reset is skipped and receiving continues, a closed socket is [`UdpRefusal::Closed`], any other OS error is [`UdpRefusal::Io`], the source address is canonicalized so an IPv4-mapped IPv6 address is reported as IPv4, and an oversized datagram is truncated to [`MAX_UDP_DATAGRAM`] with [`UdpDatagram::truncated`] set.
    pub fn poll(&self) -> Result<Vec<UdpDatagram>, UdpRefusal> {
        if !self.inner.is_open() {
            return Err(UdpRefusal::Closed);
        }
        #[cfg(not(feature = "sunrise-extras"))]
        {
            Ok(Vec::new())
        }
        #[cfg(feature = "sunrise-extras")]
        {
            let mut out = Vec::new();
            let socket = self.inner.socket.lock().unwrap();
            let Some(socket) = socket.as_ref() else {
                return Err(UdpRefusal::Closed);
            };
            let mut buf = vec![0u8; RECV_BUF];
            let mut attempts = 0usize;
            while out.len() < MAX_UDP_POLL && attempts < MAX_UDP_POLL {
                attempts += 1;
                match socket.recv_from(&mut buf) {
                    Ok((len, source)) => {
                        let truncated = len > MAX_UDP_DATAGRAM;
                        let take = len.min(MAX_UDP_DATAGRAM);
                        out.push(UdpDatagram {
                            source: SocketAddr::new(source.ip().to_canonical(), source.port()),
                            payload: buf[..take].to_vec(),
                            truncated,
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                    Err(_) => {
                        if out.is_empty() {
                            return Err(UdpRefusal::Io);
                        }
                        break;
                    }
                }
            }
            Ok(out)
        }
    }

    /// Whether the socket is still open; `false` after [`close`](Self::close) or leaving.
    pub fn is_open(&self) -> bool {
        self.inner.is_open()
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

#[cfg(feature = "sunrise-extras")]
fn bind_ephemeral() -> Result<(UdpSocket, bool), UdpRefusal> {
    match bind_dual_stack() {
        Ok(socket) => Ok((socket, true)),
        Err(error) => {
            log::warn!("dual-stack UDP bind failed, falling back to IPv4: {error}");
            let socket = UdpSocket::bind("0.0.0.0:0").map_err(|_| UdpRefusal::BindFailed)?;
            Ok((socket, false))
        }
    }
}

#[cfg(feature = "sunrise-extras")]
fn bind_dual_stack() -> io::Result<UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV6,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    socket.set_only_v6(false)?;
    let addr = SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0));
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

#[cfg(feature = "sunrise-extras")]
fn resolve_destination(
    inner: &Arc<UdpSocketInner>,
    resolvers: &Arc<AtomicUsize>,
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, UdpRefusal> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let key = (host.to_owned(), port);
    {
        let mut cache = inner.resolved.lock().unwrap();
        match cache.get(&key) {
            Some(ResolveState::Ready(addrs)) => return Ok(addrs.clone()),
            Some(ResolveState::InFlight) => return Err(UdpRefusal::Resolving),
            Some(ResolveState::Failed { until }) if Instant::now() < *until => {
                return Err(UdpRefusal::Unresolvable);
            }
            Some(ResolveState::Failed { .. }) | None => {
                if !try_acquire_resolver(resolvers) {
                    return Err(UdpRefusal::RateLimited);
                }
                cache.insert(key.clone(), ResolveState::InFlight);
            }
        }
    }
    let weak = Arc::downgrade(inner);
    let host_owned = host.to_owned();
    let rollback_key = key.clone();
    let slot = ResolveSlot(Arc::clone(resolvers));
    match std::thread::Builder::new().spawn(move || {
        let _slot = slot;
        let result = (host_owned.as_str(), port)
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<_>>());
        let Some(inner) = weak.upgrade() else {
            return;
        };
        if !inner.is_open() {
            return;
        }
        let mut cache = inner.resolved.lock().unwrap();
        match result {
            Ok(addrs) if !addrs.is_empty() => {
                cache.insert(key, ResolveState::Ready(addrs));
            }
            _ => {
                cache.insert(
                    key,
                    ResolveState::Failed {
                        until: Instant::now() + RESOLVE_FAILURE_TTL,
                    },
                );
            }
        }
    }) {
        Ok(_) => Err(UdpRefusal::Resolving),
        Err(_) => {
            // The failed spawn drops the closure, so [`ResolveSlot`] already released the counter.
            let mut cache = inner.resolved.lock().unwrap();
            if matches!(cache.get(&rollback_key), Some(ResolveState::InFlight)) {
                cache.remove(&rollback_key);
            }
            Err(UdpRefusal::RateLimited)
        }
    }
}

#[cfg(feature = "sunrise-extras")]
fn send_candidates(
    inner: &UdpSocketInner,
    payload: &[u8],
    addrs: &[SocketAddr],
) -> Result<(), UdpRefusal> {
    let socket = inner.socket.lock().unwrap();
    let Some(socket) = socket.as_ref() else {
        return Err(UdpRefusal::Closed);
    };
    let mut last = UdpRefusal::Unresolvable;
    for addr in addrs {
        let Some(dest) = reachable_addr(inner.ipv6, *addr) else {
            continue;
        };
        match socket.send_to(payload, dest) {
            Ok(_) => return Ok(()),
            Err(_) => last = UdpRefusal::Io,
        }
    }
    Err(last)
}

#[cfg(feature = "sunrise-extras")]
fn reachable_addr(ipv6: bool, addr: SocketAddr) -> Option<SocketAddr> {
    match (ipv6, addr) {
        (true, SocketAddr::V4(v4)) => Some(SocketAddr::V6(SocketAddrV6::new(
            v4.ip().to_ipv6_mapped(),
            v4.port(),
            0,
            0,
        ))),
        (true, v6) => Some(v6),
        (false, SocketAddr::V4(_)) => Some(addr),
        (false, SocketAddr::V6(v6)) => v6
            .ip()
            .to_ipv4_mapped()
            .map(|ip| SocketAddr::V4(SocketAddrV4::new(ip, v6.port()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "sunrise-extras")]
    fn loopback_ip(ip: std::net::IpAddr) -> bool {
        match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        }
    }

    #[cfg(feature = "sunrise-extras")]
    fn recv_until(socket: &UdpSocketRef, want: usize) -> Vec<UdpDatagram> {
        let mut got = Vec::new();
        for _ in 0..200 {
            got = socket.poll().unwrap_or_default();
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
            UdpRefusal::NotAllowed.to_string(),
            "the player has not allowed this mod to use UDP sockets"
        );
        assert_eq!(
            UdpRefusal::Unidentified.to_string(),
            "the caller is not an identified native mod"
        );
        assert_eq!(
            UdpRefusal::TooMany.to_string(),
            "too many UDP sockets are open"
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
            UdpRefusal::Resolving.to_string(),
            "the destination hostname is still resolving"
        );
        assert_eq!(
            UdpRefusal::RateLimited.to_string(),
            "the UDP send rate limit was reached"
        );
        assert_eq!(
            UdpRefusal::Io.to_string(),
            "the operating system refused the UDP operation"
        );
    }

    #[test]
    fn unidentified_caller_refused() {
        let registry = UdpSocketRegistry::new();
        assert_eq!(registry.open(None).unwrap_err(), UdpRefusal::Unidentified);
    }

    #[test]
    fn leaving_refuses_open_until_finished() {
        let registry = UdpSocketRegistry::new();
        registry.begin_leaving();
        assert_eq!(
            registry.open(Some("mod-a")).unwrap_err(),
            UdpRefusal::Unavailable
        );
        registry.finish_leaving();
        #[cfg(not(feature = "sunrise-extras"))]
        assert_eq!(
            registry.open(Some("mod-a")).unwrap_err(),
            UdpRefusal::Unavailable
        );
    }

    #[test]
    fn send_limiter_refuses_after_the_per_second_cap() {
        let mut limiter = SendLimiter::new();
        for _ in 0..MAX_UDP_SENDS_PER_SECOND {
            limiter.take().unwrap();
        }
        assert_eq!(limiter.take().unwrap_err(), UdpRefusal::RateLimited);
        limiter.window_start = Instant::now() - Duration::from_secs(1);
        limiter.take().unwrap();
    }

    #[cfg(not(feature = "sunrise-extras"))]
    #[test]
    fn vanilla_build_refuses_open() {
        let registry = UdpSocketRegistry::new();
        assert_eq!(
            registry.open(Some("mod-a")).unwrap_err(),
            UdpRefusal::Unavailable
        );
    }

    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn loopback_sockets_exchange_datagrams_both_ways() {
        let registry = UdpSocketRegistry::new();
        let a = registry.open(Some("mod-a")).unwrap();
        let b = registry.open(Some("mod-b")).unwrap();
        let a_addr = a.bound_addr().unwrap();
        let b_addr = b.bound_addr().unwrap();
        assert!(a_addr.ip().is_unspecified());
        assert_ne!(a_addr.port(), 0);
        assert_ne!(a_addr.port(), b_addr.port());

        a.send_to("127.0.0.1", b_addr.port(), b"ping").unwrap();
        let got = recv_until(&b, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, b"ping");
        assert!(!got[0].truncated);
        assert_eq!(got[0].source.port(), a_addr.port());
        assert!(loopback_ip(got[0].source.ip()));

        b.send_to("127.0.0.1", a_addr.port(), b"pong").unwrap();
        let got = recv_until(&a, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, b"pong");
        assert_eq!(got[0].source.port(), b_addr.port());
        assert!(loopback_ip(got[0].source.ip()));

        assert!(a.poll().unwrap().is_empty());
    }

    #[cfg(feature = "sunrise-extras")]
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
        assert_eq!(socket.poll().unwrap_err(), UdpRefusal::Closed);

        socket.close();
        assert!(!socket.is_open());
    }

    #[cfg(feature = "sunrise-extras")]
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
            Err(UdpRefusal::Resolving)
        );
        let mut saw_unresolvable = false;
        for _ in 0..200 {
            match socket.send_to("", 9, b"nowhere") {
                Err(UdpRefusal::Resolving) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(UdpRefusal::Unresolvable) => {
                    saw_unresolvable = true;
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(saw_unresolvable);
        assert!(socket.is_open());
    }

    #[cfg(feature = "sunrise-extras")]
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

    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn closed_handle_does_not_count_toward_caps() {
        let registry = UdpSocketRegistry::new();
        let mut held = Vec::new();
        for _ in 0..MAX_UDP_SOCKETS_PER_MOD {
            held.push(registry.open(Some("mod-a")).unwrap());
        }
        held[0].close();
        assert!(registry.open(Some("mod-a")).is_ok());
        assert_eq!(held.len(), MAX_UDP_SOCKETS_PER_MOD);
    }

    #[cfg(feature = "sunrise-extras")]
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

    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn hostname_send_returns_resolving_then_sends() {
        let registry = UdpSocketRegistry::new();
        let a = registry.open(Some("mod-a")).unwrap();
        let b = registry.open(Some("mod-b")).unwrap();
        let b_addr = b.bound_addr().unwrap();
        assert_eq!(
            a.send_to("localhost", b_addr.port(), b"ping"),
            Err(UdpRefusal::Resolving)
        );
        let mut sent = false;
        for _ in 0..500 {
            match a.send_to("localhost", b_addr.port(), b"ping") {
                Ok(()) => {
                    sent = true;
                    break;
                }
                Err(UdpRefusal::Resolving) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(sent);
        let got = recv_until(&b, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, b"ping");
    }

    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn oversized_receive_truncates_payload() {
        let registry = UdpSocketRegistry::new();
        let a = registry.open(Some("mod-a")).unwrap();
        let b = registry.open(Some("mod-b")).unwrap();
        let b_addr = b.bound_addr().unwrap();
        let payload = vec![7u8; MAX_UDP_DATAGRAM];
        a.send_to("127.0.0.1", b_addr.port(), &payload).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let big = vec![9u8; MAX_UDP_DATAGRAM + 16];
        sender.send_to(&big, b_addr).unwrap();
        let mut got = Vec::new();
        for _ in 0..200 {
            got = b.poll().unwrap();
            if got.iter().any(|d| d.truncated) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let truncated = got.iter().find(|d| d.truncated).expect("truncated datagram");
        assert_eq!(truncated.payload.len(), MAX_UDP_DATAGRAM);
        assert!(truncated.payload.iter().all(|b| *b == 9));
    }

    #[cfg(feature = "sunrise-extras")]
    #[test]
    #[ignore = "daily"]
    fn leaving_then_finish_allows_open() {
        let registry = UdpSocketRegistry::new();
        let socket = registry.open(Some("mod-a")).unwrap();
        registry.begin_leaving();
        assert!(!socket.is_open());
        assert_eq!(
            registry.open(Some("mod-a")).unwrap_err(),
            UdpRefusal::Unavailable
        );
        registry.session_started();
        assert!(registry.open(Some("mod-a")).is_ok());
    }

    #[cfg(feature = "sunrise-extras")]
    #[test]
    fn resolver_cap_refuses_new_lookup_without_spawning() {
        let registry = UdpSocketRegistry::new();
        registry
            .resolvers
            .store(MAX_UDP_RESOLVE_THREADS, Ordering::SeqCst);
        let inner = Arc::new(UdpSocketInner {
            socket: Mutex::new(None),
            bound: "127.0.0.1:0".parse().unwrap(),
            ipv6: false,
            open: AtomicBool::new(true),
            resolved: Mutex::new(HashMap::new()),
        });
        inner.resolved.lock().unwrap().insert(
            ("cached.invalid".to_owned(), 9),
            ResolveState::Ready(vec!["127.0.0.1:9".parse().unwrap()]),
        );
        inner
            .resolved
            .lock()
            .unwrap()
            .insert(("pending.invalid".to_owned(), 9), ResolveState::InFlight);
        inner.resolved.lock().unwrap().insert(
            ("failed.invalid".to_owned(), 9),
            ResolveState::Failed {
                until: Instant::now() + RESOLVE_FAILURE_TTL,
            },
        );
        assert_eq!(
            resolve_destination(&inner, &registry.resolvers, "cached.invalid", 9).unwrap(),
            vec!["127.0.0.1:9".parse().unwrap()]
        );
        assert_eq!(
            resolve_destination(&inner, &registry.resolvers, "pending.invalid", 9).unwrap_err(),
            UdpRefusal::Resolving
        );
        assert_eq!(
            resolve_destination(&inner, &registry.resolvers, "failed.invalid", 9).unwrap_err(),
            UdpRefusal::Unresolvable
        );
        assert_eq!(
            resolve_destination(&inner, &registry.resolvers, "example.invalid", 9).unwrap_err(),
            UdpRefusal::RateLimited
        );
        assert!(
            !inner
                .resolved
                .lock()
                .unwrap()
                .contains_key(&("example.invalid".to_owned(), 9))
        );
        assert_eq!(
            registry.resolvers.load(Ordering::SeqCst),
            MAX_UDP_RESOLVE_THREADS
        );
    }
}
