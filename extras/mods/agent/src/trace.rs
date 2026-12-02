//! Who caused an input event: a person at the keyboard (`user`) or an agent on the control
//! endpoint (`agent`). Agents read this with `input-log` and the `input` section of `state` and
//! `status`, so a script can tell that a person took over instead of mistaking their keystrokes
//! for its own. A `user-input` event also lands in `events` (and so in
//! `wait-for event user-input`) when a person steps in while an agent was driving.
//!
//! The mod hears the person through the input hooks (`input_key`, `mouse_button_pre`,
//! `mouse_scrolling`, the screen pointer moves) and tags its own injections as the agent's: what
//! it injects while answering a line, or inside [`agent_scope`], is not heard as a person, and
//! the line itself is recorded instead.
//!
//! The events are also what a repro recording writes to `inputs.jsonl` (record.rs).
use mod_api::KeyAction;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] =
    &["input-log [--since SEQ] [--limit N] [--origin user|agent]  recent input and who caused it"];

/// Input events kept for `input-log`.
const KEPT: usize = 512;
/// A person's input this soon after an agent command is an intrusion.
const INTRUSION_GAP: Duration = Duration::from_secs(5);
/// At most one `user-input` event per this long, so holding a key does not flood.
const INTRUSION_QUIET: Duration = Duration::from_secs(2);

/// Who caused an input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    /// The window's own events: someone at this computer's keyboard or mouse.
    User,
    /// The control endpoint: `sunrise-ctl`, an MCP client, or a script.
    Agent,
}

impl InputOrigin {
    pub fn name(self) -> &'static str {
        match self {
            InputOrigin::User => "user",
            InputOrigin::Agent => "agent",
        }
    }
    fn index(self) -> usize {
        match self {
            InputOrigin::User => 0,
            InputOrigin::Agent => 1,
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "user" => Some(InputOrigin::User),
            "agent" => Some(InputOrigin::Agent),
            _ => None,
        }
    }
}

/// One input event, as `input-log` shows it and the recording writes it.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceEvent {
    pub seq: u64,
    pub tick: u64,
    /// Milliseconds since the first event this run; the clock a replay keeps.
    pub ms: u64,
    pub origin: InputOrigin,
    pub kind: TraceKind,
}

/// What was pressed, clicked or typed. Key and button names are the game's own
/// (`key.keyboard.w`, `key.mouse.left`), so a recording can feed them back.
#[derive(Clone, Debug, PartialEq)]
pub enum TraceKind {
    Key {
        key: String,
        /// `down`, `up` or `repeat` (the system's auto-repeat).
        action: String,
    },
    Mouse {
        button: String,
        action: String,
    },
    Wheel {
        x: f64,
        y: f64,
        /// The window gave lines (a notched wheel) rather than pixels.
        lines: bool,
    },
    /// GUI clicks replay at this pointer position.
    Cursor {
        x: f64,
        y: f64,
    },
    /// Relative mouse motion, which turns the view.
    Motion {
        x: f64,
        y: f64,
    },
    Pad {
        button: String,
        action: String,
    },
    /// A control line: `key`, `mouse`, `goto`, anything an agent ran.
    Command {
        line: String,
    },
}

impl TraceKind {
    pub fn name(&self) -> &'static str {
        match self {
            TraceKind::Key { .. } => "key",
            TraceKind::Mouse { .. } => "mouse",
            TraceKind::Wheel { .. } => "wheel",
            TraceKind::Cursor { .. } => "cursor",
            TraceKind::Motion { .. } => "motion",
            TraceKind::Pad { .. } => "pad",
            TraceKind::Command { .. } => "command",
        }
    }
}

