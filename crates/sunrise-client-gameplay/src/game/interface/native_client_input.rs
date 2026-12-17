//! Typed client-mod input injection and screen focus/target reads
//! (`ClientInputClientHost`, `ScreensClientHost`, `ClientViewClientHost`):
//! vanilla-anchored entry points (`KeyboardHandler.keyPress` / `charTyped`,
//! `MouseHandler.onMove` / `onButton` / `onScroll`, `Entity.turn`,
//! `Minecraft.getLastInputType`, `Screen.isInputCaptured`,
//! `ContainerEventHandler.getCurrentFocusPath`, `AbstractContainerMenu.slots`,
//! `AbstractScrollArea`).

use crate::game::{ClientGame, client_side::saving::ClientQuit, event_loop::EventLoopCtl};
use mod_api::{
    ClientModifiers, InputType, KeyAction, ScreenFocus, ScreenScrollArea, ScreenTargets,
    ScreenWidgetId,
};
use std::cell::Cell;
use sunrise_client::{
    keybinds,
    screen_narrator::InputType as NarratorInputType,
    widgets::{self, Kind},
};
use winit::{event::MouseButton, event_loop::ControlFlow, keyboard::ModifiersState};

struct DeferredEventLoop(Cell<bool>);

impl EventLoopCtl for DeferredEventLoop {
    fn exit(&self) {
        self.0.set(true);
    }

    fn set_control_flow(&self, _: ControlFlow) {}
}

fn client_modifiers_to_winit(modifiers: ClientModifiers) -> ModifiersState {
    let mut state = ModifiersState::empty();
    if modifiers.shift() {
        state |= ModifiersState::SHIFT;
    }
    if modifiers.control() {
        state |= ModifiersState::CONTROL;
    }
    if modifiers.alt() {
        state |= ModifiersState::ALT;
    }
    if modifiers.super_key() {
        state |= ModifiersState::SUPER;
    }
    state
}

fn glfw_to_winit_button(button: i32) -> Option<MouseButton> {
    Some(match button {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        _ => return None,
    })
}

fn input_type_from_narrator(input: NarratorInputType) -> InputType {
    match input {
        NarratorInputType::None => InputType::None,
        NarratorInputType::Mouse => InputType::Mouse,
        NarratorInputType::KeyboardArrow => InputType::KeyboardArrow,
        NarratorInputType::KeyboardTab => InputType::KeyboardTab,
    }
}

