//! `screenshot PATH`: the next drawn frame as a PNG, answered once it is written.
//!
//! The capture is `ClientRenderClientHost::request_screenshot`; the reply waits for the
//! `screenshot_taken` hook with this mod's ticket, as the engine's command waited for its frame.
use crate::protocol::Handled;
use mod_api::control::ControlReply;
use mod_api::{ClientHost, ScreenshotError, ScreenshotPath, ScreenshotTicket};
use serde_json::json;
use std::sync::Mutex;

/// The `help` line of this command, as the engine listed it.
pub const HELP: &[&str] =
    &["screenshot PATH                write the next rendered frame as a PNG"];

/// The capture this mod asked for and the line waiting on it.
static PENDING: Mutex<Option<(ScreenshotTicket, ControlReply)>> = Mutex::new(None);

fn error_text(error: ScreenshotError) -> &'static str {
    match error {
        ScreenshotError::Busy => "a screenshot is already pending",
        ScreenshotError::Unavailable => "this game draws no frames (headless)",
        ScreenshotError::InvalidPath => "the path must be an absolute file path, not a link",
        _ => "the frame could not be captured",
    }
}

/// This command; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    if words[0] != "screenshot" {
        return Ok(Handled::No);
    }
    if words.len() < 2 {
        return Err("missing argument 1 for screenshot".into());
    }
    // The rest of the line: a path may hold spaces (`sunrise-ctl` sends it absolute).
    let path = ScreenshotPath::new(words[1..].join(" ")).map_err(|e| error_text(e).to_owned())?;
    let reply = crate::events::current_reply()?;
    let mut pending = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    if pending.is_some() {
        return Err(error_text(ScreenshotError::Busy).into());
    }
    let ticket = host
        .request_screenshot(path)
        .map_err(|e| error_text(e).to_owned())?;
    *pending = Some((ticket, reply));
    Ok(Handled::Deferred)
}

/// The `screenshot_taken` hook: answers the waiting line when the ticket is this mod's.
pub fn taken(ticket: ScreenshotTicket, result: Result<[u32; 2], ScreenshotError>) {
    let mut pending = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    if pending.as_ref().is_none_or(|(t, _)| *t != ticket) {
        return;
    }
    let Some((_, reply)) = pending.take() else {
        return;
    };
    let line = match result {
        Ok([width, height]) => json!({ "ok": true, "width": width, "height": height }),
        Err(e) => json!({ "error": error_text(e) }),
    };
    reply.send(line.to_string());
}
