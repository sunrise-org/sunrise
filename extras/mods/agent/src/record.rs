//! Repro recordings (docs/agent-control.md): a session's input, tick-stamped state and (single
//! player) a copy of the world, so a bug report can carry a reproducible run.
//! `record-start`/`record-stop` write it, `repro-export` zips it with the logs and crash report,
//! and `record-replay` loads the world and feeds the inputs back, best effort.
//!
//! The recording format (`sunrise-repro/1`):
//!
//! ```text
//! recordings/<stamp>-<name>/
//!   session.json          format, mode, world, ticks, counts
//!   inputs.jsonl          one trace event a line (trace.rs)
//!   state.jsonl           the `state` reply every second, `entities` every ten
//!   events.jsonl          the agent event log (screens, chat, deaths, items)
//!   world/                single player only: the world when it started
//!   README.txt
//! ```
//!
//! The world copy is the integrated server's `save-all`, then a copy of its folder from the mod's
//! own thread. The state and entity keyframes are the `state` and `entities` replies, read
//! through the mod's own dispatcher; a replay feeds the recorded agent lines back through it too.
use crate::protocol::Handled;
use crate::server::{self, Pending, Where};
use crate::trace::{self, TraceEvent, TraceKind};
use mod_api::control::ControlReply;
use mod_api::{ClientHost, OpenWorld};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "record-start [NAME] [--no-world]  record input, state and the world for a bug repro",
    "record-stop [--export]            stop the recording (and write the repro zip)",
    "record-status                     the running recording and replay, if any",
    "record-list                       the recordings and bundles on disk",
    "record-replay NAME [--stop] [--in-place] [--keep-world] [--timeout S]  replay a recording, best effort",
    "repro-export [NAME] [PATH] [--no-world]  zip a recording with the logs, crash report and status",
];

/// What `session.json` says this is.
pub const FORMAT: &str = "sunrise-repro/1";
/// A keyframe every second: replay's state oracle.
const KEYFRAME_TICKS: u64 = 20;
/// Entities every ten seconds: bigger, so rarer.
const ENTITIES_TICKS: u64 = 200;
/// A recording stops itself at this many input events.
const MAX_INPUT_EVENTS: u64 = 1_000_000;
/// A recording stops itself after this long (two hours).
const MAX_RECORDING_SECS: u64 = 2 * 60 * 60;
/// How long a replay may take by default.
const REPLAY_TIMEOUT_SECS: u64 = 300;
/// Recordings and bundles kept; the oldest beyond these are pruned.
const KEPT_RECORDINGS: usize = 10;

/// What a replay may run. Bundles travel between machines, so a recording is not allowed to run
/// world, network or account commands on someone else's game: only the input and movement lines
/// a repro needs.
pub const REPLAY_COMMANDS: &[&str] = &[
    "attack",
    "click",
    "click-at",
    "click-button",
    "click-slot",
    "close",
    "drag-at",
    "drop",
    "goto",
    "hold",
    "interact",
    "jump",
    "key",
    "look",
    "look-at",
    "mouse",
    "mouse-move",
    "move",
    "open-inventory",
    "release",
    "respawn",
    "scroll",
    "scroll-at",
    "select",
    "stop",
    "tp",
    "turn",
    "use-item",
    "wait",
];

struct Recording {
    name: String,
    dir: PathBuf,
    start_tick: u64,
    started: Instant,
    /// Wall clock, for the crash report's freshness.
    started_at: SystemTime,
    /// The trace's count when the recording started: the inputs in this run.
    input_base: u64,
    /// The player and world state when it started: a replay returns the player there.
    start: Value,
    mode: &'static str,
    world: Option<String>,
    inputs: Option<thread::JoinHandle<()>>,
    events: Option<Sender<String>>,
    events_joined: Option<thread::JoinHandle<()>>,
    states: Option<Sender<String>>,
    states_joined: Option<thread::JoinHandle<()>>,
    inputs_written: u64,
    events_written: u64,
    states_written: u64,
    /// The world copy under way: its outcome, the reply waiting on it and the reply's value.
    copy: Option<(Receiver<Result<(), String>>, ControlReply, Value)>,
}

struct Replay {
    name: String,
    /// The recording's first tick, which becomes the replay's first tick.
    base_tick: u64,
    start_tick: u64,
    /// The replay's last tick: the recording's span, not just its last input.
    end_at: u64,
    deadline: Instant,
    events: Vec<TraceEvent>,
    index: usize,
    sent: u64,
    skipped: u64,
    last_progress: u64,
    /// The `saves/` copy it opened, removed when it ends unless kept.
    world_folder: Option<PathBuf>,
    keep_world: bool,
}

struct PendingReplay {
    reply: ControlReply,
    name: String,
    /// The `saves/` folder to open; empty for `--in-place`.
    folder: String,
    in_place: bool,
    opened: bool,
    keep_world: bool,
    /// When the replay was asked for, not when its world finally loaded.
    deadline: Instant,
    base_tick: u64,
    end_tick: u64,
    start: Option<Value>,
    events: Vec<TraceEvent>,
}

#[derive(Default)]
struct Repro {
    recording: Option<Recording>,
    replay: Option<Replay>,
    pending: Option<PendingReplay>,
}

static REPRO: Mutex<Repro> = Mutex::new(Repro {
    recording: None,
    replay: None,
    pending: None,
});
/// Whether a recording, a replay or a waiting replay runs: the tick does work only then.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn repro() -> MutexGuard<'static, Repro> {
    REPRO.lock().unwrap_or_else(|p| p.into_inner())
}

fn refresh_active(r: &Repro) {
    ACTIVE.store(
        r.recording.is_some() || r.replay.is_some() || r.pending.is_some(),
        Ordering::Release,
    );
}

/// Whether a recording or a replay runs.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Whether a recording runs (a replay aside).
pub fn recording() -> bool {
    repro().recording.is_some()
}

// ---- files -----------------------------------------------------------------------

/// The game home (`--home`, else `SUNRISE_HOME`, else `sunrise` in the platform data folder):
/// the folder `logs/` is in, where the engine kept recordings and bundles too.
fn game_home(host: &dyn ClientHost) -> PathBuf {
    let logs = host.logs_dir();
    let home = logs.parent().map(Path::to_path_buf);
    home.unwrap_or(logs)
}
fn recordings_dir(host: &dyn ClientHost) -> PathBuf {
    game_home(host).join("recordings")
}
pub(crate) fn bundles_dir(host: &dyn ClientHost) -> PathBuf {
    game_home(host).join("repro")
}
fn saves_dir(host: &dyn ClientHost) -> PathBuf {
    host.instance_dir().join("saves")
}

/// Days since 1970-01-01 as a civil date (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A civil date as days since 1970-01-01 (`days_from_civil`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The UTC date and time of `time`, as `(y, m, d, hh, mm, ss)`.
fn utc(time: SystemTime) -> (i64, u32, u32, u64, u64, u64) {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil((secs / 86_400) as i64);
    let s = secs % 86_400;
    (y, m, d, s / 3600, s / 60 % 60, s % 60)
}

/// A folder stamp, `2026-11-29_08-30-00` (UTC).
fn stamp() -> String {
    let (y, m, d, hh, mm, ss) = utc(SystemTime::now());
    format!("{y:04}-{m:02}-{d:02}_{hh:02}-{mm:02}-{ss:02}")
}

