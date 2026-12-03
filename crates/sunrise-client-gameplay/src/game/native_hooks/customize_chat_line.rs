/// Native hook entry point for `Hooks::customize_chat_line`.
#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    pub(in crate::game) fn native_customize_chat_line(
        &self,
        call: mod_api::__private::CustomizeChatLineCall<'_>,
    ) {
        self.fire_customize_chat_line(call);
    }
}
