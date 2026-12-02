use mod_api::{ScreenshotError, ScreenshotTicket};

/// The hook points. Each does nothing in Sunrise.
#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// A mod's requested capture is written, or it failed.
    pub(in crate::game) fn native_screenshot_taken(
        &mut self,
        ticket: ScreenshotTicket,
        result: Result<[u32; 2], ScreenshotError>,
    ) {
        self.fire_screenshot_taken(ticket, result);
    }
}