/// RFC 3339 in UTC, `2026-11-29T08:30:00Z`.
fn rfc3339(time: SystemTime) -> String {
    let (y, m, d, hh, mm, ss) = utc(time);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// The time an RFC 3339 `created` names; its seconds' fraction and offset other than `Z` are
/// read as UTC.
fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<u64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let days = days_from_civil(y as i64, m as u32, d as u32);
    let secs = u64::try_from(days).ok()? * 86_400 + hh * 3600 + mm * 60 + ss;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

fn slug(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_lowercase();
    if slug.is_empty() {
        "session".into()
    } else {
        slug
    }
}

/// One buffered line writer per file, off the game thread.
fn spawn_lines(path: &Path) -> io::Result<(Sender<String>, thread::JoinHandle<()>)> {
    let file = fs::File::create(path)?;
    let (tx, rx) = mpsc::channel::<String>();
    let handle = thread::spawn(move || {
        let mut out = BufWriter::new(file);
        let mut lines = 0u64;
        for line in rx {
            if writeln!(out, "{line}").is_err() {
                break;
            }
            lines += 1;
            // A crash loses at most this many lines.
            if lines.is_multiple_of(64) && out.flush().is_err() {
                break;
            }
        }
        let _ = out.flush();
    });
    Ok((tx, handle))
}

/// Copy a world without its lock or symlinks; the recording's own snapshot.
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "session.lock" {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let to = dst.join(&name);
        if kind.is_dir() {
            copy_tree(&path, &to)?;
        } else if kind.is_file() {
            fs::copy(&path, &to)?;
        }
    }
    Ok(())
}

/// The oldest recordings or bundles beyond `max`, leaving `keep` alone.
fn prune_dir(dir: &Path, keep: Option<&Path>, max: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let ours = if path.is_dir() {
                path.join("session.json").is_file()
            } else {
                path.extension().is_some_and(|extension| extension == "zip")
            };
            if !ours || keep.is_some_and(|kept| kept == path.as_path()) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    items.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in items.into_iter().skip(max) {
        let result = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(e) = result {
            log::warn!("Sunrise: pruning {}: {e}", path.display());
        }
    }
}

fn readme() -> String {
    format!(
        "Sunrise repro recording ({FORMAT})\n\
         \n\
         inputs.jsonl   one input event a line: who caused it (user, agent),\n\
         \x20              the tick and the key/mouse event or control command.\n\
         state.jsonl    the player and world state every second (tick and full state).\n\
         events.jsonl   what happened: screens, chat, deaths, items, dimensions.\n\
         session.json   the world, mode, game version and start tick.\n\
         world/         single player: the world as it was when the recording started.\n\
         \n\
         Replay it with: sunrise-ctl record-replay <this folder's name>\n\
         or (from a zip) sunrise-ctl record-replay <the zip's name>.\n\
         Attach the zip from `repro-export` to the bug report; the export scrubs\n\
         the user name, paths, IPs, UUIDs and the world/server names it knows.\n\
         Nothing is uploaded automatically and no network traffic is recorded.\n\
         A replay only runs input commands, never world, network or account ones.\n"
    )
}

fn recording_meta(rec: &Recording, ended: bool, ticks: u64) -> Value {
    json!({
        "format": FORMAT,
        "name": rec.name,
        "created": rfc3339(rec.started_at),
        "game_version": crate::RELEASE.get(),
        "mode": rec.mode,
        "world": rec.world,
        "start_tick": rec.start_tick,
        "end_tick": ended.then_some(ticks),
        "seconds": ended.then(|| rec.started.elapsed().as_secs_f64()),
        "start": rec.start,
        "inputs": rec.inputs_written,
        "events": rec.events_written,
        "state": rec.states_written,
    })
}

/// A keyframe without the absolute recording path (it holds the user name).
fn keyframe_state(mut state: Value) -> Value {
    if let Some(recording) = state
        .pointer_mut("/input/recording")
        .and_then(Value::as_object_mut)
    {
        recording.remove("dir");
    }
    if let Some(replay) = state
        .pointer_mut("/input/replay")
        .and_then(Value::as_object_mut)
    {
        replay.remove("name");
    }
    state
}

/// A read through the mod's own dispatcher (`state`, `entities 48`, `status`); null when no
/// family answers it now.
fn read(host: &mut dyn ClientHost, words: &[&str]) -> Value {
    match crate::families(host, words) {
        Ok(Handled::Reply(value)) => value,
        Ok(Handled::Deferred | Handled::No) | Err(_) => Value::Null,
    }
}

fn send_line(sender: &Option<Sender<String>>, line: String) -> bool {
    sender.as_ref().is_some_and(|s| s.send(line).is_ok())
}

// ---- what the rest of the mod calls -----------------------------------------------

/// An agent event while recording joins `events.jsonl`.
pub fn note_event(tick: u64, event: &Value) {
    if !active() {
        return;
    }
    let mut r = repro();
    let Some(rec) = r.recording.as_mut() else {
        return;
    };
    let mut event = event.clone();
    event["tick"] = tick.into();
    if send_line(&rec.events, event.to_string()) {
        rec.events_written += 1;
    }
}

/// The recording and replay part of the `input` section of `state` and `status`.
fn summary(r: &Repro, inputs: u64) -> Value {
    json!({
        "recording": r.recording.as_ref().map(|r| json!({
            "name": r.name,
            "dir": r.dir.display().to_string(),
            "seconds": r.started.elapsed().as_secs_f64(),
            "inputs": inputs.saturating_sub(r.input_base),
            "events": r.events_written,
            "state": r.states_written,
            "mode": r.mode,
            "world": r.world,
        })),
        "replay": r.replay.as_ref().map(|r| json!({
            "name": r.name,
            "sent": r.sent,
            "skipped": r.skipped,
            "total": r.events.len(),
        })),
    })
}

/// The whole `input` section of `state` and `status`: the trace's summary (`last_origin`,
/// `counts`, `user_since_agent`, `last_user_age_s`, `events`) with `recording` and `replay`.
pub fn input_section() -> Value {
    let mut out = trace::summary();
    let inputs = trace::with(|t| t.events());
    let parts = summary(&repro(), inputs);
    out["recording"] = parts["recording"].clone();
    out["replay"] = parts["replay"].clone();
    out
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    match words[0] {
        "record-start" => record_start(host, &words[1..]),
        "record-stop" => {
            let mut export = false;
            for arg in &words[1..] {
                match *arg {
                    "--export" => export = true,
                    other => return Err(format!("record-stop: unknown argument {other}")),
                }
            }
            let reply = if export {
                Some(crate::events::current_reply()?)
            } else {
                None
            };
            match stop_recording(host, reply)? {
                Some(value) => Ok(Handled::Reply(value)),
                None => Ok(Handled::Deferred),
            }
        }
        "record-status" => {
            let inputs = trace::with(|t| t.events());
            let ticks = crate::events::ticks();
            let r = repro();
            Ok(Handled::Reply(json!({
                "recording": r.recording.as_ref().map(|r| json!({
                    "name": r.name,
                    "dir": r.dir.display().to_string(),
                    "seconds": r.started.elapsed().as_secs_f64(),
                    "start_tick": r.start_tick,
                    "ticks": ticks.saturating_sub(r.start_tick),
                    "inputs": inputs.saturating_sub(r.input_base),
                    "events": r.events_written,
                    "state": r.states_written,
                    "mode": r.mode,
                    "world": r.world,
                })),
                "replay": r.replay.as_ref().map(|r| json!({
                    "name": r.name,
                    "sent": r.sent,
                    "skipped": r.skipped,
                    "total": r.events.len(),
                })),
            })))
        }
        "record-list" => Ok(Handled::Reply(record_list(host))),
        "record-replay" => replay_command(host, &words[1..]),
        "repro-export" => export_command(host, &words[1..]),
        _ => Ok(Handled::No),
    }
}

// ---- start / stop ----------------------------------------------------------------

