//! The `screen_pointer_motion` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Raw pointer motion while a mod screen holds the pointer grab
    /// (`ScreensClientHost::set_pointer_grab`): `delta` is the device's relative movement
    /// (winit's `DeviceEvent::MouseMotion`), in the device's own units, not GUI pixels.
    /// The reported delta is unscaled in both `PointerGrabMode::Raw` and
    /// `PointerGrabMode::CameraLook`. Only `CameraLook` also sends the movement through
    /// accumulated mouse look with the usual turn hooks, at the ordinary frame cadence.
    /// `screen` is the grabbing screen (`screen.mod_screen` is its mod); its `mouse` stays
    /// where the grab put the cursor. `screen_mouse_moved_pre` does not fire during a grab.
    /// Only the real pointer's nonzero deltas are reported. Not cancellable.
    #[notes = r#"## Screen pointer grab

`ScreensClientHost::set_pointer_grab(mode)` sets the mode for the calling mod's own open screen. `Off` releases it; `Raw` and `CameraLook` both report unscaled relative motion in `screen_pointer_motion` and keep keys on the screen. `CameraLook` also uses ordinary accumulated mouse look, so no motion listener is needed to turn the player. The grab ends on close, focus loss or mod unload and is not restored on refocus."#]
    #[hook(
        target = "sunrise_client_gameplay::game::native_hooks::base::ClientGame<'_>::native_screen_pointer_motion",
        receiver = "read",
        dispatch = "flat",
        side = "client",
        version = 2,
        contract = "listen",
        cancellable = false
    )]
    fn screen_pointer_motion(screen: &ScreenView<'_>, delta: [f64; 2]);
}
