//! Pointer capture modes for a mod's own screen.

/// How a mod screen holds the pointer. A newly opened screen starts ungrabbed.
// exhaustive: a mod screen can only request release, raw motion, or camera look.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, sunrise_mod_api_macros::Wire)]
pub enum PointerGrabMode {
    /// Release the pointer.
    Off,
    /// Hold the pointer and report raw relative motion to the screen only.
    Raw,
    /// Hold the pointer and also turn the player through the ordinary mouse-look path.
    CameraLook,
}