impl TraceEvent {
    /// The event as one JSON object: `seq`, `tick`, `ms`, `origin`, `kind` and the kind's fields,
    /// the `sunrise-repro/1` inputs line.
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "seq": self.seq,
            "tick": self.tick,
            "ms": self.ms,
            "origin": self.origin.name(),
            "kind": self.kind.name(),
        });
        let fields = match &self.kind {
            TraceKind::Key { key, action } => json!({ "key": key, "action": action }),
            TraceKind::Mouse { button, action } | TraceKind::Pad { button, action } => {
                json!({ "button": button, "action": action })
            }
            TraceKind::Wheel { x, y, lines } => json!({ "x": x, "y": y, "lines": lines }),
            TraceKind::Cursor { x, y } | TraceKind::Motion { x, y } => json!({ "x": x, "y": y }),
            TraceKind::Command { line } => json!({ "line": line }),
        };
        if let (Some(out), Value::Object(fields)) = (out.as_object_mut(), fields) {
            out.extend(fields);
        }
        out
    }

    /// An inputs line read back. A line the engine wrote with origin `game` replays as the
    /// user's; a cursor line's coordinate space, which only the engine's window had, is ignored.
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let number = |key: &str| value.get(key).and_then(Value::as_f64);
        let origin = match value.get("origin")?.as_str()? {
            "agent" => InputOrigin::Agent,
            "user" | "game" => InputOrigin::User,
            _ => return None,
        };
        let kind = match value.get("kind")?.as_str()? {
            "key" => TraceKind::Key {
                key: text("key")?,
                action: text("action")?,
            },
            "mouse" => TraceKind::Mouse {
                button: text("button")?,
                action: text("action")?,
            },
            "wheel" => TraceKind::Wheel {
                x: number("x")?,
                y: number("y")?,
                lines: value.get("lines")?.as_bool()?,
            },
            "cursor" => TraceKind::Cursor {
                x: number("x")?,
                y: number("y")?,
            },
            "motion" => TraceKind::Motion {
                x: number("x")?,
                y: number("y")?,
            },
            "pad" => TraceKind::Pad {
                button: text("button")?,
                action: text("action")?,
            },
            "command" => TraceKind::Command {
                line: text("line")?,
            },
            _ => return None,
        };
        Some(TraceEvent {
            seq: value.get("seq")?.as_u64()?,
            tick: value.get("tick")?.as_u64()?,
            ms: value.get("ms").and_then(Value::as_u64).unwrap_or(0),
            origin,
            kind,
        })
    }
}

/// Commands that only read. Polling them must not flood the ring or make an agent that is
/// merely watching look like it acted.
const READ_ONLY: &[&str] = &[
    "state",
    "status",
    "events",
    "wait-for",
    "input-log",
    "record-status",
    "record-list",
    "looking-at",
    "entities",
    "block",
    "blocks",
    "light",
    "inventory",
    "screen",
    "menu",
    "messages",
    "worlds",
    "servers",
    "options-get",
    "stats",
    "logs",
    "ui",
];

/// Commands that steer the session rather than the game: recording them as input would put
/// `record-stop` in a replay it must not run.
const SESSION: &[&str] = &[
    "record-start",
    "record-stop",
    "record-replay",
    "repro-export",
    "quit",
    "launch",
    "mcp",
    "bench",
    "sleep",
];

/// Lines whose arguments can carry someone's data: the trace keeps the command name and drops
/// the rest.
const PRIVATE_ARGUMENTS: &[&str] = &[
    "chat", "command", "type", "signedit", "connect", "book", "publish",
];

/// Whether `line` only reads.
pub fn is_read_only(line: &str) -> bool {
    line.split_whitespace()
        .next()
        .is_some_and(|name| READ_ONLY.contains(&name))
}

/// Whether `line` steers the session, not the game.
pub fn is_session_command(line: &str) -> bool {
    line.split_whitespace()
        .next()
        .is_some_and(|name| SESSION.contains(&name))
}

/// The line as the trace keeps it: a command whose arguments are private loses them
/// (`chat <redacted>`).
pub fn redact_command(line: &str) -> String {
    match line.split_whitespace().next() {
        Some(name) if PRIVATE_ARGUMENTS.contains(&name) => format!("{name} <redacted>"),
        _ => line.to_owned(),
    }
}

