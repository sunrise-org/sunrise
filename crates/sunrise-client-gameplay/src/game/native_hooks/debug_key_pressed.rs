/// The hook points. Each does nothing in Sunrise.
#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    /// The debug modifier is held and `key` is pressed, and no debug mapping is bound to it:
    /// the mods may use the combination (`handled`), which keeps the debug overlay as it is.
    pub(in crate::game) fn native_debug_key_pressed(
        &mut self,
        key: &str,
        shift: bool,
        handled: &mut bool,
    ) {
        self.fire_debug_key_pressed(key, shift, handled);
    }
}
