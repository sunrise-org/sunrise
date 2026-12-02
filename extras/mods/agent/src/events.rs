//! What happened in the game, for agents (`events`, `wait-for`; docs/agent-control.md): the
//! state is compared once a client tick, after the game ran, so watching never changes what the
//! game does. Nothing is compared while no agent is connected, no recording runs and no wait is
//! pending: the tick then costs one host read (the mod's own tick count) and two atomic loads.
use crate::protocol::Handled;
use mod_api::control::ControlReply;
use mod_api::{ClientHost, EntityRef, Host};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "events [--since SEQ]           what happened (screen, chat, death, respawn, item, hurt, heal, food, dimension, world), oldest first",
    "wait-for screen NAME|widget ID|loaded|chat TEXT|event KIND [--timeout S] [--since SEQ]  reply once it holds (default 30 s; chat and event count from SEQ, else from now)",
];

/// Events kept for `events`.
pub const KEPT: usize = 256;

/// What the last tick saw.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub screen: String,
    pub world: Option<String>,
    pub dimension: String,
    /// How many chat lines this client received, as the engine's `chat_received`.
    pub chat: u64,
    pub counts: BTreeMap<String, i64>,
    /// The player's health and food level, while there is a player.
    pub vitals: Option<(f32, i64)>,
    pub hit: Option<Hit>,
}

/// The newest damage: a number that changes with each, the damage type, the amount and the
/// kind of what dealt it.
pub type Hit = (i64, String, Option<f32>, Option<String>);

#[derive(Debug)]
pub enum Condition {
    Screen(String),
    Widget(String),
    Loaded,
    Chat(String),
    Event(String),
}

struct Wait {
    condition: Condition,
    /// The event sequence number when the wait started.
    since: u64,
    started: Instant,
    timeout: Duration,
    reply: ControlReply,
}

#[derive(Default)]
struct Events {
    /// The sequence number of the newest event (the first is 1).
    seq: u64,
    log: VecDeque<Value>,
    last: Option<Snapshot>,
    waits: Vec<Wait>,
    /// The newest damage event the server sent about this player.
    hit: Option<Hit>,
    /// Chat lines received since the last tick, oldest first, and the count of all.
    chat: Vec<String>,
    chat_count: u64,
}

impl Events {
    fn push(&mut self, tick: u64, mut event: Value) {
        self.seq += 1;
        event["seq"] = self.seq.into();
        event["tick"] = tick.into();
        if self.log.len() == KEPT {
            self.log.pop_front();
        }
        self.log.push_back(event);
    }
}

static EVENTS: Mutex<Option<Events>> = Mutex::new(None);
/// Whether a `wait-for` is pending: the tick checks only then.
static WAITING: AtomicBool = AtomicBool::new(false);
/// Whether the tick watches: an agent is connected, a recording runs or a wait is pending.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// The mod's own count of client ticks in a world: `state.ticks`, and the events' `tick`.
static TICKS: AtomicU64 = AtomicU64::new(0);

fn events() -> MutexGuard<'static, Option<Events>> {
    EVENTS.lock().unwrap_or_else(|p| p.into_inner())
}

fn with<R>(f: impl FnOnce(&mut Events) -> R) -> R {
    f(events().get_or_insert_with(Events::default))
}

/// The client ticks counted in a world (`state.ticks`).
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

thread_local! {
    /// The reply channel of the line being answered: a family that answers later keeps it.
    static CURRENT: RefCell<Option<ControlReply>> = const { RefCell::new(None) };
}

/// The dispatcher sets the reply channel of the line it is about to answer (`None` after).
pub fn set_current_reply(reply: Option<ControlReply>) {
    CURRENT.with(|c| *c.borrow_mut() = reply);
}

/// The reply channel of the line being answered, for a command that answers later.
pub fn current_reply() -> Result<ControlReply, String> {
    CURRENT
        .with(|c| c.borrow().clone())
        .ok_or_else(|| "this command answers later and needs the control socket".into())
}

/// An event from outside the tick's comparison (`user-input`, `replay`).
pub fn note(event: Value) {
    let tick = ticks();
    crate::record::note_event(tick, &event);
    with(|e| e.push(tick, event));
}

/// A chat line this client received (the `client_chat_received` hook), while watching.
pub fn note_chat(text: &str) {
    if !WATCHING.load(Ordering::Acquire) {
        return;
    }
    with(|e| {
        e.chat_count += 1;
        e.chat.push(text.to_owned());
    });
}