/// The recent input, the counters and the recording's line writer.
#[derive(Default)]
pub struct InputTrace {
    seq: u64,
    log: VecDeque<TraceEvent>,
    counts: [u64; 2],
    last: Option<InputOrigin>,
    last_user: Option<Instant>,
    last_agent: Option<Instant>,
    /// The person's events since the last agent command.
    user_since_agent: u64,
    quiet_until: Option<Instant>,
    /// The first event's wall clock.
    started: Option<Instant>,
    /// The recording's `inputs.jsonl` writer; `None` when nothing records.
    writer: Option<Sender<String>>,
    written: u64,
    /// A replay feeds events back: they are not new input and are not recorded.
    suppress: bool,
}

impl InputTrace {
    /// Record one event; whether it is a person intruding on an agent's run.
    /// `agent_active`: an agent is watching or waiting, not only recently heard.
    pub fn record(
        &mut self,
        tick: u64,
        origin: InputOrigin,
        kind: TraceKind,
        agent_active: bool,
    ) -> bool {
        if self.suppress {
            return false;
        }
        let now = Instant::now();
        let started = *self.started.get_or_insert(now);
        let ms = now.duration_since(started).as_millis() as u64;

        let intrusion = origin == InputOrigin::User
            && (agent_active
                || self
                    .last_agent
                    .is_some_and(|t| now.duration_since(t) < INTRUSION_GAP))
            && self.quiet_until.is_none_or(|t| now >= t);
        if intrusion {
            self.quiet_until = Some(now + INTRUSION_QUIET);
        }

        self.seq += 1;
        let event = TraceEvent {
            seq: self.seq,
            tick,
            ms,
            origin,
            kind,
        };
        if let Some(writer) = &self.writer {
            if writer.send(event.to_json().to_string()).is_err() {
                self.writer = None;
                log::warn!("Sunrise: input trace stopped: its writer is gone");
            } else {
                self.written += 1;
            }
        }
        if self.log.len() == KEPT {
            self.log.pop_front();
        }
        self.log.push_back(event);
        self.counts[origin.index()] += 1;
        self.last = Some(origin);
        match origin {
            InputOrigin::User => {
                self.last_user = Some(now);
                self.user_since_agent += 1;
            }
            InputOrigin::Agent => {
                self.last_agent = Some(now);
                self.user_since_agent = 0;
            }
        }
        intrusion
    }

    /// An agent line that is not input (a poll, a wait): it still means an agent is watching,
    /// so a person's next key is an intrusion.
    pub fn agent_activity(&mut self) {
        if self.suppress {
            return;
        }
        self.last_agent = Some(Instant::now());
        self.user_since_agent = 0;
    }

    /// The trace part of the `input` section of `state` and `status`.
    pub fn summary(&self) -> Value {
        json!({
            "last_origin": self.last.map(InputOrigin::name),
            "counts": {
                "user": self.counts[InputOrigin::User.index()],
                "agent": self.counts[InputOrigin::Agent.index()],
            },
            "user_since_agent": self.user_since_agent,
            "last_user_age_s": self
                .last_user
                .map(|t| (t.elapsed().as_secs_f64() * 10.0).round() / 10.0),
            "events": self.seq,
        })
    }

    /// Start writing the events to a recording.
    pub fn start_file(&mut self, writer: Sender<String>) {
        self.writer = Some(writer);
        self.written = 0;
    }
    /// Stop writing; how many events the recording received.
    pub fn stop_file(&mut self) -> u64 {
        self.writer = None;
        std::mem::take(&mut self.written)
    }
    /// How many events this run has seen.
    pub fn events(&self) -> u64 {
        self.seq
    }
    /// A replay's own events are not new input.
    pub fn set_suppress(&mut self, suppress: bool) {
        self.suppress = suppress;
    }