fn record_start(host: &mut dyn ClientHost, args: &[&str]) -> Result<Handled, String> {
    let mut name = None;
    let mut no_world = false;
    for arg in args {
        match *arg {
            "--no-world" => no_world = true,
            other if other.starts_with("--") => {
                return Err(format!("record-start: unknown flag {other}"));
            }
            other => name = Some(other.to_owned()),
        }
    }
    {
        let r = repro();
        if r.recording.is_some() {
            return Err("a recording is already running; record-stop first".into());
        }
        if r.replay.is_some() || r.pending.is_some() {
            return Err("a replay is running; record-replay --stop first".into());
        }
    }
    let mode = match server::place(host) {
        Where::Local => "local",
        Where::Remote => "remote",
        Where::Title => return Err("open a world first".into()),
    };
    let world = host
        .client_session()
        .client_server()
        .and_then(|s| s.save_folder.map(str::to_owned));
    let include_world = mode == "local" && !no_world;
    let world_root = world.as_deref().and_then(|w| host.world_folder(w));
    if include_world
        && !world_root
            .as_ref()
            .is_some_and(|root| root.join("level.dat").is_file())
    {
        return Err(format!(
            "the world's save folder {} is not on disk yet",
            world_root
                .as_ref()
                .map_or_else(|| "(unknown)".into(), |root| root.display().to_string())
        ));
    }
    let reply = if include_world {
        Some(crate::events::current_reply()?)
    } else {
        None
    };
    let name = slug(&name.unwrap_or_else(|| "session".into()));
    let dir = recordings_dir(host).join(format!("{}-{name}", stamp()));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let start_tick = crate::events::ticks();
    let start = keyframe_state(read(host, &["state"]));
    let io = |e: io::Error| e.to_string();
    let (inputs, inputs_joined) = spawn_lines(&dir.join("inputs.jsonl")).map_err(io)?;
    let (events, events_joined) = spawn_lines(&dir.join("events.jsonl")).map_err(io)?;
    let (states, states_joined) = spawn_lines(&dir.join("state.jsonl")).map_err(io)?;
    fs::write(dir.join("README.txt"), readme()).map_err(io)?;
    let input_base = trace::with(|t| {
        t.start_file(inputs);
        t.events()
    });
    let value = json!({
        "ok": true,
        "recording": name,
        "dir": dir.display().to_string(),
        "tick": start_tick,
        "world": world,
        "mode": mode,
    });
    let mut rec = Recording {
        name,
        dir: dir.clone(),
        start_tick,
        started: Instant::now(),
        started_at: SystemTime::now(),
        input_base,
        start,
        mode,
        world,
        inputs: Some(inputs_joined),
        events: Some(events),
        events_joined: Some(events_joined),
        states: Some(states),
        states_joined: Some(states_joined),
        inputs_written: 0,
        events_written: 0,
        states_written: 0,
        copy: None,
    };
    let meta = serde_json::to_vec_pretty(&recording_meta(&rec, false, start_tick))
        .map_err(|e| e.to_string())?;
    fs::write(dir.join("session.json"), meta).map_err(io)?;
    let handled = match (reply, world_root) {
        (Some(reply), Some(root)) => {
            // Save, then copy the folder off the game thread; the reply waits for the copy.
            let (done_tx, done) = mpsc::channel();
            let copy_to = dir.join("world");
            rec.copy = Some((done, reply, value));
            server::ask(
                host,
                "world-root",
                Pending::Then(Box::new(move |_, saved| match saved {
                    Ok(_) => {
                        thread::spawn(move || {
                            let result = copy_tree(&root, &copy_to)
                                .map_err(|e| format!("copying the world: {e}"));
                            let _ = done_tx.send(result);
                        });
                    }
                    Err(e) => {
                        let _ = done_tx.send(Err(e));
                    }
                })),
            )?;
            Handled::Deferred
        }
        (None, _) | (Some(_), None) => Handled::Reply(value),
    };
    let mut r = repro();
    r.recording = Some(rec);
    refresh_active(&r);
    drop(r);
    prune_dir(&recordings_dir(host), Some(&dir), KEPT_RECORDINGS);
    Ok(handled)
}

/// Stop the recording. With a reply (`--export`), its bundle is written off the game thread:
/// `None` means the reply comes later.
fn stop_recording(
    host: &mut dyn ClientHost,
    export: Option<ControlReply>,
) -> Result<Option<Value>, String> {
    let Some(mut rec) = repro().recording.take() else {
        return Err("no recording is running".into());
    };
    refresh_active(&repro());
    // A last keyframe after the last input, so a replay's end is covered.
    let tick = crate::events::ticks();
    if server::place(host) != Where::Title {
        let state = keyframe_state(read(host, &["state"]));
        let entities = read(host, &["entities", "48"]);
        if send_line(
            &rec.states,
            json!({ "tick": tick, "kind": "state", "state": state }).to_string(),
        ) {
            rec.states_written += 1;
        }
        if send_line(
            &rec.states,
            json!({ "tick": tick, "kind": "entities", "entities": entities }).to_string(),
        ) {
            rec.states_written += 1;
        }
    }
    rec.inputs_written = trace::with(trace::InputTrace::stop_file);
    drop(rec.events.take());
    drop(rec.states.take());
    for handle in [
        rec.inputs.take(),
        rec.events_joined.take(),
        rec.states_joined.take(),
    ]
    .into_iter()
    .flatten()
    {
        let _ = handle.join();
    }
    let meta = recording_meta(&rec, true, tick);
    let _ = fs::write(
        rec.dir.join("session.json"),
        serde_json::to_vec_pretty(&meta).unwrap_or_default(),
    );
    let summary = json!({
        "ok": true,
        "recording": rec.name,
        "dir": rec.dir.display().to_string(),
        "seconds": rec.started.elapsed().as_secs_f64(),
        "inputs": rec.inputs_written,
        "events": rec.events_written,
        "state": rec.states_written,
        "mode": rec.mode,
        "world": rec.world,
    });
    match export {
        Some(reply) => {
            spawn_export(
                host,
                rec.dir.clone(),
                None,
                false,
                Some(rec.started_at),
                reply,
            );
            Ok(None)
        }
        None => Ok(Some(summary)),
    }
}

// ---- list ------------------------------------------------------------------------

fn record_list(host: &dyn ClientHost) -> Value {
    let mut recordings = Vec::new();
    if let Ok(entries) = fs::read_dir(recordings_dir(host)) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let Ok(bytes) = fs::read(dir.join("session.json")) else {
                continue;
            };
            let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let field = |key: &str| meta.get(key).cloned().unwrap_or(Value::Null);
            recordings.push(json!({
                "name": field("name"),
                "dir": dir.display().to_string(),
                "mode": field("mode"),
                "world": field("world"),
                "created": field("created"),
                "inputs": field("inputs"),
                "has_world": dir.join("world").is_dir(),
            }));
        }
    }
    recordings.sort_by(|a, b| b["created"].as_str().cmp(&a["created"].as_str()));
    let mut bundles = Vec::new();
    if let Ok(entries) = fs::read_dir(bundles_dir(host)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "zip") {
                bundles.push(json!({
                    "name": path.file_stem().map(|n| n.to_string_lossy().into_owned()),
                    "path": path.display().to_string(),
                }));
            }
        }
    }
    json!({ "recordings": recordings, "bundles": bundles })
}

