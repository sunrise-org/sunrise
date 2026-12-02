//! PNG encoding follows the owning-thread screenshot hook, never the frame thread.
use crate::game::ClientGame;
use mod_api::{ScreenshotError, ScreenshotTicket};
use std::path::PathBuf;
use sunrise_client::gfx::{PendingScreenshot, ScreenshotSave};
use sunrise_game_data::text::Text;

pub struct ScreenshotWrite {
    save: ScreenshotSave,
    message: Option<Text>,
    chat: bool,
    /// A mod's `request_screenshot`: `screenshot_taken` reports the write.
    ticket: Option<ScreenshotTicket>,
}

impl ScreenshotWrite {
    pub(in crate::game) fn start(
        pending: PendingScreenshot,
        destination: Option<(PathBuf, String)>,
        message: Option<Text>,
        chat: bool,
        ticket: Option<ScreenshotTicket>,
    ) -> Self {
        Self {
            save: pending.save_background(destination),
            message,
            chat,
            ticket,
        }
    }
}

/// Who waits for the one capture the engine takes outside F2 and the world icon.
pub(crate) enum ScreenshotWaiter {
    /// A mod's request, queued for the next frame: `root` is the folder and `name` the file
    /// name, as the `screenshot` hook's destination checks take them.
    Queued {
        ticket: ScreenshotTicket,
        root: PathBuf,
        name: String,
    },
    /// The mod's frame is read back and its PNG is being written.
    Writing,
    /// `screenshot_taken` is running.
    Reporting,
}