impl ClientGame<'_> {
    fn with_deferred_loop<T>(&mut self, f: impl FnOnce(&mut Self, &dyn EventLoopCtl) -> T) -> T {
        let loop_ctl = DeferredEventLoop(Cell::new(false));
        let out = f(self, &loop_ctl);
        if loop_ctl.0.get() && self.client.client_quit.get() == ClientQuit::Running {
            self.client.client_quit.set(ClientQuit::Requested);
        }
        out
    }

    fn with_synthetic_input<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = self.client.synthetic_input.replace(true);
        let out = f(self);
        self.client.synthetic_input.set(prev);
        out
    }

    /// `ClientInputClientHost::inject_key` (`KeyboardHandler.keyPress`).
    pub fn inject_key(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        key: &str,
        action: KeyAction,
        modifiers: ClientModifiers,
    ) -> bool {
        if !self.common.options.execution_role.is_client() {
            return false;
        }
        let Some(code) = keybinds::key_code(key) else {
            return false;
        };
        let (pressed, repeat) = match action {
            KeyAction::Press => (true, false),
            KeyAction::Repeat => (true, true),
            KeyAction::Release => (false, false),
        };
        let mods = client_modifiers_to_winit(modifiers);
        self.with_synthetic_input(|game| {
            game.with_deferred_loop(|game, event_loop| {
                game.inject_key_with_loop(lp, event_loop, code, pressed, repeat, mods)
            })
        })
        .is_ok()
    }

    /// `ClientInputClientHost::inject_char` (`KeyboardHandler.charTyped`).
    pub fn inject_char(&mut self, lp: &mut crate::game::ClientTurn, ch: char) -> bool {
        if !self.common.options.execution_role.is_client()
            || ch == '\0'
            || (self.observed_screen_view(lp).is_none()
                && self.headless_screen_snapshot(lp).is_none())
        {
            return false;
        }
        let mut buf = [0u8; 4];
        let text = ch.encode_utf8(&mut buf);
        self.with_synthetic_input(|game| game.inject_text_with_loop(lp, text));
        true
    }

    /// `ClientInputClientHost::inject_pointer_move` (`MouseHandler.onMove`).
    pub fn inject_pointer_move(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        x: f32,
        y: f32,
    ) -> bool {
        if !self.common.options.execution_role.is_client() || !(x.is_finite() && y.is_finite()) {
            return false;
        }
        self.with_synthetic_input(|game| {
            game.with_deferred_loop(|game, event_loop| {
                game.inject_pointer_move_with_loop(lp, event_loop, (x, y))
            })
        });
        true
    }

    /// `ClientInputClientHost::inject_pointer_button` (`MouseHandler.onButton`).
    pub fn inject_pointer_button(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        button: i32,
        pressed: bool,
        modifiers: ClientModifiers,
    ) -> bool {
        if !self.common.options.execution_role.is_client() {
            return false;
        }
        let Some(mouse_button) = glfw_to_winit_button(button) else {
            return false;
        };
        let mods = client_modifiers_to_winit(modifiers);
        self.with_synthetic_input(|game| {
            game.with_deferred_loop(|game, event_loop| {
                game.inject_pointer_button_with_loop(lp, event_loop, mouse_button, pressed, mods)
            })
        });
        true
    }

    /// `ClientInputClientHost::inject_scroll` (`MouseHandler.onScroll`).
    pub fn inject_scroll(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    ) -> bool {
        if !self.common.options.execution_role.is_client()
            || !(x.is_finite() && y.is_finite() && dx.is_finite() && dy.is_finite())
        {
            return false;
        }
        self.with_synthetic_input(|game| {
            game.with_deferred_loop(|game, event_loop| {
                game.inject_scroll_with_loop(lp, event_loop, (x, y), dx, dy)
            })
        });
        true
    }

    /// `ClientInputClientHost::set_os_cursor_hidden`.
    pub fn set_os_cursor_hidden(&mut self, hidden: bool) -> bool {
        if !self.common.options.execution_role.is_client() {
            return false;
        }
        self.client.os_cursor_hidden = hidden;
        if !self.internal_grab()
            && let Some(window) = &self.client.window.0
        {
            window.set_cursor_visible(!self.client.captured && !hidden);
        }
        true
    }

    /// `ClientInputClientHost::last_input_type` (`Minecraft.getLastInputType`).
    pub fn last_input_type(&self) -> InputType {
        input_type_from_narrator(self.client.narration.last_input_type())
    }

    /// `ScreensClientHost::screen_focus` (`ContainerEventHandler.getCurrentFocusPath` + slider edit state).
    pub fn screen_focus(&self) -> Option<ScreenFocus> {
        if let Some(target) = self.menu_focus_target() {
            let widget = match target.kind {
                Kind::Mounted { id, .. } => {
                    let id = ScreenWidgetId::from_raw(id);
                    let inner = self.client.screen_state.0.widgets.inner.borrow();
                    inner
                        .entries
                        .iter()
                        .any(|entry| entry.as_ref().is_some_and(|w| w.id == id))
                        .then_some(id)
                }
                Kind::Row | Kind::Slot => None,
                _ => self.engine_child_for(target),
            };
            return Some(
                ScreenFocus::new(target.rect, self.menu_focus_slider_editing()).with_widget(widget),
            );
        }
        let widgets = &self.client.screen_state.0.widgets;
        if let Some(rect) = widgets.focused_rect() {
            return Some(ScreenFocus::new(rect, false).with_widget(widgets.focused_id()));
        }
        None
    }

    /// Resolve a non-mounted focus target via collector key metadata against live `engine_children` (never stale `children_cache`).
    fn engine_child_for(&self, target: sunrise_client::widgets::Target) -> Option<ScreenWidgetId> {
        let inner = self.client.screen_state.0.widgets.inner.borrow();
        let is_live_visible =
            |id: ScreenWidgetId, key: &sunrise_client::widgets::EngineWidgetKey| {
                inner.engine_children.iter().any(|slot| slot.id == id)
                    && inner
                        .engine_overrides
                        .overrides
                        .get(key)
                        .and_then(|ov| ov.visible)
                        != Some(false)
            };
        let mut by_key = sunrise_client::widgets::last_drawn_targets_with_meta()
            .into_iter()
            .filter(|(drawn, _)| drawn.kind == target.kind && drawn.same_focus_target(target))
            .filter_map(|(_, meta)| {
                let key = meta.key?;
                let id = *inner.engine_id_by_key.get(&key)?;
                is_live_visible(id, &key).then_some(id)
            });
        if let Some(first) = by_key.next() {
            return by_key.next().is_none().then_some(first);
        }
        let mut by_rect = inner.engine_children.iter().filter_map(|slot| {
            let ov = inner.engine_overrides.overrides.get(&slot.key);
            if ov.and_then(|ov| ov.visible) == Some(false) {
                return None;
            }
            let rect = ov.and_then(|ov| ov.rect).unwrap_or(slot.default_rect);
            rect.iter()
                .zip(target.rect)
                .all(|(a, b)| (a - b).abs() < 0.5)
                .then_some(slot.id)
        });
        let first = by_rect.next()?;
        by_rect.next().is_none().then_some(first)
    }

    /// `ScreensClientHost::screen_targets`
    /// (`AbstractContainerMenu.slots` and `AbstractScrollArea`).
    pub fn screen_targets(&self, lp: &crate::game::ClientTurn) -> ScreenTargets {
        if !self.key_focus_screen() && !self.prompt_open() {
            return ScreenTargets::default();
        }
        let slots = self
            .visible_focus_targets(lp)
            .into_iter()
            .filter_map(|t| (t.kind == Kind::Slot).then_some(t.rect))
            .collect();
        let scroll_areas = if widgets::last_input_screen_is(self.key_screen()) {
            widgets::last_scroll_areas()
                .into_iter()
                .map(|a| ScreenScrollArea::new(a.rect, a.amount, a.max))
                .collect()
        } else {
            Vec::new()
        };
        ScreenTargets::new(slots, scroll_areas)
    }

    /// `ClientViewClientHost::turn_player` (`Entity.turn`).
    pub fn turn_player(&mut self, lp: &mut crate::game::ClientTurn, dx: f64, dy: f64) -> bool {
        if !self.common.options.execution_role.is_client()
            || self.native_session().is_none()
            || lp.common.pl.player.is_none()
            || !(dx.is_finite() && dy.is_finite())
        {
            return false;
        }
        self.client.tutorial.mouse(dx, dy);
        self.apply_player_turn(lp, dx, dy);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glfw_button_mapping_covers_five_standard_buttons_and_rejects_others() {
        assert_eq!(glfw_to_winit_button(0), Some(MouseButton::Left));
        assert_eq!(glfw_to_winit_button(1), Some(MouseButton::Right));
        assert_eq!(glfw_to_winit_button(2), Some(MouseButton::Middle));
        assert_eq!(glfw_to_winit_button(3), Some(MouseButton::Back));
        assert_eq!(glfw_to_winit_button(4), Some(MouseButton::Forward));
        assert_eq!(glfw_to_winit_button(-1), None);
        assert_eq!(glfw_to_winit_button(5), None);
    }

    #[test]
    fn client_modifiers_preserve_every_glfw_bit() {
        assert_eq!(
            client_modifiers_to_winit(ClientModifiers::new(0)),
            ModifiersState::empty()
        );
        assert_eq!(
            client_modifiers_to_winit(ClientModifiers::new(1 | 2 | 4 | 8)),
            ModifiersState::SHIFT
                | ModifiersState::CONTROL
                | ModifiersState::ALT
                | ModifiersState::SUPER
        );
    }

    #[test]
    fn narrator_input_type_maps_one_to_one() {
        assert_eq!(
            input_type_from_narrator(NarratorInputType::None),
            InputType::None
        );
        assert_eq!(
            input_type_from_narrator(NarratorInputType::Mouse),
            InputType::Mouse
        );
        assert_eq!(
            input_type_from_narrator(NarratorInputType::KeyboardArrow),
            InputType::KeyboardArrow
        );
        assert_eq!(
            input_type_from_narrator(NarratorInputType::KeyboardTab),
            InputType::KeyboardTab
        );
    }

    #[test]
    #[ignore = "daily"]
    fn synthetic_key_and_wheel_do_not_fire_device_hooks() {
        use crate::game::native_entity_refs::tests::with_client_game;
        use mod_api::{
            ClientHost, Flow, Hooks, InputKeyEvent, ModEntry, MouseScrollingEvent,
            ScreenKeyPressedPreEvent,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        struct Spy {
            input_keys: Arc<AtomicUsize>,
            screen_keys: Arc<AtomicUsize>,
            scrolls: Arc<AtomicUsize>,
        }
        #[mod_api::__subscriptions]
        impl Hooks for Spy {
            fn input_key(&self, _: &mut dyn ClientHost, _: &mut InputKeyEvent<'_>) {
                self.input_keys.fetch_add(1, Ordering::Relaxed);
            }

            fn screen_key_pressed_pre(
                &self,
                _: &mut dyn ClientHost,
                _: &mut ScreenKeyPressedPreEvent<'_>,
            ) -> Flow {
                self.screen_keys.fetch_add(1, Ordering::Relaxed);
                Flow::Continue
            }

            fn mouse_scrolling(&self, _: &mut dyn ClientHost, _: &mut MouseScrollingEvent) -> Flow {
                self.scrolls.fetch_add(1, Ordering::Relaxed);
                Flow::Continue
            }
        }

        let input_keys = Arc::new(AtomicUsize::new(0));
        let screen_keys = Arc::new(AtomicUsize::new(0));
        let scrolls = Arc::new(AtomicUsize::new(0));
        let mods = vec![ModEntry::new(
            "synthetic_input_spy",
            Box::new(Spy {
                input_keys: input_keys.clone(),
                screen_keys: screen_keys.clone(),
                scrolls: scrolls.clone(),
            }),
        )];
        mod_platform::testing::with_mods(mods.into(), || {
            with_client_game(|game| {
                game.with_here(|game, lp| {
                    // Synthetic key & wheel injection must bypass all device-input hooks.
                    assert!(game.inject_key(
                        lp,
                        "key.keyboard.e",
                        KeyAction::Press,
                        ClientModifiers::new(0)
                    ));
                    assert!(game.inject_scroll(lp, 0.0, 0.0, 0.0, 1.0));
                    assert_eq!(input_keys.load(Ordering::Relaxed), 0);
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 0);
                    assert_eq!(scrolls.load(Ordering::Relaxed), 0);

                    // Direct non-synthetic device dispatch still fires the hooks.
                    game.key_input(
                        lp,
                        Some("key.keyboard.e"),
                        Some("key.keyboard.e"),
                        0,
                        KeyAction::Press,
                        0,
                    );
                    let _ = game.hotbar_scroll_canceled(lp, [0.0, 1.0], [0, 1]);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 1);
                    assert_eq!(scrolls.load(Ordering::Relaxed), 1);
                })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn injected_f2_queues_a_screenshot_with_chat_open() {
        use crate::game::native_entity_refs::tests::{test_window, with_game_role_client};
        use mod_api::{ClientModifiers, KeyAction};
        use sunrise_core::prepared_test_support::{SERVER_INPUTS, STREAMING_INPUTS};
        use sunrise_gameplay_common::game::execution_role::ExecutionRole;
        use sunrise_protocol::connection::Pipe;

        const FRESH: &str = "SUNRISE_TOUCH_F2_FRESH_CASE";
        if sunrise_gameplay_common::game::test_fixtures::run_fresh_cases_with_env(
            "game::client_side::native_client_input::tests::injected_f2_queues_a_screenshot_with_chat_open",
            FRESH,
            &["f2"],
            1,
            &[("WGPU_BACKEND", "vulkan")],
        ) {
            return;
        }
        let root = crate::prepared_test_root::prepared_root(&[
            STREAMING_INPUTS,
            SERVER_INPUTS,
            &["gameplay-facts.json"],
        ]);
        with_game_role_client(root, ExecutionRole::Client, |game| {
            // Attach a renderer so `take_screenshot` records the queued capture.
            let (_event_loop, window) = test_window([854, 480]);
            game.common.options.offscreen = true;
            game.client.settings.sunrise.api = sunrise_client::graphics::GraphicsApi::Vulkan;
            let renderer = game.new_renderer(window.clone()).unwrap();
            game.set_renderer(renderer);
            game.client.window.0 = Some(window.clone());

            game.with_here(|game, lp| {
                // Open chat so the test verifies the screenshot fires before screen consumption.
                let (client, _server) = Pipe::pair();
                game.connect_local(lp, client, "TouchF2Test").unwrap();
                let remote = game.client.remote.as_mut().unwrap();
                remote.joined = true;
                remote.has_logical_player = true;
                lp.common
                    .pl
                    .player
                    .set_live(sunrise_sim::motion::PlayerMotion::new(
                        game.common.motion,
                        sunrise_core::geometry::Vec3::ZERO,
                    ));
                game.client.screen = super::super::Screen::Playing;
                game.open_chat_method(lp, "");
                assert!(game.client.screen == super::super::Screen::Chat);

                // Host-injected F2 arrives through `ClientHost::inject_key` rather than a window event.
                assert!(game.inject_key(
                    lp,
                    "key.keyboard.f2",
                    KeyAction::Press,
                    ClientModifiers::new(0)
                ));
                assert!(
                    game.client
                        .renderer
                        .0
                        .as_ref()
                        .unwrap()
                        .screenshot
                        .is_some(),
                    "injected F2 did not queue a screenshot"
                );
                assert!(
                    !game.client.chat_ui.screenshot_messages.is_empty(),
                    "injected F2 did not report a screenshot"
                );
                let queued = game
                    .client
                    .renderer
                    .0
                    .as_ref()
                    .unwrap()
                    .screenshot
                    .as_ref()
                    .unwrap()
                    .path
                    .clone();
                // Releasing the key must not take another screenshot.
                assert!(game.inject_key(
                    lp,
                    "key.keyboard.f2",
                    KeyAction::Release,
                    ClientModifiers::new(0)
                ));
                assert_eq!(
                    game.client
                        .renderer
                        .0
                        .as_ref()
                        .unwrap()
                        .screenshot
                        .as_ref()
                        .unwrap()
                        .path,
                    queued
                );
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn routed_keys_cancel_escape_and_release_held_movement() {
        use crate::game::client_side::window_handler::WindowKeyParts;
        use crate::game::input_trace::InputOrigin;
        use crate::game::native_entity_refs::tests::{test_window, with_game_role_client};
        use crate::prepared_test_root::prepared_root;
        use mod_api::{
            ClientHost, Flow, Hooks, InputKeyEvent, KeyPreEvent, ModEntry, ScreenKeyPressedPreEvent,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        use sunrise_client::keymapping::{MappingContext, ModBinding};
        use sunrise_core::prepared_test_support::{SERVER_INPUTS, STREAMING_INPUTS};
        use sunrise_gameplay_common::game::{Screen, execution_role::ExecutionRole};
        use winit::{
            event::ElementState,
            keyboard::{Key, KeyCode, NamedKey, NativeKeyCode, PhysicalKey},
        };

        // A spy that counts the hooks on the window-key path, vetoes one (key, action) edge at a time, and records the names the hooks see.
        struct Spy {
            heard: Arc<AtomicUsize>,
            input_keys: Arc<AtomicUsize>,
            input_key_names: Arc<Mutex<Vec<String>>>,
            input_key_payloads:
                Arc<Mutex<Vec<(String, Option<String>, u32, mod_api::KeyAction, u32)>>>,
            screen_keys: Arc<AtomicUsize>,
            screen_key_names: Arc<Mutex<Vec<String>>>,
            veto: Arc<Mutex<Option<(String, KeyAction)>>>,
        }
        #[mod_api::__subscriptions]
        impl Hooks for Spy {
            fn key_pre(&self, _: &mut dyn ClientHost, event: &mut KeyPreEvent<'_>) -> Flow {
                self.heard.fetch_add(1, Ordering::Relaxed);
                if let Some((key, action)) = self.veto.lock().unwrap().as_ref()
                    && event.key == key.as_str()
                    && event.action == *action
                {
                    return Flow::Cancel;
                }
                Flow::Continue
            }
            fn input_key(&self, _: &mut dyn ClientHost, event: &mut InputKeyEvent<'_>) {
                self.input_keys.fetch_add(1, Ordering::Relaxed);
                self.input_key_names
                    .lock()
                    .unwrap()
                    .push(event.key.to_owned());
                self.input_key_payloads.lock().unwrap().push((
                    event.key.to_owned(),
                    event.layout_key.map(str::to_owned),
                    event.raw_code,
                    event.action,
                    event.modifiers,
                ));
            }
            fn screen_key_pressed_pre(
                &self,
                _: &mut dyn ClientHost,
                event: &mut ScreenKeyPressedPreEvent<'_>,
            ) -> Flow {
                self.screen_keys.fetch_add(1, Ordering::Relaxed);
                self.screen_key_names
                    .lock()
                    .unwrap()
                    .push(event.key.to_owned());
                Flow::Continue
            }
        }

        // A key's parts, as the window path builds them: the raw physical key, the layout key without modifiers, and the active logical key. Most cases resolve the same key at both levels, so `parts` uses the logical key for both; `parts_active` sets them apart.
        fn parts(
            physical: PhysicalKey,
            logical: Key,
            state: ElementState,
            repeat: bool,
            text: Option<&str>,
        ) -> WindowKeyParts<'_> {
            let active = logical.clone();
            parts_active(physical, logical, active, state, repeat, text)
        }

        fn parts_active(
            physical: PhysicalKey,
            logical: Key,
            active: Key,
            state: ElementState,
            repeat: bool,
            text: Option<&str>,
        ) -> WindowKeyParts<'_> {
            WindowKeyParts {
                physical,
                logical,
                active,
                state,
                repeat,
                is_synthetic: false,
                text,
            }
        }

        // A receiving screen needs a real window and renderer. The seam takes the key's parts, so the test drives press, repeat and release with a veto.
        const FRESH: &str = "SUNRISE_KEY_PRE_FRESH_CASE";
        if sunrise_gameplay_common::game::test_fixtures::run_fresh_cases_with_env(
            "game::client_side::native_client_input::tests::routed_keys_cancel_escape_and_release_held_movement",
            FRESH,
            &["keys"],
            1,
            &[("WGPU_BACKEND", "vulkan")],
        ) {
            return;
        }
        let _gpu = sunrise_client_render::gfx::lock_test_gpu();
        let root = prepared_root(&[STREAMING_INPUTS, SERVER_INPUTS, &["gameplay-facts.json"]]);
        let heard = Arc::new(AtomicUsize::new(0));
        let input_keys = Arc::new(AtomicUsize::new(0));
        let input_key_names = Arc::new(Mutex::new(Vec::new()));
        let input_key_payloads = Arc::new(Mutex::new(Vec::new()));
        let screen_keys = Arc::new(AtomicUsize::new(0));
        let screen_key_names = Arc::new(Mutex::new(Vec::new()));
        let veto = Arc::new(Mutex::new(None));
        let mods = vec![ModEntry::new(
            "key_pre_spy",
            Box::new(Spy {
                heard: heard.clone(),
                input_keys: input_keys.clone(),
                input_key_names: input_key_names.clone(),
                input_key_payloads: input_key_payloads.clone(),
                screen_keys: screen_keys.clone(),
                screen_key_names: screen_key_names.clone(),
                veto: veto.clone(),
            }),
        )];
        mod_platform::testing::with_mods(mods.into(), || {
            with_game_role_client(root, ExecutionRole::Client, |game| {
                game.with_here(|game, lp| {
                    game.common.options.offscreen = true;
                    let (_event_loop, window) = test_window([854, 480]);
                    game.client.settings.sunrise.api =
                        sunrise_client::graphics::GraphicsApi::Vulkan;
                    let renderer = game.new_renderer(window.clone()).unwrap();
                    game.set_renderer(renderer);
                    game.client.window.0 = Some(window.clone());
                    game.client.focused = true;
                    let loop_ctl = DeferredEventLoop(Cell::new(false));

                    // The remap normalizes before anything reads the key: CapsLock remapped to Escape, and an unidentified key resolving to F2.
                    let mut physical = PhysicalKey::Code(KeyCode::CapsLock);
                    crate::game::client_side::key_codes::follow_named_keymap(
                        &Key::Named(NamedKey::Escape),
                        &mut physical,
                    );
                    assert_eq!(physical, PhysicalKey::Code(KeyCode::Escape));
                    let mut physical = PhysicalKey::Unidentified(NativeKeyCode::Xkb(1));
                    crate::game::client_side::key_codes::follow_named_keymap(
                        &Key::Named(NamedKey::F2),
                        &mut physical,
                    );
                    assert_eq!(physical, PhysicalKey::Code(KeyCode::F2));

                    // A vetoed Escape press never reaches dispatch: the pause menu stays shut, no hold is created, `input_key` never fires.
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);
                    *veto.lock().unwrap() =
                        Some(("key.keyboard.escape".to_owned(), KeyAction::Press));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::Escape),
                            Key::Named(NamedKey::Escape),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 1);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 0);
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 0);
                    assert!(!game.client.physical_keys.contains(&KeyCode::Escape));
                    assert!(game.client.screen == Screen::Playing);

                    // A key over a receiving screen fires `screen_key_pressed_pre`: the pause menu is open, so it receives the key.
                    *veto.lock().unwrap() = None;
                    game.set_screen(lp, Screen::Paused);
                    game.observe_screen(lp);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Pressed,
                            false,
                            Some("a"),
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 1);
                    assert_eq!(
                        screen_key_names.lock().unwrap().as_slice(),
                        ["key.keyboard.a"]
                    );
                    assert_eq!(input_keys.load(Ordering::Relaxed), 1);
                    assert_eq!(
                        input_key_names.lock().unwrap().as_slice(),
                        ["key.keyboard.a"]
                    );

                    // In play there is no receiving screen, so the same hook stays silent and the key reaches the gameplay mappings instead.
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyW),
                            Key::Character("w".into()),
                            ElementState::Pressed,
                            false,
                            Some("w"),
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 1);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(game.mapped_key_down("key.forward"));
                    assert_eq!(input_keys.load(Ordering::Relaxed), 2);
                    assert_eq!(
                        input_key_names.lock().unwrap().as_slice(),
                        ["key.keyboard.a", "key.keyboard.w"]
                    );

                    // A cancelled release retires the hold the accepted press left: the physical key, the device keys and movement all go, and `input_key` never fires for it.
                    *veto.lock().unwrap() = Some(("key.keyboard.w".to_owned(), KeyAction::Release));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyW),
                            Key::Character("w".into()),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(!game.mapped_key_down("key.forward"));
                    assert_eq!(input_keys.load(Ordering::Relaxed), 2);

                    // A remapped key keeps its raw identity for the hooks: CapsLock, reported as Escape, is caps.lock to `input_key` and escape to the screen.
                    *veto.lock().unwrap() = None;
                    game.set_screen(lp, Screen::Paused);
                    game.observe_screen(lp);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::Escape),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(input_keys.load(Ordering::Relaxed), 3);
                    assert_eq!(
                        input_key_names.lock().unwrap().as_slice(),
                        ["key.keyboard.a", "key.keyboard.w", "key.keyboard.caps.lock"]
                    );
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 2);
                    assert_eq!(
                        screen_key_names.lock().unwrap().as_slice(),
                        ["key.keyboard.a", "key.keyboard.escape"]
                    );

                    // An unmatched veto leaves independent state untouched: no accepted F3 press came before it, so there is no hold to retire and the latched debug state stays as it was. Matched cleanup is covered separately below, where the press armed the latch.
                    game.client.debug_keys.modifier_down = true;
                    game.client.debug_keys.used_debug_key_as_modifier = true;
                    game.client.debug_keys.crash_key_time = 5;
                    *veto.lock().unwrap() =
                        Some(("key.keyboard.f3".to_owned(), KeyAction::Release));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::F3),
                            Key::Named(NamedKey::F3),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 6);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 3);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.client.debug_keys.modifier_down);
                    assert!(game.client.debug_keys.used_debug_key_as_modifier);
                    assert_eq!(game.client.debug_keys.crash_key_time, 5);

                    // A vetoed repeat never fires `input_key` and leaves the hold the accepted press established alone.
                    *veto.lock().unwrap() = None;
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyW),
                            Key::Character("w".into()),
                            ElementState::Pressed,
                            false,
                            Some("w"),
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 7);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 4);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(game.mapped_key_down("key.forward"));
                    {
                        let payloads = input_key_payloads.lock().unwrap();
                        let (key, layout_key, _, action, modifiers) = payloads.last().unwrap();
                        assert_eq!(key, "key.keyboard.w");
                        assert_eq!(layout_key.as_deref(), Some("key.keyboard.w"));
                        assert_eq!(*action, KeyAction::Press);
                        assert_eq!(*modifiers, 0);
                    }
                    *veto.lock().unwrap() = Some(("key.keyboard.w".to_owned(), KeyAction::Repeat));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyW),
                            Key::Character("w".into()),
                            ElementState::Pressed,
                            true,
                            Some("w"),
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 8);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 4);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(game.mapped_key_down("key.forward"));
                    *veto.lock().unwrap() = None;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyW),
                            Key::Character("w".into()),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 9);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 5);
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(!game.mapped_key_down("key.forward"));
                    {
                        let payloads = input_key_payloads.lock().unwrap();
                        let (key, layout_key, _, action, modifiers) = payloads.last().unwrap();
                        assert_eq!(key, "key.keyboard.w");
                        assert_eq!(layout_key.as_deref(), Some("key.keyboard.w"));
                        assert_eq!(*action, KeyAction::Release);
                        assert_eq!(*modifiers, 0);
                    }

                    // One identity for the whole window path: the key is CapsLock at the base level and F3 at the modified level, so dispatch follows the active key (F3) while the hooks keep the raw identity (caps.lock).
                    *veto.lock().unwrap() = None;
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 10);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 6);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert_eq!(
                        input_key_names
                            .lock()
                            .unwrap()
                            .last()
                            .map(|name| name.as_str()),
                        Some("key.keyboard.caps.lock")
                    );
                    {
                        let payloads = input_key_payloads.lock().unwrap();
                        let (key, layout_key, _, action, modifiers) = payloads.last().unwrap();
                        assert_eq!(key, "key.keyboard.caps.lock");
                        assert_eq!(layout_key.as_deref(), Some("key.keyboard.caps.lock"));
                        assert_eq!(*action, KeyAction::Press);
                        assert_eq!(*modifiers, 0);
                    }
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 11);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 7);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));

                    // A key the platform doesn't identify still reaches the hooks as `key.keyboard.unknown`, with its native code as the raw code.
                    *veto.lock().unwrap() = None;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Unidentified(NativeKeyCode::Xkb(1)),
                            Key::Unidentified(NativeKeyCode::Xkb(1).into()),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 12);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 8);
                    assert_eq!(screen_keys.load(Ordering::Relaxed), 2);
                    {
                        let payloads = input_key_payloads.lock().unwrap();
                        let (key, layout_key, raw_code, action, modifiers) =
                            payloads.last().unwrap();
                        assert_eq!(key, "key.keyboard.unknown");
                        assert_eq!(layout_key, &None);
                        assert_eq!(*raw_code, 1);
                        assert_eq!(*action, KeyAction::Press);
                        assert_eq!(*modifiers, 0);
                    }

                    // `input_key` still fires after an accepted early return: the prepare step consumed the key, but the post hook runs anyway.
                    *veto.lock().unwrap() = None;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Pressed,
                            false,
                            Some("a"),
                        ),
                        InputOrigin::User,
                        |_, _| true,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 13);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 9);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyA));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 14);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 10);
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyA));

                    // A synthetic key never reaches the hooks, though it still moves the physical state; its release cleans the hold up.
                    *veto.lock().unwrap() = None;
                    let mut synthetic = parts(
                        PhysicalKey::Code(KeyCode::KeyA),
                        Key::Character("a".into()),
                        ElementState::Pressed,
                        false,
                        Some("a"),
                    );
                    synthetic.is_synthetic = true;
                    game.route_window_key(lp, &loop_ctl, synthetic, InputOrigin::User, |_, _| {
                        false
                    });
                    assert_eq!(heard.load(Ordering::Relaxed), 14);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 10);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyA));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 15);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 11);
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyA));

                    // An unclaimed window never reaches the hooks either; its release, once the window is claimed, cleans the hold up.
                    *veto.lock().unwrap() = None;
                    game.client.unclaimed_window = true;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Pressed,
                            false,
                            Some("a"),
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 15);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 11);
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyA));
                    game.client.unclaimed_window = false;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts(
                            PhysicalKey::Code(KeyCode::KeyA),
                            Key::Character("a".into()),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 16);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 12);
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyA));

                    // A vetoed release retires the accepted press's dispatch identity, not the release edge's: CapsLock pressed as F3 (Shift held) leaves an F3 hold, and the release after Shift is released resolves to CapsLock but still retires F3, its debug latch, and the recorded cleanup entry. The native mapping the press acquired under the raw name retires with it, not the dispatch name's mapping.
                    game.client.settings.extras.repro_keys = true;
                    *veto.lock().unwrap() = None;
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);
                    game.client.mod_keys.bind([ModBinding {
                        owner: "key_pre_spy",
                        id: "remap_probe",
                        input: "key.keyboard.caps.lock".into(),
                        modifiers: 0,
                        context: MappingContext::Universal,
                    }]);
                    let remap_probe = game
                        .mod_key_mapping("key_pre_spy", "remap_probe")
                        .expect("the remap probe mapping resolves");
                    assert!(!game.mod_key_mapping_is_down(remap_probe).unwrap());
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 17);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 13);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_probe).unwrap());
                    game.client.debug_keys.modifier_down = true;
                    game.client.debug_keys.used_debug_key_as_modifier = true;
                    game.client.debug_keys.crash_key_time = 5;
                    *veto.lock().unwrap() =
                        Some(("key.keyboard.caps.lock".to_owned(), KeyAction::Release));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 18);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 13);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_probe).unwrap());
                    assert!(!game.client.debug_keys.modifier_down);
                    assert!(!game.client.debug_keys.used_debug_key_as_modifier);
                    assert_eq!(game.client.debug_keys.crash_key_time, -1);
                    let recorded = game
                        .client
                        .input_trace
                        .0
                        .last()
                        .expect("the vetoed release is recorded");
                    assert!(matches!(
                        &recorded.kind,
                        crate::game::input_trace::TraceKind::Key {
                            key,
                            action,
                            cleanup,
                            raw_key,
                            retired
                        } if key == "key.keyboard.f3"
                            && action == "up"
                            && *cleanup
                            && raw_key.as_deref() == Some("key.keyboard.caps.lock")
                            && retired.is_empty()
                    ));

                    // A repeat that remaps differently than its press owns a second dispatch identity in the same hold: CapsLock pressed as F3, repeated as CapsLock, and a vetoed release retires both, with the trace carrying the second dispatch in `retired`.
                    *veto.lock().unwrap() = None;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 19);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 14);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_probe).unwrap());
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            ElementState::Pressed,
                            true,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 20);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 15);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_probe).unwrap());
                    *veto.lock().unwrap() =
                        Some(("key.keyboard.caps.lock".to_owned(), KeyAction::Release));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 21);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 15);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_probe).unwrap());
                    let recorded = game
                        .client
                        .input_trace
                        .0
                        .last()
                        .expect("the vetoed release is recorded");
                    assert!(matches!(
                        &recorded.kind,
                        crate::game::input_trace::TraceKind::Key {
                            key,
                            action,
                            cleanup,
                            raw_key,
                            retired
                        } if key == "key.keyboard.f3"
                            && action == "up"
                            && *cleanup
                            && raw_key.as_deref() == Some("key.keyboard.caps.lock")
                            && retired.len() == 1
                            && retired[0] == "key.keyboard.caps.lock"
                    ));

                    // Two raw keys resolving to F3 share the dispatch: an ordinary release of one leaves the other's F3 state alone — the physical key, the debug latch and the F3 mapping all survive until the last owner releases.
                    *veto.lock().unwrap() = None;
                    game.client.mod_keys.bind([ModBinding {
                        owner: "key_pre_spy",
                        id: "f3_probe",
                        input: "key.keyboard.f3".into(),
                        modifiers: 0,
                        context: MappingContext::Universal,
                    }]);
                    let f3_probe = game
                        .mod_key_mapping("key_pre_spy", "f3_probe")
                        .expect("the F3 probe mapping resolves");
                    assert!(!game.mod_key_mapping_is_down(f3_probe).unwrap());
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::F3),
                            Key::Named(NamedKey::F3),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 22);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 16);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(f3_probe).unwrap());
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 23);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 17);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_probe).unwrap());
                    game.client.debug_keys.modifier_down = true;
                    game.client.debug_keys.used_debug_key_as_modifier = true;
                    game.client.debug_keys.crash_key_time = 5;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 24);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 18);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(f3_probe).unwrap());
                    assert!(!game.mod_key_mapping_is_down(remap_probe).unwrap());
                    assert!(game.client.debug_keys.modifier_down);
                    assert!(game.client.debug_keys.used_debug_key_as_modifier);
                    assert_eq!(game.client.debug_keys.crash_key_time, 5);
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::F3),
                            Key::Named(NamedKey::F3),
                            Key::Named(NamedKey::F3),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 25);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 19);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.mod_key_mapping_is_down(f3_probe).unwrap());
                    assert!(!game.client.debug_keys.modifier_down);
                    assert!(!game.client.debug_keys.used_debug_key_as_modifier);

                    // An ordinary changed-symbol release retires the dispatch the press left: CapsLock pressed as F3, repeated as CapsLock, released as CapsLock, and F3 is gone.
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 26);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 20);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_probe).unwrap());
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            ElementState::Pressed,
                            true,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 27);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 21);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.client.physical_keys.contains(&KeyCode::CapsLock));
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            Key::Named(NamedKey::CapsLock),
                            ElementState::Released,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 28);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 22);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_probe).unwrap());

                    // A synthetic release retires the mapping the real press acquired: the platform's up before focus loss must not leave the native binding down.
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::F3),
                            Key::Named(NamedKey::F3),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 29);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 23);
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(f3_probe).unwrap());
                    let mut synthetic_up = parts_active(
                        PhysicalKey::Code(KeyCode::F3),
                        Key::Named(NamedKey::F3),
                        Key::Named(NamedKey::F3),
                        ElementState::Released,
                        false,
                        None,
                    );
                    synthetic_up.is_synthetic = true;
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        synthetic_up,
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 29);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 23);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.mod_key_mapping_is_down(f3_probe).unwrap());

                    // Focus loss drains only the keyboard's holds: a socket hold on the same mapping survives it, and the mapping stays down.
                    game.route_window_key(
                        lp,
                        &loop_ctl,
                        parts_active(
                            PhysicalKey::Code(KeyCode::F3),
                            Key::Named(NamedKey::F3),
                            Key::Named(NamedKey::F3),
                            ElementState::Pressed,
                            false,
                            None,
                        ),
                        InputOrigin::User,
                        |_, _| false,
                    );
                    assert_eq!(heard.load(Ordering::Relaxed), 30);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 24);
                    assert!(game.mod_key_mapping_is_down(f3_probe).unwrap());
                    game.client.held_keys.insert(
                        (
                            PhysicalKey::Code(KeyCode::CapsLock),
                            sunrise_client::held::Source::Agent,
                        ),
                        crate::game::client_side::HeldKey {
                            identities: vec![crate::game::client_side::HeldKeyIdentity {
                                dispatch: KeyCode::F3,
                                mapping: Some("key.keyboard.f3"),
                            }],
                            source: sunrise_client::held::Source::Agent,
                        },
                    );
                    let _ = game.prepare_window_event(
                        lp,
                        &loop_ctl,
                        &winit::event::WindowEvent::Focused(false),
                        None,
                    );
                    assert!(!game.client.held_keys.contains_key(&(
                        PhysicalKey::Code(KeyCode::F3),
                        sunrise_client::held::Source::Keyboard,
                    )));
                    assert!(game.client.held_keys.contains_key(&(
                        PhysicalKey::Code(KeyCode::CapsLock),
                        sunrise_client::held::Source::Agent,
                    )));
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(f3_probe).unwrap());
                });
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn replayed_cleanup_release_retires_agent_hold() {
        use crate::game::input_trace::{InputOrigin, TraceEvent, TraceKind};
        use crate::game::native_entity_refs::tests::{test_window, with_game_role_client};
        use crate::prepared_test_root::prepared_root;
        use mod_api::{ClientHost, Flow, Hooks, InputKeyEvent, KeyPreEvent, ModEntry};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use sunrise_client::keymapping::{MappingContext, ModBinding};
        use sunrise_core::prepared_test_support::{SERVER_INPUTS, STREAMING_INPUTS};
        use sunrise_gameplay_common::game::{Screen, execution_role::ExecutionRole};
        use winit::keyboard::KeyCode;

        // A spy that counts the hooks, so the test can show a cleanup release fires neither `key_pre` nor `input_key`.
        struct Spy {
            heard: Arc<AtomicUsize>,
            input_keys: Arc<AtomicUsize>,
        }
        #[mod_api::__subscriptions]
        impl Hooks for Spy {
            fn key_pre(&self, _: &mut dyn ClientHost, _: &mut KeyPreEvent<'_>) -> Flow {
                self.heard.fetch_add(1, Ordering::Relaxed);
                Flow::Continue
            }
            fn input_key(&self, _: &mut dyn ClientHost, _: &mut InputKeyEvent<'_>) {
                self.input_keys.fetch_add(1, Ordering::Relaxed);
            }
        }

        const FRESH: &str = "SUNRISE_KEY_PRE_REPLAY_FRESH_CASE";
        if sunrise_gameplay_common::game::test_fixtures::run_fresh_cases_with_env(
            "game::client_side::native_client_input::tests::replayed_cleanup_release_retires_agent_hold",
            FRESH,
            &["replay"],
            1,
            &[("WGPU_BACKEND", "vulkan")],
        ) {
            return;
        }
        let _gpu = sunrise_client_render::gfx::lock_test_gpu();
        let root = prepared_root(&[STREAMING_INPUTS, SERVER_INPUTS, &["gameplay-facts.json"]]);
        let heard = Arc::new(AtomicUsize::new(0));
        let input_keys = Arc::new(AtomicUsize::new(0));
        let mods = vec![ModEntry::new(
            "key_pre_spy",
            Box::new(Spy {
                heard: heard.clone(),
                input_keys: input_keys.clone(),
            }),
        )];
        mod_platform::testing::with_mods(mods.into(), || {
            with_game_role_client(root, ExecutionRole::Client, |game| {
                game.with_here(|game, lp| {
                    game.common.options.offscreen = true;
                    let (_event_loop, window) = test_window([854, 480]);
                    game.client.settings.sunrise.api =
                        sunrise_client::graphics::GraphicsApi::Vulkan;
                    let renderer = game.new_renderer(window.clone()).unwrap();
                    game.set_renderer(renderer);
                    game.client.window.0 = Some(window.clone());
                    game.client.focused = true;
                    let loop_ctl = DeferredEventLoop(Cell::new(false));
                    game.set_screen(lp, Screen::Playing);
                    game.observe_screen(lp);

                    // A replayed event, as the recording wrote it.
                    let trace_key = |seq: u64,
                                     key: &str,
                                     action: &str,
                                     cleanup: bool,
                                     raw_key: Option<&str>,
                                     retired: &[&str]| {
                        TraceEvent {
                            seq,
                            tick: seq,
                            ms: seq * 10,
                            origin: InputOrigin::User,
                            kind: TraceKind::Key {
                                key: key.to_owned(),
                                action: action.to_owned(),
                                cleanup,
                                raw_key: raw_key.map(str::to_owned),
                                retired: retired.iter().map(|name| (*name).to_owned()).collect(),
                            },
                        }
                    };

                    // An accepted replayed W press holds W as the agent's key and moves the player; the cleanup release retires it without delivering the key, and the movement stops.
                    assert!(game.replay_event(
                        lp,
                        trace_key(1, "key.keyboard.w", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(game.mapped_key_down("key.forward"));
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 1);
                    assert!(game.replay_event(
                        lp,
                        trace_key(2, "key.keyboard.w", "up", true, None, &[]),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyW));
                    assert!(!game.mapped_key_down("key.forward"));
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 1);

                    // A replayed modifier press sets the simulated modifier bit; the cleanup release resets it.
                    assert!(game.replay_event(
                        lp,
                        trace_key(3, "key.keyboard.left.shift", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::ShiftLeft));
                    assert!(game.client.modifiers.shift_key());
                    assert!(game.replay_event(
                        lp,
                        trace_key(4, "key.keyboard.left.shift", "up", true, None, &[]),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::ShiftLeft));
                    assert!(!game.client.modifiers.shift_key());
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 2);

                    // A remapped key engages the dispatch name on press and retires that same name on cleanup, never the raw one: A recorded with the raw CapsLock name holds the native mapping bound to the dispatch name, and the cleanup retires it, while the raw name's mapping never goes down.
                    game.client.mod_keys.bind([
                        ModBinding {
                            owner: "key_pre_spy",
                            id: "remap_a",
                            input: "key.keyboard.a".into(),
                            modifiers: 0,
                            context: MappingContext::Universal,
                        },
                        ModBinding {
                            owner: "key_pre_spy",
                            id: "remap_caps",
                            input: "key.keyboard.caps.lock".into(),
                            modifiers: 0,
                            context: MappingContext::Universal,
                        },
                        ModBinding {
                            owner: "key_pre_spy",
                            id: "remap_f3",
                            input: "key.keyboard.f3".into(),
                            modifiers: 0,
                            context: MappingContext::Universal,
                        },
                    ]);
                    let remap_a = game
                        .mod_key_mapping("key_pre_spy", "remap_a")
                        .expect("the remap A mapping resolves");
                    let remap_caps = game
                        .mod_key_mapping("key_pre_spy", "remap_caps")
                        .expect("the remap CapsLock mapping resolves");
                    let remap_f3 = game
                        .mod_key_mapping("key_pre_spy", "remap_f3")
                        .expect("the remap F3 mapping resolves");
                    assert!(game.replay_event(
                        lp,
                        trace_key(5, "key.keyboard.a", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::KeyA));
                    assert!(game.mod_key_mapping_is_down(remap_a).unwrap());
                    assert!(!game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            6,
                            "key.keyboard.a",
                            "up",
                            true,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::KeyA));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_a).unwrap());
                    assert!(!game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 3);

                    // A key whose active symbol changed between press and release retires the press's dispatch identity on replay: F3 pressed, then a cleanup release recorded with the raw CapsLock name, still retires F3 and never holds CapsLock.
                    assert!(game.replay_event(
                        lp,
                        trace_key(7, "key.keyboard.f3", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            8,
                            "key.keyboard.f3",
                            "up",
                            true,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 4);

                    // A hold that owns two dispatch identities retires both on replay: CapsLock pressed as F3, repeated as CapsLock, and a cleanup release carrying the second dispatch in `retired` retires F3 and CapsLock and both mappings. The trace carries the raw key on both events, so the replay takes one hold for the raw key, not one per dispatch.
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            9,
                            "key.keyboard.f3",
                            "down",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            10,
                            "key.keyboard.caps.lock",
                            "repeat",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            11,
                            "key.keyboard.f3",
                            "up",
                            true,
                            Some("key.keyboard.caps.lock"),
                            &["key.keyboard.caps.lock"],
                        ),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(!game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 6);

                    // Two raw keys resolving to F3 share the dispatch in replay too: a cleanup release of one leaves the other's F3 state alone until the last owner releases.
                    assert!(game.replay_event(
                        lp,
                        trace_key(12, "key.keyboard.f3", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 7);
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            13,
                            "key.keyboard.f3",
                            "down",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 8);
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            14,
                            "key.keyboard.f3",
                            "up",
                            true,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 8);
                    assert!(game.replay_event(
                        lp,
                        trace_key(15, "key.keyboard.f3", "up", true, None, &[]),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 8);

                    // An ordinary changed-symbol release retires the dispatch the press left in replay: CapsLock pressed as F3, repeated as CapsLock, released as CapsLock, and F3 is gone.
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            16,
                            "key.keyboard.f3",
                            "down",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 9);
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            17,
                            "key.keyboard.caps.lock",
                            "repeat",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 10);
                    assert!(game.replay_event(
                        lp,
                        trace_key(
                            18,
                            "key.keyboard.caps.lock",
                            "up",
                            false,
                            Some("key.keyboard.caps.lock"),
                            &[],
                        ),
                        &loop_ctl
                    ));
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.client.physical_keys.contains(&KeyCode::CapsLock));
                    assert!(!game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert!(!game.mod_key_mapping_is_down(remap_caps).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 11);

                    // Stopping a replay with a native mapping held retires it: a replayed down, then the reset, and the mapping is up.
                    assert!(game.replay_event(
                        lp,
                        trace_key(19, "key.keyboard.f3", "down", false, None, &[]),
                        &loop_ctl
                    ));
                    assert!(game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(input_keys.load(Ordering::Relaxed), 12);
                    game.release_replay_inputs(lp);
                    assert!(!game.client.physical_keys.contains(&KeyCode::F3));
                    assert!(!game.mod_key_mapping_is_down(remap_f3).unwrap());
                    assert_eq!(heard.load(Ordering::Relaxed), 0);
                    assert_eq!(input_keys.load(Ordering::Relaxed), 12);
                });
            });
        });
    }
}