fn newest_recording(host: &dyn ClientHost) -> Option<PathBuf> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(recordings_dir(host)).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join("session.json").is_file() {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

/// A recording by name: an exact folder, the newest folder ending in it, or a bundle (which is
/// unpacked into `recordings/` first).
fn resolve_recording(host: &dyn ClientHost, name: &str) -> Result<PathBuf, String> {
    let recordings = recordings_dir(host);
    let exact = recordings.join(name);
    if exact.join("session.json").is_file() {
        return Ok(exact);
    }
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&recordings) {
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !path.is_dir()
                || !file_name.ends_with(&format!("-{name}"))
                || !path.join("session.json").is_file()
            {
                continue;
            }
            if let Ok(modified) = entry.metadata().and_then(|m| m.modified())
                && newest.as_ref().is_none_or(|(t, _)| modified > *t)
            {
                newest = Some((modified, path));
            }
        }
    }
    if let Some((_, path)) = newest {
        return Ok(path);
    }
    // An exported bundle: unpack it and take the folder with session.json.
    if let Ok(entries) = fs::read_dir(bundles_dir(host)) {
        let bundle = entries
            .flatten()
            .map(|e| e.path())
            .filter(|path| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .is_some_and(|n| n.contains(name) && n.ends_with(".zip"))
            })
            .last();
        if let Some(bundle) = bundle {
            let dest = recordings.join(format!("replay-{}", stamp()));
            extract_zip(&bundle, &dest)?;
            if dest.join("session.json").is_file() {
                return Ok(dest);
            }
            if let Ok(entries) = fs::read_dir(&dest) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && path.join("session.json").is_file() {
                        return Ok(path);
                    }
                }
            }
            return Err(format!(
                "the bundle {} has no session.json",
                bundle.display()
            ));
        }
    }
    Err(format!(
        "no recording or bundle named {name}; record-list lists them"
    ))
}

fn read_events(path: &Path) -> Result<Vec<TraceEvent>, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut events = Vec::new();
    let mut skipped = 0;
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line)
            .ok()
            .as_ref()
            .and_then(TraceEvent::from_json)
        {
            Some(event) => events.push(event),
            // A killed process leaves a half-written last line; one bad line must not lose a
            // whole crash recording.
            None => {
                skipped += 1;
                log::warn!(
                    "Sunrise: replay: {} line {} does not read",
                    path.display(),
                    number + 1
                );
            }
        }
    }
    if skipped > 0 {
        log::warn!("Sunrise: replay: skipped {skipped} unreadable input line(s)");
    }
    Ok(events)
}

// ---- export ----------------------------------------------------------------------

fn export_command(host: &mut dyn ClientHost, args: &[&str]) -> Result<Handled, String> {
    let mut name = None;
    let mut path = None;
    let mut no_world = false;
    for arg in args {
        match *arg {
            "--no-world" => no_world = true,
            other if other.starts_with("--") => {
                return Err(format!("repro-export: unknown flag {other}"));
            }
            other if path.is_none() && (other.contains('/') || other.ends_with(".zip")) => {
                path = Some(PathBuf::from(other));
            }
            other if name.is_none() => name = Some(other.to_owned()),
            other => return Err(format!("repro-export: unexpected {other}")),
        }
    }
    let reply = crate::events::current_reply()?;
    let running = repro().recording.as_ref().map(|r| r.started_at);
    if running.is_some() {
        // Exporting the run as it stands: stop it first so the files are closed.
        if stop_recording(host, None)?.is_none() {
            return Err("the recording could not be stopped".into());
        }
    }
    let dir = match name {
        Some(name) => resolve_recording(host, &name)?,
        None => newest_recording(host).ok_or("no recording to export yet")?,
    };
    spawn_export(host, dir, path, no_world, running, reply);
    Ok(Handled::Deferred)
}

/// Scrub the bundle's text here (the scrubber is the host's), then write the bundle off the game
/// thread and reply from there.
fn spawn_export(
    host: &mut dyn ClientHost,
    dir: PathBuf,
    dest: Option<PathBuf>,
    no_world: bool,
    started_at: Option<SystemTime>,
    reply: ControlReply,
) {
    let status = read(host, &["status"]);
    let bundles = bundles_dir(host);
    let dest = dest.unwrap_or_else(|| {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repro".into());
        bundles.join(format!("{name}.zip"))
    });
    let started_at = started_at
        .or_else(|| recording_started_at(&dir))
        .unwrap_or_else(|| SystemTime::now() - Duration::from_secs(MAX_RECORDING_SECS));
    let (logs, crashes) = (host.logs_dir(), host.crash_reports_dir());
    // Reading and scrubbing the recording, the log and a crash report can take a while for a
    // long session: all of it runs on the export's own thread, never in a frame.
    thread::spawn(move || {
        let written = bundle_texts(&dir, &logs, &crashes, &status, started_at)
            .map_err(|e| e.to_string())
            .and_then(|texts| write_bundle(&dir, &dest, &texts, no_world));
        let value = match written {
            Ok((path, bytes)) => {
                prune_dir(&bundles, Some(&path), KEPT_RECORDINGS);
                json!({ "ok": true, "path": path.display().to_string(), "bytes": bytes })
            }
            Err(e) => json!({ "error": format!("repro export failed: {e}") }),
        };
        reply.send(value.to_string());
    });
}

/// When a recording on disk started, from its `session.json`.
fn recording_started_at(dir: &Path) -> Option<SystemTime> {
    let text = fs::read_to_string(dir.join("session.json")).ok()?;
    let meta: Value = serde_json::from_str(&text).ok()?;
    parse_rfc3339(meta.get("created")?.as_str()?)
}

/// The status the bundle carries: no server address, players, name tags or clipboard (an
/// invite code lives there).
fn bundle_status(status: &Value) -> Value {
    let mut status = status.clone();
    if let Some(obj) = status.as_object_mut() {
        obj.remove("server");
        obj.remove("name_tags");
        obj.remove("sidebar");
        obj.remove("input");
        if let Some(debug) = obj.get_mut("debug").and_then(Value::as_object_mut) {
            debug.remove("clipboard");
            debug.remove("clipboard_text");
        }
    }
    status
}

/// The places and names the bundle's text must not say, beyond what the host's scrubber hides
/// itself (the user folder and name, e-mails, IPs, UUIDs): the recording folder, the world and
/// the server it was played on, and the other players' names.
fn bundle_terms(dir: &Path, status: &Value) -> Vec<String> {
    let mut terms = vec![dir.display().to_string()];
    for path in ["/server/address", "/server/name", "/input/recording/world"] {
        if let Some(value) = status.pointer(path).and_then(Value::as_str) {
            terms.push(value.to_owned());
        }
    }
    if let Some(players) = status.pointer("/server/players").and_then(Value::as_array) {
        for player in players {
            if let Some(name) = player.get("name").and_then(Value::as_str) {
                terms.push(name.to_owned());
            }
        }
    }
    // A stopped recording's status no longer carries these.
    if let Ok(text) = fs::read_to_string(dir.join("session.json"))
        && let Ok(meta) = serde_json::from_str::<Value>(&text)
    {
        for path in [
            "/world",
            "/start/world",
            "/start/server/name",
            "/start/server/address",
        ] {
            if let Some(value) = meta.pointer(path).and_then(Value::as_str) {
                terms.push(value.to_owned());
            }
        }
    }
    terms
}

/// The newest crash report of `dir` (`crash-<date>-<side>.txt`, newest by name), as the engine
/// picked it.
fn newest_crash_report(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".txt"))
        })
        .max_by_key(|p| p.file_name().map(|n| n.to_owned()))
}

/// The bundle's text entries, through the engine's report scrubber: the recording's own text
/// files, the log, a crash report from this recording and the status, as (entry name, text).
fn bundle_texts(
    dir: &Path,
    logs: &Path,
    crashes: &Path,
    status: &Value,
    started_at: SystemTime,
) -> io::Result<Vec<(String, String)>> {
    let prefix = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording".into());
    let terms = bundle_terms(dir, status);
    let terms: Vec<&str> = terms.iter().map(String::as_str).collect();
    let scrub = |text: &str| mod_api::report::scrub_for_report(text, &terms);
    let lossy = |path: &Path| -> io::Result<String> {
        Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
    };
    let mut texts = Vec::new();
    for name in [
        "session.json",
        "inputs.jsonl",
        "state.jsonl",
        "events.jsonl",
    ] {
        let Ok(text) = fs::read_to_string(dir.join(name)) else {
            continue;
        };
        texts.push((format!("{prefix}/{name}"), scrub(&text)));
    }
    let log = logs.join("latest.log");
    if log.is_file() {
        texts.push(("logs/latest.log".into(), scrub(&lossy(&log)?)));
    }
    // Only a crash from this recording is evidence for this repro.
    if let Some(crash) = newest_crash_report(crashes)
        && crash
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified >= started_at - Duration::from_secs(60))
    {
        let name = crash
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "crash.txt".into());
        texts.push((format!("crash-reports/{name}"), scrub(&lossy(&crash)?)));
    }
    let status = serde_json::to_string_pretty(&bundle_status(status)).map_err(io::Error::other)?;
    texts.push(("status.json".into(), scrub(&status)));
    Ok(texts)
}