/// `client_damage_event`: the server's damage event; the local player's names the next
/// `hurt` or `death` event's cause.
pub fn note_damage(
    host: &dyn ClientHost,
    entity: EntityRef,
    damage_type: &str,
    cause: Option<&str>,
) {
    if !WATCHING.load(Ordering::Acquire) || host.local_player().map(|p| p.entity()) != Some(entity)
    {
        return;
    }
    with(|e| {
        let n = e.hit.as_ref().map_or(0, |h| h.0) + 1;
        e.hit = Some((n, damage_type.to_owned(), None, cause.map(str::to_owned)));
    });
}

/// The screen as `state` names it (`dead`, `playing`, `title`, ...).
pub fn screen_label(host: &dyn ClientHost) -> String {
    crate::reads::state::screen_label(host)
}

/// The item counts of the local player's inventory.
fn inventory_counts(host: &dyn ClientHost) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    let Some(player) = host.local_player() else {
        return counts;
    };
    let shared: &dyn Host = host;
    player.with_inventory(shared, |view| {
        for (_, stack) in view.iter() {
            if let Some(id) = stack.item().id(shared) {
                *counts.entry(id.to_owned()).or_insert(0) += i64::from(stack.count());
            }
        }
    });
    counts
}

/// What this tick sees.
fn snapshot(host: &dyn ClientHost, chat: u64, hit: Option<Hit>) -> Snapshot {
    let server = host.client_session().client_server();
    let world = server.as_ref().map(|s| {
        s.name
            .or(s.save_folder)
            .or(s.address)
            .unwrap_or("server")
            .to_owned()
    });
    let player = host.local_player().filter(|_| world.is_some());
    Snapshot {
        screen: screen_label(host),
        dimension: host.dimension().to_owned(),
        chat,
        counts: if world.is_some() {
            inventory_counts(host)
        } else {
            BTreeMap::new()
        },
        vitals: player.and_then(|p| {
            let health = host.living(p.entity()).and_then(|l| l.health(host))?;
            let food = p.food(host).map_or(0, |f| i64::from(f.level));
            Some((health, food))
        }),
        hit,
        world,
    }
}

/// What the newest damage was, for a `hurt` or `death` event.
fn add_cause(event: &mut Value, before: &Snapshot, now: &Snapshot) {
    if let Some((at, kind, damage, by)) = &now.hit
        && before.hit.as_ref().is_none_or(|h| h.0 != *at)
    {
        event["cause"] = kind.as_str().into();
        // A server's client only learns the health it is left with.
        if let Some(damage) = damage {
            event["damage"] = (*damage).into();
        }
        if let Some(by) = by {
            event["by"] = by.as_str().into();
        }
    }
}

/// The events between two snapshots; `chat` is newest first.
pub fn diff(before: &Snapshot, now: &Snapshot, chat: &[String]) -> Vec<Value> {
    let mut out = Vec::new();
    if before.world != now.world {
        if let Some(name) = &before.world {
            out.push(json!({ "event": "world", "state": "closed", "name": name }));
        }
        if let Some(name) = &now.world {
            out.push(json!({ "event": "world", "state": "opened", "name": name }));
        }
    }
    if before.dimension != now.dimension && now.world.is_some() && before.world == now.world {
        out.push(json!({ "event": "dimension", "from": before.dimension, "to": now.dimension }));
    }
    if before.screen != now.screen {
        out.push(json!({ "event": "screen", "from": before.screen, "to": now.screen }));
        if now.screen == "dead" {
            let mut death = json!({ "event": "death" });
            add_cause(&mut death, before, now);
            out.push(death);
        } else if before.screen == "dead" {
            out.push(json!({ "event": "respawn" }));
        }
    }
    // Oldest first; `chat` is newest first.
    for text in chat.iter().rev() {
        out.push(json!({ "event": "chat", "text": text }));
    }
    // Not across a respawn, which refills both.
    if before.world == now.world
        && before.screen != "dead"
        && let (Some((health0, food0)), Some((health, food))) = (before.vitals, now.vitals)
    {
        if health < health0 {
            let mut hurt = json!({ "event": "hurt", "amount": health0 - health, "health": health });
            add_cause(&mut hurt, before, now);
            out.push(hurt);
        } else if health > health0 {
            out.push(json!({ "event": "heal", "amount": health - health0, "health": health }));
        }
        if food != food0 {
            out.push(json!({ "event": "food", "delta": food - food0, "food": food }));
        }
    }
    if before.world == now.world {
        let names = before.counts.keys().chain(now.counts.keys());
        let mut seen = BTreeSet::new();
        for item in names.filter(|n| seen.insert(*n)) {
            let delta = now.counts.get(item).unwrap_or(&0) - before.counts.get(item).unwrap_or(&0);
            if delta != 0 {
                out.push(json!({ "event": "item", "item": item, "delta": delta }));
            }
        }
    }
    out
}

