//! Opening this client's own world to the local network (`IntegratedServer.publishServer`).
use crate::GameMode;

/// What `publish_world` opens the world with: vanilla `publishServer`'s game mode, command
/// access and port. `PublishSettings::default()` keeps the world's default game mode, gives
/// guests no commands and picks a free port.
// no wire: an argument of a client host call, never sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PublishSettings {
    /// The default game mode the world opens with (the screen's Default Game Mode); `None`
    /// keeps the world's current one.
    pub game_mode: Option<GameMode>,
    /// Whether players who join over the network may run commands (`publishServer`'s
    /// `allowCommands`, the screen's guest command access).
    pub cheats: bool,
    /// The port to listen on; `None` picks a free one, as `HttpUtil.getAvailablePort` does.
    pub port: Option<u16>,
}

/// Why `publish_world` did not open the world.
// no wire: returned locally by the client publish operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PublishError {
    /// This client has no world of its own open: it is on the title screen or joined to a
    /// remote server.
    NotIntegrated,
    /// The world is already open to the network. Vanilla has no unpublish: it stays open
    /// until the world closes.
    AlreadyPublished,
    /// The server could not listen on the port (`publishServer` returning false), for
    /// example because another program holds it.
    Failed,
    /// The world's server did not answer, as while it stops, or there is no game.
    Unavailable,
}

impl crate::NoBackend for PublishError {
    /// No game: nothing to publish.
    fn no_backend() -> Self {
        Self::Unavailable
    }
}