fn unique_dest(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repro".into());
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "zip".into());
    for index in 1.. {
        let candidate = path.with_file_name(format!("{stem} ({index}).{extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// The bundle: the scrubbed `texts` (entry name, text), the README and, unless `no_world`, the
/// recording's world copy as it is (binary).
fn write_bundle(
    dir: &Path,
    dest: &Path,
    texts: &[(String, String)],
    no_world: bool,
) -> Result<(PathBuf, u64), String> {
    let prefix = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording".into());
    let dest = unique_dest(dest);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_file_name(format!(
        "{}.tmp",
        dest.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repro.zip".into())
    ));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let result = (|| -> io::Result<u64> {
        let mut zip = ZipWriter::new(file);
        for (name, text) in texts {
            zip.add(name, text.as_bytes())?;
        }
        zip.add(&format!("{prefix}/README.txt"), readme().as_bytes())?;
        // The world is binary and stays as it is.
        let world = dir.join("world");
        if !no_world && world.is_dir() {
            zip.add_tree(&world, &format!("{prefix}/world"))?;
        }
        zip.finish()
    })();
    match result {
        Ok(bytes) => {
            fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
            Ok((dest, bytes))
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e.to_string())
        }
    }
}

// ---- zip (stored entries) -----------------------------------------------------------

/// The CRC-32 (IEEE) zip takes.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A zip of stored (uncompressed) entries: what every reader opens.
struct ZipWriter<W: Write> {
    out: W,
    offset: u64,
    central: Vec<u8>,
    entries: u16,
}

fn too_big() -> io::Error {
    io::Error::other("the bundle is larger than a zip without zip64 holds (4 GiB, 65535 files)")
}

impl<W: Write> ZipWriter<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            offset: 0,
            central: Vec::new(),
            entries: 0,
        }
    }

    fn add(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let size = u32::try_from(bytes.len()).map_err(|_| too_big())?;
        let offset = u32::try_from(self.offset).map_err(|_| too_big())?;
        self.entries = self.entries.checked_add(1).ok_or_else(too_big)?;
        let crc = crc32(bytes);
        let name_len = u16::try_from(name.len()).map_err(|_| too_big())?;
        // Version 2.0, UTF-8 names (bit 11), stored, no time.
        let common = |out: &mut Vec<u8>| {
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0800u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        };
        let mut local = 0x0403_4b50u32.to_le_bytes().to_vec();
        common(&mut local);
        local.extend_from_slice(name.as_bytes());
        self.out.write_all(&local)?;
        self.out.write_all(bytes)?;
        self.offset += (local.len() + bytes.len()) as u64;

        self.central
            .extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        self.central.extend_from_slice(&20u16.to_le_bytes());
        common(&mut self.central);
        // Comment length, disk, internal and external attributes, the local header's offset.
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u32.to_le_bytes());
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        Ok(())
    }

    /// Every file under `dir`, as `prefix/...`, without symlinks or the world's lock.
    fn add_tree(&mut self, dir: &Path, prefix: &str) -> io::Result<()> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.flatten().collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let kind = entry.file_type()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_symlink() || name == "session.lock" {
                continue;
            }
            let path = format!("{prefix}/{name}");
            if kind.is_dir() {
                self.add_tree(&entry.path(), &path)?;
            } else if kind.is_file() {
                self.add(&path, &fs::read(entry.path())?)?;
            }
        }
        Ok(())
    }

    /// The central directory and its end record; the zip's size.
    fn finish(mut self) -> io::Result<u64> {
        let start = u32::try_from(self.offset).map_err(|_| too_big())?;
        let size = u32::try_from(self.central.len()).map_err(|_| too_big())?;
        self.out.write_all(&self.central)?;
        let mut end = 0x0605_4b50u32.to_le_bytes().to_vec();
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        end.extend_from_slice(&self.entries.to_le_bytes());
        end.extend_from_slice(&self.entries.to_le_bytes());
        end.extend_from_slice(&size.to_le_bytes());
        end.extend_from_slice(&start.to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        self.out.write_all(&end)?;
        self.out.flush()?;
        Ok(self.offset + u64::from(size) + end.len() as u64)
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The name of a zip entry as a path under its destination, or `None` when it would leave it.
fn enclosed(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| path.to_path_buf())
}

/// Unpack a bundle of stored entries (what `repro-export` writes) into `dest`.
fn extract_zip(path: &Path, dest: &Path) -> Result<(), String> {
    // A bundle travels between machines: cap what it may unpack.
    const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
    const MAX_ENTRIES: usize = 200_000;
    let bad = || format!("{} is not a zip this game reads", path.display());
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let tail_len = len.min(22 + 65_535);
    file.seek(SeekFrom::Start(len - tail_len))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0; tail_len as usize];
    file.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let end = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(&tail, i) == Some(0x0605_4b50))
        .ok_or_else(bad)?;
    let count = usize::from(u16_at(&tail, end + 10).ok_or_else(bad)?);
    let size = u32_at(&tail, end + 12).ok_or_else(bad)?;
    let start = u32_at(&tail, end + 16).ok_or_else(bad)?;
    if count > MAX_ENTRIES {
        return Err(format!("the bundle has more than {MAX_ENTRIES} entries"));
    }
    let mut central = vec![0; size as usize];
    file.seek(SeekFrom::Start(u64::from(start)))
        .map_err(|e| e.to_string())?;
    file.read_exact(&mut central).map_err(|e| e.to_string())?;
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let (mut at, mut total) = (0usize, 0u64);
    for _ in 0..count {
        if u32_at(&central, at) != Some(0x0201_4b50) {
            return Err(bad());
        }
        let method = u16_at(&central, at + 10).ok_or_else(bad)?;
        let packed = u32_at(&central, at + 20).ok_or_else(bad)?;
        let name_len = usize::from(u16_at(&central, at + 28).ok_or_else(bad)?);
        let extra_len = usize::from(u16_at(&central, at + 30).ok_or_else(bad)?);
        let comment_len = usize::from(u16_at(&central, at + 32).ok_or_else(bad)?);
        let local = u32_at(&central, at + 42).ok_or_else(bad)?;
        let name = central
            .get(at + 46..at + 46 + name_len)
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .ok_or_else(bad)?;
        at += 46 + name_len + extra_len + comment_len;
        let Some(relative) = enclosed(&name) else {
            continue;
        };
        let out = dest.join(relative);
        if name.ends_with('/') {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if method != 0 {
            return Err(format!(
                "{} holds compressed entries; this game unpacks only the bundles it writes",
                path.display()
            ));
        }
        let mut header = [0u8; 30];
        file.seek(SeekFrom::Start(u64::from(local)))
            .map_err(|e| e.to_string())?;
        file.read_exact(&mut header).map_err(|e| e.to_string())?;
        let skip = u64::from(u16_at(&header, 26).ok_or_else(bad)?)
            + u64::from(u16_at(&header, 28).ok_or_else(bad)?);
        file.seek(SeekFrom::Current(skip as i64))
            .map_err(|e| e.to_string())?;
        total = total.saturating_add(u64::from(packed));
        if total > MAX_BYTES {
            return Err(format!(
                "the bundle unpacks to more than {} GiB",
                MAX_BYTES / (1024 * 1024 * 1024)
            ));
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut target = fs::File::create(&out).map_err(|e| e.to_string())?;
        io::copy(&mut (&mut file).take(u64::from(packed)), &mut target)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---- replay ----------------------------------------------------------------------

fn replay_command(host: &mut dyn ClientHost, args: &[&str]) -> Result<Handled, String> {
    let mut name = None;
    let mut stop = false;
    let mut in_place = false;
    let mut keep_world = false;
    let mut timeout = REPLAY_TIMEOUT_SECS;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--stop" => stop = true,
            "--in-place" => in_place = true,
            "--keep-world" => keep_world = true,
            "--timeout" => {
                timeout = args
                    .get(i + 1)
                    .and_then(|t| t.parse().ok())
                    .ok_or("--timeout takes whole seconds")?;
                i += 1;
            }
            other if other.starts_with("--") => {
                return Err(format!("record-replay: unknown flag {other}"));
            }
            other => name = Some(other.to_owned()),
        }
        i += 1;
    }
    if stop {
        let stopped = stop_replay(host);
        if stopped {
            crate::events::note(json!({ "event": "replay", "state": "stopped" }));
        }
        return Ok(Handled::Reply(json!({ "ok": true, "stopped": stopped })));
    }
    let name = name.ok_or("record-replay NAME: a recording from record-list")?;
    {
        let r = repro();
        if r.recording.is_some() {
            return Err("a recording is running; record-stop first".into());
        }
        if r.replay.is_some() || r.pending.is_some() {
            return Err("a replay is already running; record-replay --stop first".into());
        }
    }
    let dir = resolve_recording(host, &name)?;
    let bytes = fs::read(dir.join("session.json")).map_err(|e| e.to_string())?;
    let meta: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if meta.get("mode").and_then(Value::as_str) == Some("remote") && !in_place {
        return Err(
            "this recording is a server session: replay it with --in-place in the same world"
                .into(),
        );
    }
    let events = read_events(&dir.join("inputs.jsonl"))?;
    let base_tick = meta.get("start_tick").and_then(Value::as_u64).unwrap_or(0);
    // A recording that never stopped cleanly has no end_tick: use its last input.
    let end_tick = meta
        .get("end_tick")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| events.last().map_or(base_tick, |event| event.tick))
        .max(base_tick);
    let start = meta.get("start").filter(|s| !s.is_null()).cloned();
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let reply = crate::events::current_reply()?;
    if in_place {
        if server::place(host) == Where::Title {
            return Err("--in-place needs an open world to feed the input into".into());
        }
        begin_replay(
            host,
            PendingReplay {
                reply,
                name,
                folder: String::new(),
                in_place: true,
                opened: true,
                keep_world: true,
                deadline,
                base_tick,
                end_tick,
                start,
                events,
            },
        );
        return Ok(Handled::Deferred);
    }
    let world = dir.join("world");
    if !world.is_dir() {
        return Err(
            "this recording has no world copy (it was made with --no-world or on a server)".into(),
        );
    }
    let folder = format!("{}-replay-{}", slug(&name), stamp());
    copy_tree(&world, &saves_dir(host).join(&folder)).map_err(|e| e.to_string())?;
    if server::place(host) != Where::Title {
        let _ = host.disconnect(None);
    }
    let mut r = repro();
    r.pending = Some(PendingReplay {
        reply,
        name,
        folder,
        in_place: false,
        opened: false,
        keep_world,
        deadline,
        base_tick,
        end_tick,
        start,
        events,
    });
    refresh_active(&r);
    Ok(Handled::Deferred)
}