#[cfg(feature = "client")]
impl ClientGame<'_> {
    /// `ClientRenderClientHost::request_screenshot` (`Screenshot.grab`): the next frame, read
    /// back at its end as the control capture is, then written on a worker.
    pub fn request_screenshot(
        &mut self,
        path: mod_api::ScreenshotPath,
    ) -> Result<ScreenshotTicket, ScreenshotError> {
        match self.client.pending_screenshot.0 {
            Some(ScreenshotWaiter::Reporting) => return Err(ScreenshotError::Unavailable),
            Some(_) => return Err(ScreenshotError::Busy),
            None => {}
        }
        let Some(renderer) = self.client.renderer.0.as_mut() else {
            return Err(ScreenshotError::Unavailable);
        };
        if renderer.screenshot.is_some() || self.client.screenshot_sequence.0.is_some() {
            return Err(ScreenshotError::Busy);
        }
        let path = path.as_path();
        let (Some(root), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Err(ScreenshotError::InvalidPath);
        };
        let destination = sunrise_client::gfx::screenshot_destination(root, name)
            .map_err(|_| ScreenshotError::InvalidPath)?;
        self.client.chat_ui.screenshot_tickets += 1;
        let ticket =
            mod_api::__private::built::screenshot_ticket(self.client.chat_ui.screenshot_tickets);
        renderer.screenshot = Some(sunrise_client::gfx::ScreenshotRequest {
            path: destination,
            size: None,
            scaled: false,
            background: false,
        });
        self.client.pending_screenshot.0 = Some(ScreenshotWaiter::Queued {
            ticket,
            root: root.to_owned(),
            name: name.to_owned(),
        });
        Ok(ticket)
    }

    /// The mod's queued frame, when `pending` is it: its write starts on a worker, through the
    /// `screenshot` hook's destination checks. Any other frame is handed back.
    pub(in crate::game) fn start_requested_screenshot(
        &mut self,
        pending: PendingScreenshot,
    ) -> Option<PendingScreenshot> {
        match self.client.pending_screenshot.0.take() {
            Some(ScreenshotWaiter::Queued { ticket, root, name })
                if pending.path == root.join(&name) =>
            {
                self.client.pending_screenshot.0 = Some(ScreenshotWaiter::Writing);
                self.client
                    .chat_ui
                    .screenshot_writes
                    .push(ScreenshotWrite::start(
                        pending,
                        Some((root, name)),
                        None,
                        false,
                        Some(ticket),
                    ));
                None
            }
            other => {
                self.client.pending_screenshot.0 = other;
                Some(pending)
            }
        }
    }

    /// A frame's finished capture `result` (a control capture's, or a failed readback) for
    /// whoever waits on the frame: the control reply, or a queued mod request whose frame was
    /// taken. True when it had a waiter.
    pub(in crate::game) fn finish_waiting_screenshot(
        &mut self,
        result: &Result<[u32; 2], String>,
    ) -> bool {
        // A mod's frame is the one taken this frame: nothing else is queued beside it.
        let taken = self
            .client
            .renderer
            .0
            .as_ref()
            .is_some_and(|renderer| renderer.screenshot.is_none());
        match self.client.pending_screenshot.0.take() {
            Some(ScreenshotWaiter::Queued { ticket, .. }) if taken && result.is_err() => {
                if let Err(error) = result {
                    log::warn!("Couldn't take screenshot: {error}");
                }
                self.report_screenshot(ticket, Err(ScreenshotError::Failed));
                true
            }
            other => {
                self.client.pending_screenshot.0 = other;
                false
            }
        }
    }

    /// `screenshot_taken`, with the next request refused until it returns.
    pub(in crate::game) fn report_screenshot(
        &mut self,
        ticket: ScreenshotTicket,
        result: Result<[u32; 2], ScreenshotError>,
    ) {
        self.client.pending_screenshot.0 = Some(ScreenshotWaiter::Reporting);
        self.native_screenshot_taken(ticket, result);
        self.client.pending_screenshot.0 = None;
    }

    /// After a frame is drawn: finished writes report, and the frame's capture goes to F2's
    /// hook, its waiter or the world icon.
    pub(in crate::game) fn finish_frame_screenshots(&mut self) {
        self.poll_screenshot_writes();
        let mut consumed = !self.client.chat_ui.screenshot_messages.is_empty();
        let finished = self
            .client
            .renderer
            .0
            .as_mut()
            .and_then(|r| r.screenshot_result.take())
            .and_then(|result| match result {
                Ok(pending) => self.save_screenshot(pending),
                Err(error) => {
                    let result = Err(error);
                    self.finish_screenshot(&result, None);
                    Some(result)
                }
            });
        if let Some(result) = &finished
            && self.finish_waiting_screenshot(result)
        {
            consumed = true;
        }
        // A result nobody asked for was the world icon's
        // (`tick_world_icon`): a failure tries again a second
        // later, as `tryTakeScreenshotIfNeeded` does.
        if !consumed && let Some(Err(error)) = finished {
            log::warn!("Sunrise: couldn't save the world icon: {error}");
        }
        self.drop_lost_screenshot();
    }

    /// A waiter whose frame no renderer holds any more: the request was taken by a frame that
    /// ended without a result (the device was lost during it), or went with a renderer that was
    /// replaced or dropped. Its readback is synchronous, so a frame that took it has already
    /// answered above. The waiter hears a failure and the slot is free again.
    fn drop_lost_screenshot(&mut self) {
        let queued = self
            .client
            .renderer
            .0
            .as_ref()
            .is_some_and(|renderer| renderer.screenshot.is_some());
        if queued {
            return;
        }
        match self.client.pending_screenshot.0.take() {
            Some(ScreenshotWaiter::Queued { ticket, .. }) => {
                log::warn!("Couldn't take screenshot: the frame was lost before it was read back");
                self.report_screenshot(ticket, Err(ScreenshotError::Failed));
            }
            other => self.client.pending_screenshot.0 = other,
        }
    }

    fn poll_screenshot_writes(&mut self) {
        let mut index = 0;
        while index < self.client.chat_ui.screenshot_writes.len() {
            let Some((path, result)) = self.client.chat_ui.screenshot_writes[index]
                .save
                .try_complete()
            else {
                index += 1;
                continue;
            };
            let write = self.client.chat_ui.screenshot_writes.remove(index);
            if write.chat {
                self.client
                    .chat_ui
                    .screenshot_messages
                    .retain(|path| *path != write.save.original);
                self.client.chat_ui.screenshot_messages.insert(0, path);
                self.finish_screenshot(&result, write.message);
            } else if let Some(ticket) = write.ticket {
                let result = result.map_err(|error| {
                    log::warn!("Couldn't save screenshot {}: {error}", path.display());
                    ScreenshotError::Failed
                });
                self.report_screenshot(ticket, result);
            } else if let Err(error) = result {
                log::warn!("Sunrise: couldn't save the world icon: {error}");
            }
        }
    }
}
