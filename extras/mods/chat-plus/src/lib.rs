//! Sunrise Chat+ — built-in typed-API client mod (`sunrise_chat_plus`).
//!
//! Moves chat timestamps, grouped repeats (compact chat), copy on click, chat
//! search, and smooth slide-in out of the engine onto the typed mod API. Off by
//! default (`default_enabled = false`); toggled from the launcher's Sunrise
//! Extras menu with zero rebuild.
pub mod history;
pub mod search;
pub mod settings;

use crate::history::{ChatHistory, IncomingAction, IncomingMessage, local_time};
use crate::search::SearchState;
use crate::settings::{ChatPlusSettings, Snapshot};
use mod_api::{
    ChatLineSource, ChatMessageVisibleEvent, ClientChatReceivedEvent, ClientHost,
    ClientLocalChatLinePreEvent, ClientTickPreEvent, CustomizeChatLineEvent, Flow, Registrar,
    RegistrationContext, ScreenClosingEvent, ScreenKeyPressedPreEvent,
    ScreenMouseButtonPressedPostEvent, Text, TriState,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Built-in mod identifier (matches `id` in `sunrise-mod.toml`).
pub const MOD_ID: &str = "sunrise_chat_plus";
/// Embedded `sunrise-mod.toml` — single source of truth for `sunrise_game::BuiltInMod`.
pub const MANIFEST_TOML: &str = include_str!("../sunrise-mod.toml");

/// Smooth chat slide-in duration (GUI ticks) and starting left offset (chat-scaled GUI pixels).
pub const INTRO_TICKS: f32 = 5.0;
pub const INTRO_WIDTH: f32 = 12.0;

/// GLFW modifier bits (shift 1, control 2, alt 4, super 8).
const MOD_SHIFT: u32 = 1;
#[cfg(target_os = "macos")]
const MOD_SHORTCUT: u32 = 8;
#[cfg(not(target_os = "macos"))]
const MOD_SHORTCUT: u32 = 2;

/// Quadratic ease-out `(alpha_scale, x_offset)` for a line `age_ticks` old.
pub fn slide_in_effect(age_ticks: f32) -> (f32, f32) {
    let t = (age_ticks / INTRO_TICKS).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t) * (1.0 - t);
    (eased, (eased - 1.0) * INTRO_WIDTH)
}

#[derive(Default)]
struct State {
    settings: ChatPlusSettings,
    last_timestamps: Option<bool>,
    history: ChatHistory,
    search: SearchState,
    pending_refresh: bool,
}

pub struct ChatPlusMod {
    state: Mutex<State>,
    /// Lock-free mirror of the `slide_in` setting for the per-line render hook.
    slide_in_enabled: AtomicBool,
}

impl ChatPlusMod {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            slide_in_enabled: AtomicBool::new(true),
        }
    }

    fn open_search(&self, host: &mut dyn ClientHost, screen_size: [f32; 2]) {
        let Some(field) = self
            .state
            .lock()
            .ok()
            .and_then(|st| st.search.build_open(screen_size))
        else {
            return;
        };
        let Some(widgets) = host.screen_widgets() else {
            return;
        };
        let id = widgets.add_text_field(field);
        widgets.set_initial_focus(id);
        if let Ok(mut st) = self.state.lock() {
            st.search.finish_open(id);
        }
    }

    fn close_search(&self, host: &mut dyn ClientHost) {
        let taken = self.state.lock().ok().map(|mut st| st.search.take_close());
        let Some((id, had_query)) = taken else {
            return;
        };
        if let Some(id) = id
            && let Some(widgets) = host.screen_widgets()
        {
            widgets.remove(id);
        }
        if had_query {
            host.refresh_chat();
        }
    }

    fn handle_incoming(
        &self,
        host: &mut dyn ClientHost,
        source: ChatLineSource,
        signed: bool,
        has_tag: bool,
        message: &mut Text,
    ) -> Flow {
        let (snap, time) = {
            let Ok(st) = self.state.lock() else {
                return Flow::Continue;
            };
            (st.settings.snapshot(host), local_time())
        };
        let raw = message.clone();
        let resolved_plain = host.text_string(&raw);
        let incoming = IncomingMessage {
            raw: &raw,
            resolved_plain: &resolved_plain,
            source,
            signed,
            has_tag,
            time,
        };
        let action = {
            let Ok(mut st) = self.state.lock() else {
                return Flow::Continue;
            };
            st.history
                .on_incoming(&incoming, snap.timestamps, snap.compact)
        };
        match action {
            IncomingAction::MergeInto { id, formatted } => {
                if matches!(host.chat_replace_message(id, formatted, true), Ok(true)) {
                    return Flow::Cancel;
                }
                if let Ok(mut st) = self.state.lock()
                    && let Some(decorated) = st
                        .history
                        .fallback_after_missing_target(&incoming, snap.timestamps)
                {
                    *message = decorated;
                }
                Flow::Continue
            }
            IncomingAction::InsertNew { formatted } => {
                if let Some(decorated) = formatted {
                    *message = decorated;
                }
                Flow::Continue
            }
        }
    }
}

impl Default for ChatPlusMod {
    fn default() -> Self {
        Self::new()
    }
}

/// Entry point discovered by `sunrise-official/build.rs`.
pub fn mod_hooks() -> Box<dyn mod_api::Hooks> {
    Box::new(ChatPlusMod::new())
}

#[mod_api::sunrise_mod]
impl mod_api::Hooks for ChatPlusMod {
    fn register(&self, registrar: &mut dyn Registrar, _context: &RegistrationContext) {
        if let Ok(mut st) = self.state.lock() {
            st.settings.register(registrar);
        }
    }