fn discard_replay_world(host: &dyn ClientHost, pending: &PendingReplay) {
    if !pending.in_place && !pending.keep_world {
        let _ = fs::remove_dir_all(saves_dir(host).join(&pending.folder));
    }
}

fn poll_pending_replay(host: &mut dyn ClientHost) {
    let Some((in_place, opened, folder, deadline)) = repro()
        .pending
        .as_ref()
        .map(|p| (p.in_place, p.opened, p.folder.clone(), p.deadline))
    else {
        return;
    };
    let fail = |host: &mut dyn ClientHost, error: &str| {
        let mut r = repro();
        if let Some(pending) = r.pending.take() {
            refresh_active(&r);
            drop(r);
            discard_replay_world(host, &pending);
            pending.reply.send(crate::protocol::error_line(error));
        }
    };
    if Instant::now() >= deadline {
        fail(host, "the replay's world did not load in time");
        return;
    }
    if !in_place {
        if !opened {
            if server::place(host) != Where::Title {
                return;
            }
            if !host.request_open_world(OpenWorld::Folder(folder.clone())) {
                fail(
                    host,
                    &format!("could not open the recording's world: {folder} did not open"),
                );
                return;
            }
            if let Some(pending) = repro().pending.as_mut() {
                pending.opened = true;
            }
            return;
        }
        if !host.level_ready() {
            return;
        }
    }
    let pending = repro().pending.take();
    if let Some(pending) = pending {
        begin_replay(host, pending);
    }
}

/// A line through the mod's own dispatcher, as the agent.
fn dispatch(host: &mut dyn ClientHost, line: &str) -> bool {
    let words = crate::protocol::words(line);
    if words.is_empty() {
        return false;
    }
    // A replayed command that answers later (`goto`, `break`) answers no one; the line being
    // answered, if any, keeps its own reply.
    let answering = crate::events::current_reply().ok();
    crate::events::set_current_reply(Some(ControlReply::detached()));
    let result = trace::agent_scope(|| crate::families(host, &words));
    crate::events::set_current_reply(answering);
    match result {
        Ok(Handled::Reply(_) | Handled::Deferred) => true,
        Ok(Handled::No) => {
            log::warn!("Sunrise: replay: `{line}` is not a command");
            false
        }
        Err(e) => {
            log::warn!("Sunrise: replay: `{line}` failed: {e}");
            false
        }
    }
}

fn begin_replay(host: &mut dyn ClientHost, pending: PendingReplay) {
    let total = pending.events.len();
    let name = pending.name.clone();
    // The world copy's player data can be older than the recording: put the player back where
    // it was, facing the same way, and give it a few ticks to land before the input starts.
    if let Some(start) = &pending.start {
        let triple = |path: &str| -> Option<[f64; 3]> {
            let list = start.pointer(path)?.as_array()?;
            Some([
                list.first()?.as_f64()?,
                list.get(1)?.as_f64()?,
                list.get(2)?.as_f64()?,
            ])
        };
        if let Some([x, y, z]) = triple("/player/position") {
            dispatch(host, &format!("tp {x} {y} {z}"));
        }
        // A player still walking or falling when the recording started kept its momentum into
        // the bug; keep it here too.
        if let Some(velocity) = triple("/player/velocity")
            && let Some(player) = host.local_player()
        {
            let _ = player.entity().set_delta_movement(host, velocity);
        }
        if let (Some(yaw), Some(pitch)) = (
            start.pointer("/player/yaw").and_then(Value::as_f64),
            start.pointer("/player/pitch").and_then(Value::as_f64),
        ) {
            let _ = host.set_local_rotation(yaw as f32, pitch as f32);
        }
    }
    let ticks = crate::events::ticks();
    let start_tick = ticks.saturating_add(3);
    let end_at = start_tick.saturating_add(pending.end_tick.saturating_sub(pending.base_tick));
    trace::with(|t| t.set_suppress(true));
    let world_folder = (!pending.in_place).then(|| saves_dir(host).join(&pending.folder));
    {
        let mut r = repro();
        r.replay = Some(Replay {
            name: name.clone(),
            base_tick: pending.base_tick,
            start_tick,
            end_at,
            deadline: pending.deadline,
            events: pending.events,
            index: 0,
            sent: 0,
            skipped: 0,
            last_progress: 0,
            world_folder,
            keep_world: pending.keep_world,
        });
        refresh_active(&r);
    }
    crate::events::note(json!({ "event": "replay", "state": "started", "name": name }));
    pending.reply.send(
        json!({
            "ok": true,
            "replay": name,
            "tick": ticks,
            "events": total,
        })
        .to_string(),
    );
}

