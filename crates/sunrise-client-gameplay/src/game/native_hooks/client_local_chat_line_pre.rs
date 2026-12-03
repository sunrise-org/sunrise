/// Native hook entry point for `Hooks::client_local_chat_line_pre`.
#[cfg(feature = "client")]
impl crate::game::ClientGame<'_> {
    pub(in crate::game) fn native_client_local_chat_line_pre(
        &mut self,
        call: mod_api::__private::ClientLocalChatLinePreCall<'_>,
    ) {
        self.fire_client_local_chat_line_pre(call);
    }
}
