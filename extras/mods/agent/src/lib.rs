//! Sunrise Agent Control: built-in typed-API client mod (`sunrise_agent`).
//!
//! It owns everything that lets a player's own AI agent or a script drive the game
//! (docs/agent-control.md): the control endpoint `sunrise-ctl` connects to, the line
//! protocol (`protocol`), and the commands, each implemented on the typed mod API.
//! Switching the mod off (`mod.sunrise_agent:false` in `sunrise-mods.txt`) is the No AI
//! switch: no endpoint opens, and no code of this mod runs.
//!
//! Lines are answered once a frame in `render_frame_pre`, where the engine's `poll_control`
//! answered them. With no endpoint open that hook loads one atomic and returns.

pub mod actions;
pub mod endpoint;
pub mod events;
pub mod input;
pub mod navigation;
pub mod protocol;
pub mod reads;
pub mod record;
pub mod screenshot;
pub mod server;
pub mod session;
pub mod shortcuts;
pub mod trace;
pub mod ui;
pub mod world;

use mod_api::control::{ControlListener, ControlRequest};
use mod_api::{
    ClientChatReceivedEvent, ClientDamageEventEvent, ClientHost, ClientTickPostEvent,
    DebugKeyPressedEvent, Flow, HitHost, InputKeyEvent, InteractionKeyMappingTriggeredEvent,
    LivingDamagePostEvent, MouseButtonPreEvent, MouseScrollingEvent, Registrar,
    RegistrationContext, RenderFramePreEvent, ScreenInitPostEvent, ScreenMouseMovedPreEvent,
    ScreenshotTakenEvent,
};
use protocol::Handled;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Built-in mod identifier (matches `id` in `sunrise-mod.toml`).
pub const MOD_ID: &str = "sunrise_agent";
/// Embedded `sunrise-mod.toml`: the single source of truth for `id`, `version` and `side`
/// passed to `sunrise_mod_host::BuiltInMod`.
pub const MANIFEST_TOML: &str = include_str!("../sunrise-mod.toml");

/// Whether an endpoint is open: the per-frame fast path reads only this.
static OPEN: AtomicBool = AtomicBool::new(false);
/// The open endpoint.
static LISTENER: Mutex<Option<ControlListener>> = Mutex::new(None);
/// The game's release as `hello` reports it, captured at registration.
static RELEASE: OnceLock<String> = OnceLock::new();
/// The player's Agent Control setting (Options > Mods > Sunrise Agent Control).
static AGENT_CONTROL: OnceLock<mod_api::SettingKey> = OnceLock::new();
/// Whether the open endpoint is the one the command line asked for: the setting never closes it.
static FROM_ARGS: AtomicBool = AtomicBool::new(false);
/// Client ticks since the setting was last read.
static SETTING_AGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Follows the Agent Control setting once a second: on opens the default endpoint, off closes
/// it. An endpoint the command line opened (`--control`) stays whatever the setting says.
fn follow_setting(host: &dyn ClientHost) {
    if !SETTING_AGE
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(20)
        || FROM_ARGS.load(Ordering::Relaxed)
    {
        return;
    }
    let Some(key) = AGENT_CONTROL.get() else {
        return;
    };
    let wanted = host.setting_bool(*key).unwrap_or(false);
    if wanted == OPEN.load(Ordering::Acquire) {
        return;
    }
    if wanted {
        let path = mod_api::control::default_control_path();
        if let Err(e) = open_endpoint(&path) {
            log::error!("Sunrise: control socket {}: {e}", path.display());
        }
    } else {
        close_endpoint();
    }
}

/// Open the endpoint at `path`, replacing one already open.
pub fn open_endpoint(path: &std::path::Path) -> std::io::Result<()> {
    let listener = ControlListener::open(path)?;
    log::info!("Sunrise: control socket {}", listener.path().display());
    *LISTENER.lock().unwrap_or_else(|p| p.into_inner()) = Some(listener);
    OPEN.store(true, Ordering::Release);
    Ok(())
}

/// Close the endpoint, if one is open: its file goes and its listener stops.
pub fn close_endpoint() {
    OPEN.store(false, Ordering::Release);
    LISTENER.lock().unwrap_or_else(|p| p.into_inner()).take();
}

/// Answer one line: the first family that knows the command replies.
fn answer(host: &mut dyn ClientHost, request: ControlRequest) {
    let words = protocol::words(&request.line);
    if words.is_empty() {
        return;
    }
    // A command that answers later keeps this line's reply channel; the input it makes is
    // the agent's.
    events::set_current_reply(Some(request.reply.clone()));
    trace::note_line(&request.line);
    let handled: Result<Handled, String> = match words[0] {
        "hello" => Ok(Handled::Reply(protocol::hello(
            RELEASE.get().map_or("", String::as_str),
        ))),
        _ => trace::agent_scope(|| families(host, &words)),
    };
    events::set_current_reply(None);
    let line = match handled {
        Ok(Handled::Reply(value)) => value.to_string(),
        Ok(Handled::Deferred) => return,
        Ok(Handled::No) => protocol::error_line(&format!("unknown command {}", words[0])),
        Err(message) => protocol::error_line(&message),
    };
    request.reply.send(line);
}

/// The command families in the order the engine tried them; the first that knows the line
/// answers it.
type Family = fn(&mut dyn ClientHost, &[&str]) -> Result<Handled, String>;

/// Each command family, in the order lines are offered to them.
const FAMILIES: &[Family] = &[
    ui::command,
    actions::command,
    input::command,
    world::command,
    reads::command,
    screenshot::command,
    events::command,
    trace::command,
    record::command,
    session::command,
    server::command,
];