/// One recorded event, fed back. False when it is not replayed.
fn replay_event(host: &mut dyn ClientHost, event: TraceEvent) -> bool {
    match event.kind {
        TraceKind::Command { line } => {
            let name = line.split_whitespace().next().unwrap_or("");
            // A recording travels between machines: only input and movement lines may run on
            // someone else's game.
            if !REPLAY_COMMANDS.contains(&name) {
                log::warn!("Sunrise: replay skips `{line}`: only input and movement replay");
                return false;
            }
            // The replay runs each input at its recorded tick: a recorded `wait` is that pacing,
            // already kept, and running it would hold the next input's task as busy.
            if name == "wait" {
                return true;
            }
            dispatch(host, &line)
        }
        // Through the control line, so its release guard runs too.
        TraceKind::Key { key, action } => dispatch(host, &format!("key {key} {action}")),
        TraceKind::Mouse { button, action } => {
            let Some(button) = trace::mouse_button(&button) else {
                return false;
            };
            trace::agent_scope(|| {
                host.inject_pointer_button(button, action == "down", Default::default())
            })
        }
        TraceKind::Wheel { x, y, .. } => {
            let [px, py] = host.cursor();
            trace::agent_scope(|| host.inject_scroll(px, py, x as f32, y as f32))
        }
        TraceKind::Cursor { x, y } => {
            trace::agent_scope(|| host.inject_pointer_move(x as f32, y as f32))
        }
        // No hook hears raw mouse motion or a pad, so a recording of the mod's has none.
        TraceKind::Motion { .. } | TraceKind::Pad { .. } => false,
    }
}

fn advance_replay(host: &mut dyn ClientHost) {
    let ticks = crate::events::ticks();
    let (due, timed_out) = {
        let mut r = repro();
        let Some(replay) = r.replay.as_mut() else {
            return;
        };
        let mut due = Vec::new();
        let timed_out = Instant::now() >= replay.deadline;
        if !timed_out {
            while let Some(event) = replay.events.get(replay.index) {
                let at = replay
                    .start_tick
                    .saturating_add(event.tick.saturating_sub(replay.base_tick));
                if at > ticks {
                    break;
                }
                due.push(event.clone());
                replay.index += 1;
            }
        }
        (due, timed_out)
    };
    for event in due {
        let outcome = replay_event(host, event);
        if let Some(replay) = repro().replay.as_mut() {
            if outcome {
                replay.sent += 1;
            } else {
                replay.skipped += 1;
            }
        }
    }
    let mut finished = timed_out;
    let mut progress = None;
    if let Some(replay) = repro().replay.as_mut() {
        // The recording's span, not just its last input: its trailing wait and deceleration
        // are part of what the bug needed.
        if replay.index >= replay.events.len() && ticks >= replay.end_at {
            finished = true;
        }
        if !finished && replay.sent.saturating_sub(replay.last_progress) >= 400 {
            progress = Some(json!({
                "event": "replay",
                "state": "progress",
                "name": replay.name,
                "sent": replay.sent,
                "total": replay.events.len(),
            }));
            replay.last_progress = replay.sent;
        }
    }
    if let Some(event) = progress {
        crate::events::note(event);
    }
    if finished {
        finish_replay(host, timed_out);
    }
}

fn finish_replay(host: &mut dyn ClientHost, timed_out: bool) {
    let replay = {
        let mut r = repro();
        let replay = r.replay.take();
        refresh_active(&r);
        replay
    };
    let Some(replay) = replay else {
        return;
    };
    trace::with(|t| t.set_suppress(false));
    // Let go of everything the replay held.
    dispatch(host, "release");
    if !replay.keep_world
        && let Some(folder) = &replay.world_folder
    {
        let _ = fs::remove_dir_all(folder);
    }
    crate::events::note(json!({
        "event": "replay",
        "state": if timed_out { "timeout" } else { "done" },
        "name": replay.name,
        "sent": replay.sent,
        "skipped": replay.skipped,
        "total": replay.events.len(),
    }));
    log::info!(
        "Sunrise: replay {}: {} of {} events{}",
        replay.name,
        replay.sent,
        replay.events.len(),
        if timed_out { " (timed out)" } else { "" }
    );
}

/// Stop a running or waiting replay; whether there was one.
fn stop_replay(host: &mut dyn ClientHost) -> bool {
    let mut stopped = false;
    let pending = {
        let mut r = repro();
        let pending = r.pending.take();
        refresh_active(&r);
        pending
    };
    if let Some(pending) = pending {
        discard_replay_world(host, &pending);
        pending.reply.send(crate::protocol::error_line(
            "the replay was stopped before it started",
        ));
        trace::with(|t| t.set_suppress(false));
        dispatch(host, "release");
        stopped = true;
    }
    if repro().replay.is_some() {
        finish_replay(host, false);
        stopped = true;
    }
    stopped
}

// ---- the tick --------------------------------------------------------------------

/// `client_tick_post`, after the events' tick: the world copy's outcome, the state keyframes, a
/// waiting replay and the inputs due. Stops a recording that outgrew its caps. Nothing runs while
/// no recording or replay does.
pub fn client_tick_post(host: &mut dyn ClientHost) {
    if !active() {
        return;
    }
    poll_copy(host);
    poll_pending_replay(host);
    advance_replay(host);
    let Some((start_tick, started, input_base)) = repro()
        .recording
        .as_ref()
        .map(|rec| (rec.start_tick, rec.started, rec.input_base))
    else {
        return;
    };
    let ticks = crate::events::ticks();
    let ticking =
        server::place(host) != Where::Title && crate::events::screen_label(host) == "playing";
    let elapsed = ticks.saturating_sub(start_tick);
    if ticking && elapsed.is_multiple_of(KEYFRAME_TICKS) {
        let state = keyframe_state(read(host, &["state"]));
        record_keyframe(ticks, json!({ "kind": "state", "state": state }));
    }
    if ticking && elapsed.is_multiple_of(ENTITIES_TICKS) {
        let entities = read(host, &["entities", "48"]);
        record_keyframe(ticks, json!({ "kind": "entities", "entities": entities }));
    }
    let inputs = trace::with(|t| t.events());
    let too_many = inputs.saturating_sub(input_base) >= MAX_INPUT_EVENTS;
    let too_long = started.elapsed().as_secs() >= MAX_RECORDING_SECS;
    if too_many || too_long {
        log::warn!("Sunrise: the recording reached its limit; stopping it");
        if let Err(e) = stop_recording(host, None) {
            log::warn!("Sunrise: stopping the recording: {e}");
        }
    }
}

fn record_keyframe(tick: u64, mut value: Value) {
    let mut r = repro();
    let Some(rec) = r.recording.as_mut() else {
        return;
    };
    value["tick"] = tick.into();
    if send_line(&rec.states, value.to_string()) {
        rec.states_written += 1;
    }
}