    /// `input-log`.
    pub fn command(&self, words: &[&str]) -> Result<Value, String> {
        let mut since = 0;
        let mut limit = usize::MAX;
        let mut origin = None;
        let mut i = 1;
        while i < words.len() {
            let value = words
                .get(i + 1)
                .ok_or_else(|| format!("{} takes a value", words[i]))?;
            match words[i] {
                "--since" => since = value.parse().map_err(|_| "--since takes a number")?,
                "--limit" => limit = value.parse().map_err(|_| "--limit takes a number")?,
                "--origin" => {
                    origin = Some(InputOrigin::parse(value).ok_or("--origin takes user or agent")?)
                }
                other => return Err(format!("input-log: unknown argument {other}")),
            }
            i += 2;
        }
        let mut events: Vec<&TraceEvent> = self
            .log
            .iter()
            .filter(|e| e.seq > since && origin.is_none_or(|o| e.origin == o))
            .collect();
        if events.len() > limit {
            events.drain(..events.len() - limit);
        }
        Ok(json!({
            "events": events.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
            "last": self.seq,
            "input": self.summary(),
        }))
    }
}

static TRACE: Mutex<Option<InputTrace>> = Mutex::new(None);
/// How deep the mod is in its own injections: input heard meanwhile is the agent's.
static AGENT_DEPTH: AtomicU32 = AtomicU32::new(0);

/// The trace, made on first use.
pub fn with<R>(f: impl FnOnce(&mut InputTrace) -> R) -> R {
    let mut guard: MutexGuard<'_, Option<InputTrace>> =
        TRACE.lock().unwrap_or_else(|p| p.into_inner());
    f(guard.get_or_insert_with(InputTrace::default))
}

/// Run `f` as the agent: input the mod injects in it (a task's keys on a later tick) is not
/// heard as a person's.
pub fn agent_scope<R>(f: impl FnOnce() -> R) -> R {
    AGENT_DEPTH.fetch_add(1, Ordering::AcqRel);
    let out = f();
    AGENT_DEPTH.fetch_sub(1, Ordering::AcqRel);
    out
}

/// An agent's line, before it is answered: input unless it only reads, which still counts as the
/// agent watching. The dispatcher answers the line inside [`agent_scope`].
pub fn note_line(line: &str) {
    if is_read_only(line) || is_session_command(line) {
        with(InputTrace::agent_activity);
        return;
    }
    let kind = TraceKind::Command {
        line: redact_command(line),
    };
    with(|t| t.record(crate::events::ticks(), InputOrigin::Agent, kind, true));
}

/// Whether anything reads the trace: an agent on the endpoint (`connected`) or a recording.
fn tracing(connected: bool) -> bool {
    connected || crate::record::active()
}

/// A person's input, from an input hook: recorded, and a `user-input` event when it intrudes on
/// an agent's run. Nothing happens while nothing reads the trace, or while the mod injects.
pub fn note_user(kind: TraceKind, connected: bool) {
    if !tracing(connected) || AGENT_DEPTH.load(Ordering::Acquire) > 0 {
        return;
    }
    let name = kind.name();
    // An agent waiting on a wait, or a client still connected, is watching even when its last
    // line was minutes ago.
    let active = connected || crate::events::has_waits();
    if with(|t| t.record(crate::events::ticks(), InputOrigin::User, kind, active)) {
        crate::events::note(json!({ "event": "user-input", "input": name }));
        log::info!(
            "Sunrise: {name} input from a person while an agent was driving (input-log has the run)"
        );
    }
}

/// `input_key`: a key event of the window's.
pub fn input_key(key: &str, action: KeyAction, connected: bool) {
    let action = match action {
        KeyAction::Release => "up",
        KeyAction::Press => "down",
        KeyAction::Repeat => "repeat",
    };
    note_user(
        TraceKind::Key {
            key: key.to_owned(),
            action: action.to_owned(),
        },
        connected,
    );
}

/// The game's name of a GLFW mouse button.
pub fn mouse_name(button: i32) -> String {
    match button {
        0 => "key.mouse.left".into(),
        1 => "key.mouse.right".into(),
        2 => "key.mouse.middle".into(),
        n => format!("key.mouse.{}", n + 1),
    }
}

/// The GLFW index of a mouse button the game names.
pub fn mouse_button(name: &str) -> Option<i32> {
    match name {
        "key.mouse.left" => Some(0),
        "key.mouse.right" => Some(1),
        "key.mouse.middle" => Some(2),
        other => other
            .strip_prefix("key.mouse.")
            .and_then(|n| n.parse::<i32>().ok())
            .filter(|n| *n >= 4)
            .map(|n| n - 1),
    }
}