/// `events [--since SEQ] [--limit N]` → (since, newest N).
pub fn parse_events(words: &[&str]) -> Result<(u64, Option<usize>), String> {
    let (mut since, mut limit) = (0, None);
    let mut it = words.iter();
    while let Some(word) = it.next() {
        match (*word, it.next()) {
            ("--since", Some(n)) => {
                since = n.parse().map_err(|_| "--since takes a number")?;
            }
            ("--limit", Some(n)) => {
                limit = Some(n.parse().map_err(|_| "--limit takes a number")?);
            }
            _ => return Err("events [--since SEQ] [--limit N]".into()),
        }
    }
    Ok((since, limit))
}

/// The condition, the timeout and `--since`.
pub fn parse_wait(words: &[&str]) -> Result<(Condition, Duration, Option<u64>), String> {
    let mut rest = Vec::new();
    let mut timeout = 30.0;
    let mut since = None;
    let mut i = 0;
    while i < words.len() {
        if words[i] == "--timeout" {
            timeout = words
                .get(i + 1)
                .and_then(|t| t.parse::<f64>().ok())
                .ok_or("--timeout takes seconds")?;
            i += 2;
        } else if words[i] == "--since" {
            since = Some(
                words
                    .get(i + 1)
                    .and_then(|t| t.parse::<u64>().ok())
                    .ok_or("--since takes an event seq")?,
            );
            i += 2;
        } else {
            rest.push(words[i]);
            i += 1;
        }
    }
    let usage =
        "wait-for screen NAME|widget ID|loaded|chat TEXT|event KIND [--timeout S] [--since SEQ]";
    let text = rest.get(1..).map(|r| r.join(" ")).unwrap_or_default();
    let need = |text: String| {
        if text.is_empty() {
            Err(usage.to_string())
        } else {
            Ok(text)
        }
    };
    let condition = match rest.first().copied() {
        Some("screen") => Condition::Screen(need(text)?),
        Some("widget") => Condition::Widget(need(text)?),
        Some("loaded") => Condition::Loaded,
        Some("chat") => Condition::Chat(need(text)?),
        Some("event") => Condition::Event(need(text)?),
        _ => return Err(usage.into()),
    };
    Ok((
        condition,
        Duration::from_secs_f64(timeout.clamp(0.0, 3600.0)),
        since,
    ))
}

fn since(log: &VecDeque<Value>, seq: u64) -> impl Iterator<Item = &Value> {
    log.iter().filter(move |e| e["seq"].as_u64() > Some(seq))
}