/// The world copy of a starting recording finished: reply, or drop the recording that has no
/// world.
fn poll_copy(host: &mut dyn ClientHost) {
    let outcome = {
        let mut r = repro();
        let Some(rec) = r.recording.as_mut() else {
            return;
        };
        let Some((done, ..)) = &rec.copy else {
            return;
        };
        let outcome = match done.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("the world copy stopped without a result".into())
            }
        };
        rec.copy
            .take()
            .map(|(_, reply, value)| (outcome, reply, value))
    };
    let Some((outcome, reply, value)) = outcome else {
        return;
    };
    match outcome {
        Ok(()) => {
            reply.send(value.to_string());
        }
        Err(e) => {
            let dir = repro().recording.as_ref().map(|r| r.dir.clone());
            let _ = stop_recording(host, None);
            if let Some(dir) = dir {
                let _ = fs::remove_dir_all(dir);
            }
            reply.send(crate::protocol::error_line(&e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sunrise-agent-{name}-{}", std::process::id()))
    }

    #[test]
    fn names_become_folder_slugs() {
        assert_eq!(slug("My Bug!"), "my-bug");
        assert_eq!(slug("  "), "session");
        assert_eq!(slug("a/b"), "a-b");
    }

    #[test]
    fn a_world_copy_skips_the_lock_and_symlinks() {
        let root = scratch("copy");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("region")).unwrap();
        fs::write(src.join("level.dat"), b"level").unwrap();
        fs::write(src.join("session.lock"), b"lock").unwrap();
        fs::write(src.join("region/world.mca"), b"region").unwrap();
        copy_tree(&src, &dst).unwrap();
        assert!(dst.join("level.dat").is_file());
        assert!(dst.join("region/world.mca").is_file());
        assert!(!dst.join("session.lock").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_trace_event_round_trips_through_an_inputs_line() {
        let event = TraceEvent {
            seq: 3,
            tick: 42,
            ms: 137,
            origin: trace::InputOrigin::User,
            kind: TraceKind::Key {
                key: "key.keyboard.w".into(),
                action: "down".into(),
            },
        };
        let line = event.to_json().to_string();
        let back = TraceEvent::from_json(&serde_json::from_str(&line).unwrap()).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn every_trace_kind_survives_a_hand_written_line() {
        let lines = [
            r#"{"seq":1,"tick":1,"ms":0,"origin":"user","kind":"key","key":"key.keyboard.w","action":"down"}"#,
            r#"{"seq":2,"tick":2,"ms":10,"origin":"user","kind":"mouse","button":"key.mouse.left","action":"down"}"#,
            r#"{"seq":3,"tick":3,"ms":20,"origin":"user","kind":"wheel","x":0.0,"y":1.0,"lines":true}"#,
            r#"{"seq":4,"tick":4,"ms":30,"origin":"user","kind":"cursor","x":1.5,"y":2.5}"#,
            r#"{"seq":5,"tick":5,"ms":40,"origin":"user","kind":"motion","x":10.0,"y":-2.0}"#,
            r#"{"seq":6,"tick":6,"ms":50,"origin":"agent","kind":"pad","button":"south","action":"down"}"#,
            r#"{"seq":7,"tick":7,"ms":60,"origin":"agent","kind":"command","line":"key w down"}"#,
        ];
        let events: Vec<TraceEvent> = lines
            .iter()
            .map(|line| TraceEvent::from_json(&serde_json::from_str(line).unwrap()).unwrap())
            .collect();
        assert_eq!(events.len(), 7);
        // Each kind keeps what the replay needs.
        assert!(matches!(events[0].kind, TraceKind::Key { .. }));
        assert!(matches!(events[1].kind, TraceKind::Mouse { .. }));
        assert!(matches!(
            events[2].kind,
            TraceKind::Wheel { lines: true, .. }
        ));
        assert!(matches!(events[3].kind, TraceKind::Cursor { .. }));
        assert!(matches!(events[4].kind, TraceKind::Motion { .. }));
        assert!(matches!(events[5].kind, TraceKind::Pad { .. }));
        assert!(matches!(events[6].kind, TraceKind::Command { .. }));
    }

    #[test]
    fn only_input_commands_replay() {
        for name in ["key", "mouse", "look", "click-slot", "goto"] {
            assert!(REPLAY_COMMANDS.contains(&name), "{name}");
        }
        for name in [
            "world-delete",
            "world-rename",
            "connect",
            "chat",
            "command",
            "quit",
        ] {
            assert!(!REPLAY_COMMANDS.contains(&name), "{name}");
        }
    }

    #[test]
    fn the_bundle_status_loses_the_server_and_clipboard() {
        let status = json!({
            "server": { "address": "mc.example.net", "players": [{"name": "Alice"}] },
            "name_tags": ["Alice"],
            "sidebar": "scores",
            "input": { "recording": { "dir": "/home/alice/recordings/x" } },
            "debug": { "clipboard": "invite-code", "fps": 60 },
            "fps": 60,
        });
        let reduced = bundle_status(&status);
        assert!(reduced.get("server").is_none());
        assert!(reduced.get("name_tags").is_none());
        assert!(reduced.get("sidebar").is_none());
        assert!(reduced.get("input").is_none());
        assert!(reduced.pointer("/debug/clipboard").is_none());
        assert_eq!(reduced["fps"], 60);
    }

    #[test]
    fn the_bundle_hides_the_recording_world_server_and_players() {
        let status = json!({
            "server": {
                "address": "mc.example.net",
                "name": "Example",
                "players": [{"name": "Alice"}],
            },
            "input": { "recording": { "world": "Secret World" } },
        });
        let terms = bundle_terms(Path::new("/home/alice/recordings/x"), &status);
        for term in [
            "/home/alice/recordings/x",
            "mc.example.net",
            "Example",
            "Secret World",
            "Alice",
        ] {
            assert!(terms.iter().any(|t| t == term), "{term}: {terms:?}");
        }
    }

    #[test]
    fn the_newest_crash_report_goes_by_its_name() {
        let root = scratch("crash");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for name in [
            "crash-2026-11-28_10.00.00-client.txt",
            "crash-2026-11-29_09.00.00-client.txt",
            "notes.txt",
        ] {
            fs::write(root.join(name), b"x").unwrap();
        }
        assert_eq!(
            newest_crash_report(&root),
            Some(root.join("crash-2026-11-29_09.00.00-client.txt"))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_export_name_that_is_taken_gets_a_number() {
        let root = scratch("dest");
        fs::create_dir_all(&root).unwrap();
        let first = root.join("repro.zip");
        fs::write(&first, b"x").unwrap();
        assert_eq!(unique_dest(&first), root.join("repro (1).zip"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_written_bundle_unpacks_to_the_same_files() {
        let root = scratch("zip");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("tree/region")).unwrap();
        fs::write(root.join("tree/level.dat"), b"level").unwrap();
        fs::write(root.join("tree/region/r.0.0.mca"), [0u8, 1, 2, 255]).unwrap();
        let file = fs::File::create(root.join("b.zip")).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.add("rec/session.json", b"{}").unwrap();
        zip.add_tree(&root.join("tree"), "rec/world").unwrap();
        let bytes = zip.finish().unwrap();
        assert_eq!(bytes, fs::metadata(root.join("b.zip")).unwrap().len());
        extract_zip(&root.join("b.zip"), &root.join("out")).unwrap();
        assert_eq!(fs::read(root.join("out/rec/session.json")).unwrap(), b"{}");
        assert_eq!(
            fs::read(root.join("out/rec/world/region/r.0.0.mca")).unwrap(),
            [0u8, 1, 2, 255]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_checksums_and_entry_names_are_checked() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert!(enclosed("rec/world/level.dat").is_some());
        assert!(enclosed("../evil").is_none());
        assert!(enclosed("/etc/passwd").is_none());
    }

    #[test]
    fn stamps_are_utc_dates() {
        let t = UNIX_EPOCH + Duration::from_secs(1_795_940_000);
        assert_eq!(rfc3339(t), "2026-11-29T08:13:20Z");
        assert_eq!(parse_rfc3339(&rfc3339(t)), Some(t));
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil(11_017), (2000, 3, 1));
    }
}