/// `mouse_button_pre`: a mouse button of the window's.
pub fn mouse_button_event(button: i32, pressed: bool, connected: bool) {
    note_user(
        TraceKind::Mouse {
            button: mouse_name(button),
            action: if pressed { "down" } else { "up" }.to_owned(),
        },
        connected,
    );
}

/// `mouse_scrolling`: the wheel, in lines.
pub fn scroll(x: f64, y: f64, connected: bool) {
    note_user(TraceKind::Wheel { x, y, lines: true }, connected);
}

/// A screen's pointer move (`screen_mouse_moved_pre`): where a GUI click lands.
pub fn cursor(x: f64, y: f64, connected: bool) {
    note_user(TraceKind::Cursor { x, y }, connected);
}

/// The trace part of the `input` section (see `record::input_section` for the whole).
pub fn summary() -> Value {
    with(|t| t.summary())
}

/// `input-log`; `Handled::No` for any other.
pub fn command(
    _host: &mut dyn mod_api::ClientHost,
    words: &[&str],
) -> Result<crate::protocol::Handled, String> {
    if words[0] != "input-log" {
        return Ok(crate::protocol::Handled::No);
    }
    with(|t| t.command(words)).map(crate::protocol::Handled::Reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> TraceKind {
        TraceKind::Key {
            key: name.to_owned(),
            action: "down".to_owned(),
        }
    }

    #[test]
    fn a_recorded_cursor_line_reads_back_at_its_position() {
        let event = TraceEvent {
            seq: 1,
            tick: 2,
            ms: 3,
            origin: InputOrigin::User,
            kind: TraceKind::Cursor { x: 30.0, y: 35.5 },
        };
        let line = event.to_json().to_string();
        let back = TraceEvent::from_json(&serde_json::from_str(&line).unwrap()).unwrap();
        assert_eq!(back, event);
        // The engine's lines carried the window's coordinate space too: it is ignored.
        let engine: Value = serde_json::from_str(
            r#"{"seq":4,"tick":4,"ms":30,"origin":"user","kind":"cursor","x":1.5,"y":2.5,"space":{"kind":"wayland"}}"#,
        )
        .unwrap();
        assert_eq!(
            TraceEvent::from_json(&engine).unwrap().kind,
            TraceKind::Cursor { x: 1.5, y: 2.5 }
        );
    }

    #[test]
    fn origins_round_trip() {
        for origin in [InputOrigin::User, InputOrigin::Agent] {
            assert_eq!(InputOrigin::parse(origin.name()), Some(origin));
        }
        assert_eq!(InputOrigin::parse("nobody"), None);
        assert_eq!(InputOrigin::parse("game"), None);
    }

    #[test]
    fn the_ring_keeps_the_newest_and_counts_every_origin() {
        let mut trace = InputTrace::default();
        for i in 0..=(KEPT as u64 + 10) {
            trace.record(i, InputOrigin::User, key("key.keyboard.w"), false);
        }
        assert_eq!(trace.log.len(), KEPT);
        assert_eq!(trace.seq, KEPT as u64 + 11);
        assert_eq!(trace.log.front().unwrap().seq, 12);
        assert_eq!(trace.counts[InputOrigin::User.index()], KEPT as u64 + 11);
    }

    #[test]
    fn a_person_after_an_agent_is_an_intrusion_once() {
        let mut trace = InputTrace::default();
        trace.record(1, InputOrigin::Agent, key("key.keyboard.w"), false);
        assert!(trace.record(2, InputOrigin::User, key("key.keyboard.a"), false));
        // The quiet period keeps a held key from flooding the event log.
        assert!(!trace.record(3, InputOrigin::User, key("key.keyboard.a"), false));
        assert_eq!(trace.user_since_agent, 2);
        // An agent command resets the count.
        trace.record(4, InputOrigin::Agent, key("key.keyboard.w"), false);
        assert_eq!(trace.user_since_agent, 0);
    }

    #[test]
    fn no_intrusion_without_an_agent() {
        let mut trace = InputTrace::default();
        assert!(!trace.record(1, InputOrigin::User, key("key.keyboard.w"), false));
        // An agent's own input is never a person's.
        assert!(!trace.record(2, InputOrigin::Agent, key("key"), false));
    }

    #[test]
    fn input_log_filters_since_origin_and_limit() {
        let mut trace = InputTrace::default();
        for (i, origin) in [
            InputOrigin::Agent,
            InputOrigin::User,
            InputOrigin::Agent,
            InputOrigin::User,
        ]
        .into_iter()
        .enumerate()
        {
            trace.record(i as u64, origin, key("key.keyboard.w"), false);
        }
        let all = trace.command(&["input-log"]).unwrap();
        assert_eq!(all["events"].as_array().unwrap().len(), 4);
        assert_eq!(all["last"], 4);

        let users = trace.command(&["input-log", "--origin", "user"]).unwrap();
        assert_eq!(users["events"].as_array().unwrap().len(), 2);
        assert!(
            users["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["origin"] == "user")
        );

        let newest = trace
            .command(&["input-log", "--since", "2", "--limit", "1"])
            .unwrap();
        let events = newest["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["seq"], 4);
        assert!(trace.command(&["input-log", "--origin", "game"]).is_err());
    }

    #[test]
    fn the_recording_writer_gets_one_json_line_per_event() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut trace = InputTrace::default();
        trace.start_file(tx);
        trace.record(7, InputOrigin::User, key("key.keyboard.w"), false);
        trace.record(8, InputOrigin::Agent, key("key.keyboard.s"), false);
        assert_eq!(trace.stop_file(), 2);
        let lines: Vec<String> = rx.try_iter().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(first["tick"], 7);
        assert_eq!(first["origin"], "user");
        assert_eq!(first["kind"], "key");
        assert_eq!(first["key"], "key.keyboard.w");
    }

    #[test]
    fn private_arguments_are_dropped() {
        assert_eq!(redact_command("chat /login hunter2"), "chat <redacted>");
        assert_eq!(
            redact_command("connect friend:ABCD-1234"),
            "connect <redacted>"
        );
        assert_eq!(
            redact_command("key key.keyboard.w down"),
            "key key.keyboard.w down"
        );
    }

    #[test]
    fn polls_are_read_only() {
        for line in [
            "state",
            "wait-for event death",
            "record-status",
            "input-log --origin user",
            "ui",
        ] {
            assert!(is_read_only(line), "{line}");
        }
        for line in ["key w down", "record-start x", "mouse left click"] {
            assert!(!is_read_only(line), "{line}");
        }
    }

    #[test]
    fn session_commands_are_not_input() {
        for line in [
            "record-start x",
            "record-stop --export",
            "record-replay x",
            "repro-export x",
            "quit",
        ] {
            assert!(is_session_command(line), "{line}");
        }
        assert!(!is_session_command("key w down"));
    }

    #[test]
    fn an_agent_still_watching_makes_a_later_person_an_intrusion() {
        let mut trace = InputTrace::default();
        trace.record(1, InputOrigin::Agent, key("key"), false);
        // The agent is waiting on a task or a wait: no five-second window.
        assert!(trace.record(2, InputOrigin::User, key("key.keyboard.a"), true));
    }

    #[test]
    fn a_suppressed_replay_records_nothing() {
        let mut trace = InputTrace::default();
        trace.set_suppress(true);
        assert!(!trace.record(1, InputOrigin::User, key("key.keyboard.w"), false));
        assert_eq!(trace.seq, 0);
        assert!(trace.summary()["last_origin"].is_null());
    }

    #[test]
    fn mouse_buttons_keep_the_games_names() {
        for button in [0, 1, 2, 3, 4, 7] {
            assert_eq!(mouse_button(&mouse_name(button)), Some(button));
        }
        assert_eq!(mouse_name(3), "key.mouse.4");
        assert_eq!(mouse_button("key.mouse.wheel"), None);
    }
}
