//! The local control endpoint, for the built-in agent-control mod: a listener that takes one text
//! line at a time from local clients and sends one reply line back to each.
//!
//! On Linux and macOS the endpoint is a Unix domain socket. Where there is none (Windows), or when
//! the path ends in `.json`, it is a random localhost TCP port with a token, written to that path,
//! readable only by this user; a client's first line is then `auth TOKEN`. Only this user's own
//! programs can connect. The lines themselves are the mod's own protocol: this module carries
//! bytes and knows no command.
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
};

/// An open control endpoint. Dropping it closes the endpoint, stops its listener and removes the
/// endpoint file.
pub struct ControlListener(sunrise_control::Server);

impl ControlListener {
    /// Open the endpoint at `path` (see [`default_control_path`]). Its folder is made private to
    /// this user if missing, and an endpoint a crashed game left there is replaced. Fails when the
    /// path is refused by [`check_control_path`], its folder is not private, or it can't be
    /// listened on.
    pub fn open(path: &Path) -> io::Result<Self> {
        sunrise_control::Server::start(path).map(Self)
    }
    /// The next line a client sent, if one is waiting. Never blocks.
    pub fn try_recv(&self) -> Option<ControlRequest> {
        self.0.try_recv().map(|r| ControlRequest {
            line: r.line,
            reply: ControlReply(r.reply),
        })
    }
    /// How many clients are connected now.
    pub fn clients(&self) -> usize {
        self.0.clients()
    }
    /// Where the endpoint is.
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

/// One line from a client and the way to answer it.
pub struct ControlRequest {
    /// The line, without its line ending.
    pub line: String,
    /// Where its one reply goes. Each client sends its next line only after this reply.
    pub reply: ControlReply,
}

/// The reply channel of one [`ControlRequest`]. It may be kept and answered on a later frame.
#[derive(Clone)]
pub struct ControlReply(Sender<String>);

impl ControlReply {
    /// A reply nobody waits for, for a line the mod runs itself (a replayed recording): every
    /// [`send`](Self::send) is dropped and returns false, as for a client that has gone.
    pub fn detached() -> Self {
        Self(std::sync::mpsc::channel().0)
    }
    /// Send the reply line (without a line ending). False when the client has gone.
    pub fn send(&self, line: String) -> bool {
        self.0.send(line).is_ok()
    }
}

/// `$SUNRISE_CONTROL`, else `sunrise-control.sock` in the user's runtime directory
/// (`sunrise-control.json` in the temporary directory on Windows): where `sunrise-ctl` looks.
pub fn default_control_path() -> PathBuf {
    sunrise_control::default_path()
}

/// Whether `path` can name an endpoint: `Err` with the reason when it is a Unix socket path too
/// long for the platform. A `.json` (TCP) path always passes.
pub fn check_control_path(path: &Path) -> io::Result<()> {
    sunrise_control::check_path(path)
}

#[cfg(test)]
mod tests {
    use super::ControlReply;

    /// A detached reply drops what it is sent, and so do its clones.
    #[test]
    fn a_detached_reply_drops_every_send() {
        let reply = ControlReply::detached();
        assert!(!reply.send("{\"ok\":true}".into()));
        assert!(!reply.clone().send("later".into()));
    }
}
