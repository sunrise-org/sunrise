//! The `screenshot_taken` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// A capture from `ClientRenderClientHost::request_screenshot` is done: its PNG is written
    /// (`Screenshot.grab`'s save callback), or it failed. Runs on the client thread with a
    /// `ClientHost`, once per accepted request, in every listening mod: `ticket` is the one the
    /// request returned, so a mod ignores tickets it did not ask for. `result` is the written
    /// image's `[width, height]` in pixels, or [`ScreenshotError::Failed`]. The next capture
    /// may be requested once this hook has returned; `request_screenshot` from inside it is
    /// [`ScreenshotError::Unavailable`]. F2 screenshots, world icons and agent control
    /// captures do not fire this hook.
    #[hook(dispatch = "flat", side = "client", contract = "listen")]
    fn screenshot_taken(
        ticket: mod_api::ScreenshotTicket,
        result: Result<[u32; 2], mod_api::ScreenshotError>,
    );
}