/// Whether `value` (the `ui` reply) holds a widget whose `id` is `id`.
fn has_widget(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.get("id").and_then(Value::as_str) == Some(id)
                || map.values().any(|v| has_widget(v, id))
        }
        Value::Array(list) => list.iter().any(|v| has_widget(v, id)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// `client_tick_post`: count the tick, then, only while watching (`connected`: an agent is on
/// the endpoint), record what changed and answer the waits that hold.
pub fn client_tick_post(host: &mut dyn ClientHost, connected: bool) {
    if host.local_player().is_some() {
        TICKS.fetch_add(1, Ordering::Relaxed);
    } else {
        TICKS.store(0, Ordering::Relaxed);
    }
    let watching = connected || WAITING.load(Ordering::Acquire) || crate::record::active();
    let was = WATCHING.swap(watching, Ordering::AcqRel);
    if !watching {
        // Nothing compares while no one watches: the next watcher starts from its own first
        // snapshot.
        if was && let Some(e) = events().as_mut() {
            e.last = None;
        }
        return;
    }
    let tick = ticks();
    let (chat, hit, chat_count) =
        with(|e| (std::mem::take(&mut e.chat), e.hit.clone(), e.chat_count));
    let now = snapshot(host, chat_count, hit);
    let position = host
        .local_player()
        .and_then(|p| p.entity().position(&*host));
    let mut found = Vec::new();
    with(|e| {
        if let Some(before) = &e.last
            && *before != now
        {
            let newest_first: Vec<String> = chat.iter().rev().cloned().collect();
            for mut event in diff(before, &now, &newest_first) {
                // Where it happened: a death drops the inventory there.
                if let Some(at) = position
                    && matches!(event["event"].as_str(), Some("death" | "hurt"))
                {
                    event["position"] = json!(at);
                }
                found.push(event.clone());
                e.push(tick, event);
            }
        }
        e.last = Some(now);
    });
    for event in &found {
        crate::record::note_event(tick, event);
    }
    if WAITING.load(Ordering::Acquire) {
        answer_waits(host);
    }
}

fn answer_waits(host: &mut dyn ClientHost) {
    let waits = with(|e| std::mem::take(&mut e.waits));
    let screen = screen_label(host);
    let mut ui = None;
    let mut kept = Vec::new();
    for wait in waits {
        let done = match &wait.condition {
            Condition::Screen(name) => screen == *name,
            Condition::Widget(id) => {
                // The `ui` family's own widget ids, read once a tick while such a wait waits.
                let value = ui.get_or_insert_with(|| match crate::families(host, &["ui"]) {
                    Ok(Handled::Reply(value)) => value,
                    Ok(Handled::Deferred | Handled::No) | Err(_) => Value::Null,
                });
                has_widget(value, id)
            }
            Condition::Loaded => host.level_ready(),
            Condition::Chat(text) => with(|e| {
                since(&e.log, wait.since).any(|ev| {
                    ev["event"] == "chat"
                        && ev["text"]
                            .as_str()
                            .is_some_and(|t| t.contains(text.as_str()))
                })
            }),
            Condition::Event(kind) => {
                with(|e| since(&e.log, wait.since).any(|ev| ev["event"] == kind.as_str()))
            }
        };
        let waited = wait.started.elapsed();
        let reply = if done {
            json!({ "ok": true, "waited_seconds": waited.as_secs_f64(), "screen": screen })
        } else if waited >= wait.timeout {
            json!({
                "error": format!(
                    "timed out after {} s; the screen is {screen}",
                    wait.timeout.as_secs_f64(),
                ),
                "kind": "timeout",
            })
        } else {
            kept.push(wait);
            continue;
        };
        wait.reply.send(reply.to_string());
    }
    let pending = with(|e| {
        e.waits.extend(kept);
        !e.waits.is_empty()
    });
    WAITING.store(pending, Ordering::Release);
}

/// Whether a `wait-for` is waiting: its agent is still watching.
pub fn has_waits() -> bool {
    WAITING.load(Ordering::Acquire)
}

/// `events` and `wait-for`; `Handled::No` for any other.
pub fn command(_host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    match words[0] {
        "events" => {
            let (old_seq, limit) = parse_events(&words[1..])?;
            Ok(Handled::Reply(with(|e| {
                let events: Vec<&Value> = since(&e.log, old_seq).collect();
                let skipped = events.len().saturating_sub(limit.unwrap_or(usize::MAX));
                json!({
                    "events": events[skipped..],
                    "last": e.seq,
                    "skipped": skipped,
                })
            })))
        }
        "wait-for" => {
            let (condition, timeout, since) = parse_wait(&words[1..])?;
            let reply = current_reply()?;
            with(|e| {
                let since = since.unwrap_or(e.seq);
                e.waits.push(Wait {
                    condition,
                    since,
                    started: Instant::now(),
                    timeout,
                    reply,
                });
            });
            // Answered at the end of the next tick if it already holds.
            WAITING.store(true, Ordering::Release);
            WATCHING.store(true, Ordering::Release);
            Ok(Handled::Deferred)
        }
        _ => Ok(Handled::No),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_take_since_and_limit_in_any_order() {
        assert_eq!(parse_events(&[]).unwrap(), (0, None));
        assert_eq!(
            parse_events(&["--limit", "5", "--since", "42"]).unwrap(),
            (42, Some(5))
        );
        assert!(parse_events(&["--limit"]).is_err());
        assert!(parse_events(&["--since", "x"]).is_err());
    }

    fn snap(screen: &str, chat: u64, logs: i64) -> Snapshot {
        Snapshot {
            screen: screen.into(),
            world: Some("w".into()),
            dimension: "minecraft:overworld".into(),
            chat,
            counts: BTreeMap::from([("minecraft:oak_log".to_owned(), logs)]),
            vitals: Some((20.0, 20)),
            hit: None,
        }
    }

    #[test]
    fn a_servers_damage_event_names_the_cause() {
        let before = snap("playing", 0, 0);
        let mut now = snap("playing", 0, 0);
        now.vitals = Some((17.0, 20));
        now.hit = Some((
            1,
            "minecraft:mob_attack".into(),
            None,
            Some("minecraft:drowned".into()),
        ));
        let hurt = &diff(&before, &now, &[])[0];
        assert_eq!(hurt["cause"], "minecraft:mob_attack");
        assert_eq!(hurt["by"], "minecraft:drowned");
        assert!(
            hurt.get("damage").is_none(),
            "the server's client only knows the health"
        );
    }

    #[test]
    fn health_and_food_changes_are_events() {
        let before = snap("playing", 0, 0);
        let mut now = snap("playing", 0, 0);
        now.vitals = Some((17.0, 19));
        now.hit = Some((40, "mob_attack".into(), Some(3.0), Some("Zombie".into())));
        let events = diff(&before, &now, &[]);
        assert_eq!(
            events[0],
            json!({ "event": "hurt", "amount": 3.0, "health": 17.0,
                    "cause": "mob_attack", "damage": 3.0, "by": "Zombie" })
        );
        assert_eq!(
            events[1],
            json!({ "event": "food", "delta": -1, "food": 19 })
        );
        // The same hit is not named again; a respawn's refill is no heal.
        let mut healed = snap("playing", 0, 0);
        healed.hit = now.hit.clone();
        assert_eq!(diff(&now, &healed, &[])[0]["event"], "heal");
        let mut dead = now;
        dead.screen = "dead".into();
        assert!(
            diff(&dead, &snap("playing", 0, 0), &[])
                .iter()
                .all(|e| e["event"] != "heal")
        );
    }

    #[test]
    fn diffs_name_what_changed() {
        let events = diff(
            &snap("playing", 3, 1),
            &snap("dead", 5, 0),
            &["newest".into(), "older".into()],
        );
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["screen", "death", "chat", "chat", "item"]);
        assert_eq!(events[2]["text"], "older", "chat oldest first");
        assert_eq!(events[4]["delta"], -1);
        let back = diff(&snap("dead", 5, 0), &snap("playing", 5, 0), &[]);
        assert_eq!(back[1]["event"], "respawn");
        let mut closed = snap("title", 5, 0);
        closed.world = None;
        closed.counts.clear();
        let left = diff(&snap("playing", 5, 4), &closed, &[]);
        assert_eq!(
            left[0],
            json!({ "event": "world", "state": "closed", "name": "w" })
        );
        assert!(
            left.iter().all(|e| e["event"] != "item"),
            "leaving drops no items"
        );
    }

    #[test]
    fn keeps_the_newest_events_numbered() {
        let mut e = Events::default();
        for i in 0..300 {
            e.push(i, json!({ "event": "chat" }));
        }
        assert_eq!(e.log.len(), KEPT);
        assert_eq!(since(&e.log, 295).count(), 5);
        assert_eq!(since(&e.log, 0).next().unwrap()["seq"], 45);
    }

    #[test]
    fn parses_conditions_and_timeouts() {
        let (c, t, since) =
            parse_wait(&["chat", "hello", "--since", "7", "there", "--timeout", "5"]).unwrap();
        assert!(matches!(c, Condition::Chat(ref s) if s == "hello there"));
        assert_eq!((t, since), (Duration::from_secs(5), Some(7)));
        assert!(matches!(
            parse_wait(&["loaded"]).unwrap().0,
            Condition::Loaded
        ));
        assert_eq!(
            parse_wait(&["loaded", "--timeout", "99999"]).unwrap().1,
            Duration::from_secs(3600)
        );
        assert!(parse_wait(&["screen"]).is_err());
        assert!(parse_wait(&["soon"]).is_err());
    }

    #[test]
    fn a_widget_is_found_anywhere_in_the_ui_reply() {
        let ui = json!({ "screen": "options", "widgets": [
            { "id": "done", "label": "Done" },
            { "id": "list", "children": [{ "id": "row-3" }] },
        ]});
        assert!(has_widget(&ui, "done"));
        assert!(has_widget(&ui, "row-3"));
        assert!(!has_widget(&ui, "cancel"));
    }
}
