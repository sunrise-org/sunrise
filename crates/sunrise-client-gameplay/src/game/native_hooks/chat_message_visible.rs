/// Native hook entry point for `Hooks::chat_message_visible`.
#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    pub(in crate::game) fn native_chat_message_visible(
        &self,
        call: mod_api::__private::ChatMessageVisibleCall<'_>,
    ) {
        self.fire_chat_message_visible(call);
    }
}