    fn client_tick_pre(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPreEvent) {
        let (snap, reformat, close_search, needs_refresh): (Snapshot, Vec<_>, bool, bool) = {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            st.settings.migrate_if_needed(host);
            st.history.clear_pending();
            let snap = st.settings.snapshot(host);
            let reformat = if st.last_timestamps != Some(snap.timestamps) {
                let first = st.last_timestamps.is_none();
                st.last_timestamps = Some(snap.timestamps);
                if first {
                    Vec::new()
                } else {
                    st.history.reformat_all(snap.timestamps)
                }
            } else {
                Vec::new()
            };
            let close_search = !snap.search && st.search.is_open();
            let needs_refresh = std::mem::take(&mut st.pending_refresh);
            (snap, reformat, close_search, needs_refresh)
        };
        self.slide_in_enabled
            .store(snap.slide_in, Ordering::Relaxed);
        if close_search {
            self.close_search(host);
        }
        if needs_refresh {
            host.refresh_chat();
        }
        for (id, formatted) in reformat {
            let _ = host.chat_replace_message(id, formatted, false);
        }
    }

    fn client_chat_received(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ClientChatReceivedEvent<'_>,
    ) -> Flow {
        if event.overlay {
            return Flow::Continue;
        }
        let source = if event.system {
            ChatLineSource::Server
        } else {
            ChatLineSource::Player
        };
        let signed = event.player_message.is_some_and(|p| p.signed);
        let has_tag = event.system || event.player_message.is_none();
        self.handle_incoming(host, source, signed, has_tag, event.message)
    }

    fn client_local_chat_line_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ClientLocalChatLinePreEvent,
    ) -> Flow {
        self.handle_incoming(host, event.source, false, true, event.message)
    }

    fn chat_message_visible(&self, host: &dyn ClientHost, event: &mut ChatMessageVisibleEvent<'_>) {
        let limit = host.chat_history_limit() as usize;
        let (needs_text, query) = {
            let Ok(st) = self.state.lock() else {
                return;
            };
            let query = st.search.query();
            (st.history.has_pending() || query.is_some(), query)
        };
        let displayed = if needs_text {
            host.text_string(&event.message.content)
        } else {
            String::new()
        };
        if let Ok(mut st) = self.state.lock() {
            st.history.observe_stored(event.message, &displayed, limit);
            if let Some(query) = query
                && !st
                    .history
                    .matches_query(event.message.id, &displayed, &query)
            {
                event.visible = false;
            }
        }
    }

    fn customize_chat_line(&self, _host: &dyn ClientHost, event: &mut CustomizeChatLineEvent) {
        if event.focused || !self.slide_in_enabled.load(Ordering::Relaxed) {
            return;
        }
        let (scale, x_offset) = slide_in_effect(event.age_ticks);
        event.alpha *= scale;
        event.x_offset += x_offset;
    }

    fn screen_key_pressed_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ScreenKeyPressedPreEvent<'_>,
    ) -> Flow {
        if event.screen.id != "chat" {
            return Flow::Continue;
        }
        let (search_on, is_open) = {
            let Ok(st) = self.state.lock() else {
                return Flow::Continue;
            };
            (st.settings.snapshot(host).search, st.search.is_open())
        };
        if search_on
            && event.key == "key.keyboard.f"
            && (event.modifiers & MOD_SHORTCUT) != 0
            && (event.modifiers & MOD_SHIFT) == 0
        {
            if is_open {
                self.close_search(host);
            } else {
                self.open_search(host, [event.screen.rect[2], event.screen.rect[3]]);
            }
            return Flow::Cancel;
        }
        if is_open && event.key == "key.keyboard.escape" {
            self.close_search(host);
            return Flow::Cancel;
        }
        Flow::Continue
    }

    fn screen_closing(&self, _host: &dyn ClientHost, event: &mut ScreenClosingEvent<'_>) {
        if event.screen.id == "chat"
            && let Ok(mut st) = self.state.lock()
            && st.search.on_chat_closing()
        {
            st.pending_refresh = true;
        }
    }

    fn screen_mouse_button_pressed_post(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ScreenMouseButtonPressedPostEvent<'_>,
    ) {
        if event.screen.id != "chat"
            || event.was_click_handled
            || event.button != 0
            || (event.modifiers & MOD_SHIFT) != 0
        {
            return;
        }
        let copy_on = self
            .state
            .lock()
            .ok()
            .is_some_and(|st| st.settings.snapshot(host).copy);
        if !copy_on {
            return;
        }
        let Some(hit) = host.chat_message_at(event.screen.mouse) else {
            return;
        };
        let text = self
            .state
            .lock()
            .ok()
            .and_then(|st| st.history.clean_plain(hit.id).map(str::to_owned))
            .unwrap_or_else(|| history::strip_legacy(&host.text_string(&hit.content)));
        if !text.is_empty() {
            host.set_clipboard_text(&text);
            let _ = host
                .set_overlay_message(Text::translate("sunrise_chat_plus.copied", vec![]), false);
            *event.result = TriState::True;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_in_effect_eases_from_left_to_origin() {
        let (a0, x0) = slide_in_effect(0.0);
        assert_eq!(a0, 0.0);
        assert_eq!(x0, -INTRO_WIDTH);

        let (amid, xmid) = slide_in_effect(INTRO_TICKS / 2.0);
        assert!((amid - 0.75).abs() < 1e-6);
        assert!((xmid - -3.0).abs() < 1e-6);

        let (a1, x1) = slide_in_effect(INTRO_TICKS);
        assert_eq!(a1, 1.0);
        assert_eq!(x1, 0.0);
    }
}