fn families(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    for family in FAMILIES {
        match family(host, words)? {
            Handled::No => {}
            handled => return Ok(handled),
        }
    }
    Ok(Handled::No)
}

/// Whether a client is on the endpoint now.
fn connected() -> bool {
    OPEN.load(Ordering::Acquire)
        && LISTENER
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|l| l.clients() > 0)
}

/// Every line received since the last frame, oldest first.
fn drain(host: &mut dyn ClientHost) {
    if !OPEN.load(Ordering::Acquire) {
        return;
    }
    // A turn feeds its motion; widget commands held for a drawn frame run.
    actions::frame(host);
    ui::frame(host);
    loop {
        // The lock is released before answering: a command may close the endpoint.
        let next = LISTENER
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(ControlListener::try_recv);
        let Some(request) = next else {
            return;
        };
        answer(host, request);
    }
}

/// The `sunrise_agent` built-in mod's hooks.
#[derive(Default)]
pub struct Agent;

#[mod_api::sunrise_mod]
impl mod_api::Hooks for Agent {
    fn register(&self, registrar: &mut dyn Registrar, context: &RegistrationContext) {
        let _ = RELEASE.set(context.sunrise_version().to_owned());
        server::register(registrar);
        shortcuts::register(registrar);
        match registrar.register_setting(
            mod_api::SettingSpec::toggle("agent_control", "sunrise_agent.agent_control", false)
                .tooltip("sunrise_agent.agent_control.tooltip"),
        ) {
            Ok(key) => {
                let _ = AGENT_CONTROL.set(key);
            }
            Err(e) => log::error!("Sunrise: the Agent Control setting did not register: {e:?}"),
        }
        // A game started for an agent listens from now on, before the loading window.
        let base = std::env::current_dir().unwrap_or_default();
        if let Some(path) = endpoint::from_args(
            context.program_args(),
            &base,
            mod_api::control::default_control_path(),
        ) {
            match open_endpoint(&path) {
                Ok(()) => FROM_ARGS.store(true, Ordering::Relaxed),
                Err(e) => log::error!("Sunrise: control socket {}: {e}", path.display()),
            }
        }
    }

    fn render_frame_pre(&self, host: &mut dyn ClientHost, _event: &mut RenderFramePreEvent) {
        drain(host);
    }

    fn client_tick_post(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPostEvent) {
        follow_setting(host);
        let connected = connected();
        server::agent_connected(connected);
        // Events are compared while the endpoint is open, as the engine compared them: a
        // `sunrise-ctl` command connects only for its own line.
        events::client_tick_post(host, OPEN.load(Ordering::Acquire));
        record::client_tick_post(host);
        server::client_tick();
        // The running task, turn and drops advance.
        if OPEN.load(Ordering::Acquire) {
            actions::tick(host);
        }
    }

    fn client_damage_event(&self, host: &dyn ClientHost, event: &mut ClientDamageEventEvent<'_>) {
        events::note_damage(host, event.entity, event.damage_type, event.cause);
    }

    fn client_chat_received(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ClientChatReceivedEvent<'_>,
    ) -> Flow {
        events::note_chat(&host.text_string(&*event.message));
        Flow::Continue
    }

    fn debug_key_pressed(
        &self,
        host: &mut dyn ClientHost,
        event: &mut DebugKeyPressedEvent<'_>,
    ) -> Flow {
        if shortcuts::debug_key(host, event.key) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn input_key(&self, _host: &mut dyn ClientHost, event: &mut InputKeyEvent<'_>) {
        trace::input_key(event.key, event.action, connected());
    }

    fn mouse_button_pre(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut MouseButtonPreEvent,
    ) -> Flow {
        trace::mouse_button_event(event.button, event.pressed, connected());
        Flow::Continue
    }

    fn mouse_scrolling(&self, _host: &mut dyn ClientHost, event: &mut MouseScrollingEvent) -> Flow {
        trace::scroll(event.scroll[0], event.scroll[1], connected());
        Flow::Continue
    }

    fn screenshot_taken(&self, _host: &mut dyn ClientHost, event: &mut ScreenshotTakenEvent) {
        screenshot::taken(event.ticket, event.result);
    }

    fn screen_init_post(&self, _host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
        ui::screen_init_post(event.screen.rect);
    }

    fn screen_mouse_moved_pre(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut ScreenMouseMovedPreEvent<'_>,
    ) -> Flow {
        trace::cursor(
            f64::from(event.delta[0]),
            f64::from(event.delta[1]),
            connected(),
        );
        Flow::Continue
    }

    fn interaction_key_mapping_triggered(
        &self,
        host: &mut dyn ClientHost,
        event: &mut InteractionKeyMappingTriggeredEvent,
    ) -> Flow {
        if actions::on_interaction_triggered(host, event.key, event.attempt) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn world_saved(
        &self,
        host: &mut dyn mod_api::ServerHost,
        event: &mut mod_api::WorldSavedEvent,
    ) {
        server::world_saved(host, event.wait);
    }

    fn living_damage_post(&self, _host: &mut dyn HitHost, event: &mut LivingDamagePostEvent<'_>) {
        server::living_damage_post(event.entity, event.kind, event.source, event.container);
    }
}

/// The factory `sunrise_mod_host::BuiltInMod` calls when the mod is on.
pub fn mod_hooks() -> Box<dyn mod_api::Hooks> {
    hooks()
}
