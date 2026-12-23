pub use client::udp_socket::{MAX_UDP_DATAGRAM, MAX_UDP_POLL, MAX_UDP_SOCKETS_PER_MOD};

pub use client::udp_socket::{UdpDatagram, UdpRefusal, UdpSocketRef};
// hidden: the game holds the registry behind `open_udp_socket`; mods hold only their handle
#[doc(hidden)]
pub use client::udp_socket::UdpSocketRegistry;
