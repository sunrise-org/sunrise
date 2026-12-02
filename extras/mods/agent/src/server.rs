//! The server half: what agent control asks of a single-player world, answered on its own
//! integrated server (`give`, `summon`, `setblock`, `fill`, `getblock`, `container`, `time`, `xp`,
//! `effect`, `enchant`, `potion`, `save`, `save-all`, `command`, `mobs`, `hurtlog`,
//! `simulation`, `tp`).
//!
//! The mod is `side = "client"`, so it also runs on the integrated server of a world this window
//! owns. The client half sends each request on the one payload `sunrise_agent:req` (a typed,
//! optional play channel, so a server without the mod is joined as before); the server half
//! answers only a sender whose profile id is `ServerHost::singleplayer_profile()`'s, which is
//! never true on a dedicated server (it has no single-player profile). The answer comes back on
//! the same channel and goes out as the request's reply line.
//!
//! The commands run as the engine ran them, as the world's owner in the owner's level: a
//! vanilla command goes through the console (`run_command_with_output`) as
//! `execute as OWNER at @s run ...`.
use crate::protocol::Handled;
use mod_api::control::ControlReply;
use mod_api::{
    ClientHost, CommandResult, Compound, DamageContainerView, EntityRef, HostBlockStates,
    HurtSource, IPayloadContext, ITEMS, LevelRef, PayloadId, PlayerRef, Registrar, ResourceHandler,
    ServerHost, ToClient, ToServer,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "simulation                     authoritative projectiles in the owner's level",
    "give ITEM [COUNT]              add items to the inventory",
    "time TICKS                     set the time of day",
    "summon KIND [X Y Z] [baby]     spawn a mob (in front of the player without a position)",
    "mobs [RADIUS]                  list mobs near the player with their AI state",
    "hurtlog                        the hurts taken and melee attacks made since the last call, per player (host and guests)",
    "save                           save the world",
    "save-all                       save the world, rewriting every resident chunk",
    "tp X Y Z                       teleport the player",
    "setblock X Y Z BLOCK[props]    set a block with neighbour updates",
    "fill X1 Y1 Z1 X2 Y2 Z2 BLOCK   set a box of blocks",
    "getblock X Y Z                 block state at a position",
    "container X Y Z [ITEM COUNT]   list a container, or add items to it",
    "xp LEVELS                      add (or remove) experience levels",
    "enchant ID LEVEL               enchant the held item (books store the enchantment)",
    "potion ITEM POTION             give a potion item (potion, splash_potion, lingering_potion, tipped_arrow)",
    "effect ID SECONDS [AMPLIFIER]  give a status effect (effect clear removes all)",
    "command TEXT                   run a command as the world's owner; the chat it produced and its outcome",
];

/// The one payload both halves speak: a request id and its line to the server, the same id and
/// the reply's JSON back.
pub const PAYLOAD: &str = "sunrise_agent:req";

/// What travels on [`PAYLOAD`]: the request id and a text (the line, or the reply's JSON).
type Message = (u64, String);

/// The engine's error for a request its server never answered.
const NO_ANSWER: &str =
    "the integrated server stopped or did not answer within 10 s (the game log says which)";

static TO_SERVER: OnceLock<ToServer<Message>> = OnceLock::new();
static TO_CLIENT: OnceLock<ToClient<Message>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The requests sent and not answered yet, by id.
static PENDING: Mutex<BTreeMap<u64, Pending>> = Mutex::new(BTreeMap::new());

/// Whether an agent is connected: the hurt log records only then.
static AGENT: AtomicBool = AtomicBool::new(false);
/// The hurts taken and attacks made since the last `hurtlog`, while an agent is connected.
static HURT_LOG: Mutex<HurtLog> = Mutex::new(HurtLog {
    hurts: Vec::new(),
    attacks: Vec::new(),
});

struct HurtLog {
    /// The hurt entity's id and the record.
    hurts: Vec<(i32, Value)>,
    /// The attacking player's entity id and the record.
    attacks: Vec<(i32, Value)>,
}

/// A save the owner asked for (`save`, `save-all`, a recording's `world-root`), answered once
/// the world save it queued has been written.
struct SaveWait {
    id: u64,
    owner: PlayerRef,
    /// The world's folder name, for `world-root`; `None` answers `{"ok": true}`.
    folder: Option<String>,
}

static SAVES: Mutex<Vec<SaveWait>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Server answers held until the client tick they are released at, with their reply channel.
static HELD: Mutex<Vec<(u64, ControlReply, String)>> = Mutex::new(Vec::new());

/// Once a client tick: the held server answers whose tick has come (or whose world closed) go out.
pub fn client_tick() {
    let mut held = lock(&HELD);
    if held.is_empty() {
        return;
    }
    let now = crate::events::ticks();
    let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut *held)
        .into_iter()
        .partition(|(at, _, _)| now == 0 || *at <= now);
    *held = waiting;
    drop(held);
    for (_, reply, text) in due {
        reply.send(text);
    }
}

/// Where a server answer goes.
pub enum Pending {
    /// Straight out as the reply line.
    Reply(ControlReply),
    /// To the mod's own continuation, on the client thread: a recording's world copy.
    Then(Box<dyn FnOnce(&mut dyn ClientHost, Result<Value, String>) + Send>),
}

/// Declare [`PAYLOAD`] in both directions. Called from the mod's `register`.
pub fn register(registrar: &mut dyn Registrar) {
    let (to_server, to_client) = registrar
        .payload_handlers()
        .registrar("1")
        .optional()
        .play_bidirectional_typed::<Message>(
            PayloadId(PAYLOAD.into()),
            serve_payload,
            answer_payload,
        );
    let _ = TO_SERVER.set(to_server);
    let _ = TO_CLIENT.set(to_client);
}

/// An agent connected or the last one left: the hurt log records only while one is connected,
/// and empties when none is.
pub fn agent_connected(connected: bool) {
    if AGENT.swap(connected, Ordering::AcqRel) && !connected {
        let mut log = lock(&HURT_LOG);
        log.hurts.clear();
        log.attacks.clear();
    }
}

// ---- the client half --------------------------------------------------------

/// What this window is in: its own single-player world, another server, or neither.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Title,
    Local,
    Remote,
}

/// Where this window is.
pub fn place(host: &dyn ClientHost) -> Where {
    match host.client_session().client_server() {
        Some(server) if server.integrated_local => Where::Local,
        Some(_) => Where::Remote,
        None => Where::Title,
    }
}

/// The engine's `require_world`.
pub fn require_world(host: &dyn ClientHost) -> Result<Where, String> {
    match place(host) {
        Where::Title => Err("no world open; use: open WORLD [SEED] [creative]".into()),
        other => Ok(other),
    }
}

/// Send `line` to the integrated server; its answer goes to `pending`.
pub fn ask(host: &mut dyn ClientHost, line: &str, pending: Pending) -> Result<(), String> {
    let token = TO_SERVER.get().ok_or(NO_ANSWER)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&PENDING).insert(id, pending);
    if let Err(e) = token.send(host, &(id, line.to_owned())) {
        lock(&PENDING).remove(&id);
        log::warn!("Sunrise: agent request to the integrated server: {e:?}");
        return Err(NO_ANSWER.into());
    }
    Ok(())
}

/// Ask the server and answer the current line when it replies.
fn deferred(host: &mut dyn ClientHost, line: &str) -> Result<Handled, String> {
    let reply = crate::events::current_reply()?;
    ask(host, line, Pending::Reply(reply))?;
    Ok(Handled::Deferred)
}

/// `command TEXT` for the `command` arm: as the world's owner on single player (the reply is
/// deferred to the server's answer: `Ok(Value::Null)`, and the caller answers
/// `Handled::Deferred`), as a chat command on a server (`{"ok": true}`).
pub fn console_command(host: &mut dyn ClientHost, text: &str) -> Result<Value, String> {
    let at = require_world(host)?;
    let text = text.trim();
    let text = text.strip_prefix('/').unwrap_or(text);
    if text.is_empty() {
        return Err("command TEXT".into());
    }
    match at {
        Where::Local => {
            let reply = crate::events::current_reply()?;
            ask(host, &format!("command {text}"), Pending::Reply(reply))?;
            Ok(Value::Null)
        }
        // A server we joined answers in the chat, not to this reply: no `success`, no `result`.
        Where::Remote => {
            host.send_chat(&format!("/{text}"))?;
            Ok(json!({ "ok": true }))
        }
        Where::Title => Err("not connected to a world or server".into()),
    }
}

/// This family's commands on the client: each goes to the integrated server.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let name = words[0];
    if !matches!(
        name,
        "give"
            | "summon"
            | "setblock"
            | "fill"
            | "getblock"
            | "container"
            | "time"
            | "xp"
            | "effect"
            | "enchant"
            | "potion"
            | "save"
            | "save-all"
            | "command"
            | "mobs"
            | "hurtlog"
            | "simulation"
            | "tp"
    ) {
        return Ok(Handled::No);
    }
    if name == "command" {
        let text = words[1..].join(" ");
        return match console_command(host, &text)? {
            Value::Null => Ok(Handled::Deferred),
            value => Ok(Handled::Reply(value)),
        };
    }
    match require_world(host)? {
        Where::Local => deferred(host, &words.join(" ")),
        // Another server's world changes only through its own commands, which it checks as the
        // player's.
        Where::Remote if matches!(name, "setblock" | "fill" | "tp") => {
            let command = format!("/{}", words.join(" "));
            let allowed = host
                .local_player()
                .and_then(|p| p.permission_level(&*host))
                .is_some_and(|level| level >= 2);
            if allowed {
                let _ = host.send_chat(&command);
            }
            Ok(Handled::Reply(json!({ "ok": true, "sent": true })))
        }
        Where::Remote | Where::Title => Err(format!("{name} requires a single-player world")),
    }
}

/// The client side of [`PAYLOAD`]: the server's answer to a request.
fn answer_payload(message: Message, context: &mut dyn IPayloadContext) -> Result<(), String> {
    let (id, text) = message;
    let Some(pending) = lock(&PENDING).remove(&id) else {
        return Ok(());
    };
    match pending {
        Pending::Reply(reply) => {
            // The server sends this answer from the request's handler, and what the command
            // changed (an inventory, a block) at the end of its tick: the line is answered once
            // the client has had two ticks to apply those packets, so a `select` right after a
            // `give` finds the item.
            lock(&HELD).push((crate::events::ticks() + 2, reply, text));
        }
        Pending::Then(then) => {
            let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let result = match value.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => Ok(value),
            };
            let host = context.client_host().map_err(|e| format!("{e:?}"))?;
            then(host, result);
        }
    }
    Ok(())
}

// ---- the server half --------------------------------------------------------

/// The server side of [`PAYLOAD`]: one request from the owner, answered on the same channel.
fn serve_payload(message: Message, context: &mut dyn IPayloadContext) -> Result<(), String> {
    let (id, line) = message;
    let Ok(sender) = context.player() else {
        return Ok(());
    };
    let answer = {
        let Ok(host) = context.server_host() else {
            return Ok(());
        };
        // `IntegratedServer.isSingleplayerOwner`, keyed on the profile id: never on a dedicated
        // server, which has no single-player profile.
        let owner = host.players().singleplayer_profile().map(|p| p.uuid);
        if owner != Some(sender.uuid()) {
            return Ok(());
        }
        let words = crate::protocol::words(&line);
        if let Some(&("save" | "save-all" | "world-root")) = words.first() {
            match start_save(host, sender, id, words[0]) {
                Ok(()) => return Ok(()),
                Err(message) => crate::protocol::error_line(&message),
            }
        } else {
            match serve(host, sender, &words, &line) {
                Ok(value) => value.to_string(),
                Err(message) => crate::protocol::error_line(&message),
            }
        }
    };
    let token = TO_CLIENT.get().ok_or(NO_ANSWER)?;
    token
        .reply(context, &(id, answer))
        .map(drop)
        .map_err(|e| format!("{e:?}"))
}

/// Queue a whole-world save, as the engine's save did on its server thread (vanilla's `save-all`
/// is a dedicated-server command, so the integrated server's console has none). The answer goes
/// out from [`world_saved`] once it is written.
fn start_save(
    host: &mut dyn ServerHost,
    owner: PlayerRef,
    id: u64,
    command: &str,
) -> Result<(), String> {
    // `save-all` also rewrites chunks that were not modified, as `save-all flush` does.
    if !host.request_world_save(command == "save-all") {
        return Err("no world is open".into());
    }
    let folder = if command == "world-root" {
        let root = host.world_dir().ok_or("no world is open")?;
        Some(
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    } else {
        None
    };
    lock(&SAVES).push(SaveWait { id, owner, folder });
    Ok(())
}

/// The `world_saved` hook: a save written with its writes awaited (`wait`, as the queued save
/// is; an autosave is not) answers every save waiting for one.
pub fn world_saved(host: &mut dyn ServerHost, wait: bool) {
    if !wait {
        return;
    }
    let done = std::mem::take(&mut *lock(&SAVES));
    if done.is_empty() {
        return;
    }
    let Some(token) = TO_CLIENT.get() else {
        return;
    };
    for save in done {
        let answer = match save.folder {
            Some(folder) => json!({ "folder": folder }),
            None => json!({ "ok": true }),
        };
        if let Err(e) = token.send(host, save.owner, &(save.id, answer.to_string())) {
            log::warn!("Sunrise: the save's answer was not sent: {e:?}");
        }
    }
}

/// The UUID as commands take it.
fn uuid_text(uuid: u128) -> String {
    let h = format!("{uuid:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `minecraft:` in front of a bare name.
fn id(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

fn arg<'a>(words: &[&'a str], i: usize) -> Result<&'a str, String> {
    words
        .get(i)
        .copied()
        .ok_or_else(|| format!("missing argument {i}"))
}

fn int(words: &[&str], i: usize) -> Result<i32, String> {
    let word = arg(words, i)?;
    word.parse()
        .map_err(|_| format!("invalid digit found in string: {word}"))
}

fn pos(words: &[&str], at: usize) -> Result<[i32; 3], String> {
    Ok([int(words, at)?, int(words, at + 1)?, int(words, at + 2)?])
}

/// A command run as the owner, in the owner's level and place: its outcome, feedback and
/// integer result.
fn as_owner(host: &mut dyn ServerHost, owner: PlayerRef, command: &str) -> CommandResult {
    let line = format!("execute as {} at @s run {command}", uuid_text(owner.uuid()));
    host.commands().run_command_with_output(&line)
}

/// [`as_owner`], an error with the command's own feedback when it failed.
fn run(host: &mut dyn ServerHost, owner: PlayerRef, command: &str) -> Result<Vec<String>, String> {
    let CommandResult {
        success, feedback, ..
    } = as_owner(host, owner, command);
    if success {
        Ok(feedback)
    } else if feedback.is_empty() {
        Err(format!("/{command} failed"))
    } else {
        Err(feedback.join("\n"))
    }
}

fn owner_level(host: &dyn ServerHost, owner: PlayerRef) -> Result<LevelRef, String> {
    owner.level(host).ok_or_else(|| "no player yet".into())
}

fn kind_name(host: &dyn ServerHost, entity: EntityRef) -> Option<String> {
    let key = entity.kind(host)?;
    key.id(host).map(|n| n.as_str().to_owned())
}

fn state_text(host: &dyn ServerHost, level: LevelRef, at: [i32; 3]) -> String {
    level
        .block_state(host, at)
        .and_then(|s| host.block_state_string(s))
        .unwrap_or_else(|| "?".into())
}

/// One request of the owner, on the server thread.
fn serve(
    host: &mut dyn ServerHost,
    owner: PlayerRef,
    words: &[&str],
    line: &str,
) -> Result<Value, String> {
    let ok = || Ok(json!({ "ok": true }));
    match words.first().copied().unwrap_or("") {
        "command" => {
            let text = line
                .trim_start()
                .strip_prefix("command")
                .unwrap_or("")
                .trim();
            let CommandResult {
                success,
                feedback,
                result,
                ..
            } = as_owner(host, owner, text);
            // `success` false and `result` null when no command reached the result callback.
            let success = success && result.is_some();
            Ok(json!({ "ok": true, "chat": feedback, "success": success, "result": result }))
        }
        "give" => {
            let item = id(arg(words, 1)?);
            let count: u32 = match words.get(2) {
                Some(c) => c
                    .parse()
                    .map_err(|_| format!("invalid digit found in string: {c}"))?,
                None => 1,
            };
            run(host, owner, &format!("give @s {item} {count}"))?;
            Ok(json!({ "ok": true, "given": count }))
        }
        "tp" => {
            // The engine moved the player and cleared its motion and fall; `/tp` does both, and
            // the server's position reaches the client as vanilla's teleport does.
            let to: Vec<f64> = (1..=3)
                .map(|i| {
                    let word = arg(words, i)?;
                    word.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| format!("invalid float literal: {word}"))
                })
                .collect::<Result<_, _>>()?;
            run(host, owner, &format!("tp @s {} {} {}", to[0], to[1], to[2]))?;
            ok()
        }
        "time" => {
            let time: i64 = arg(words, 1)?
                .parse()
                .map_err(|_| format!("invalid digit found in string: {}", words[1]))?;
            run(host, owner, &format!("time set {time}"))?;
            ok()
        }
        "summon" => {
            let baby = words.contains(&"baby");
            let nums: Vec<f64> = words[2.min(words.len())..]
                .iter()
                .filter_map(|w| w.parse().ok())
                .collect();
            let kind = id(arg(words, 1)?);
            let level = owner_level(host, owner)?;
            let at = if nums.len() >= 3 {
                [nums[0], nums[1], nums[2]]
            } else {
                // Three blocks in front of the player.
                let p = owner.entity().position(&*host).ok_or("no player yet")?;
                let yaw = owner
                    .entity()
                    .rotation(&*host)
                    .map_or(0.0, |r| f64::from(r[0]))
                    .to_radians();
                [p[0] - yaw.sin() * 3.0, p[1], p[2] + yaw.cos() * 3.0]
            };
            let entity = level
                .summon(host, &kind, at, Compound::new())
                .map_err(|e| format!("{e:?}"))?
                .ok_or_else(|| format!("could not summon {kind}"))?;
            if baby && let Some(mob) = host.mob(entity) {
                mob.set_baby(host, true);
            }
            Ok(json!({ "ok": true, "id": entity.id() }))
        }
        "mobs" => {
            let radius: f64 = match words.get(1) {
                Some(r) => r.parse().map_err(|_| "invalid float literal".to_string())?,
                None => 64.0,
            };
            mobs(host, owner, radius)
        }
        "hurtlog" => Ok(hurt_log(host, owner)),
        "simulation" => simulation(host, owner, words),
        "setblock" => {
            let at = pos(words, 1)?;
            let state = arg(words, 4).map_err(|_| "missing block".to_string())?;
            let state = id(state);
            let level = owner_level(host, owner)?;
            let CommandResult {
                success, feedback, ..
            } = as_owner(
                host,
                owner,
                &format!("setblock {} {} {} {state}", at[0], at[1], at[2]),
            );
            let now = state_text(host, level, at);
            // Vanilla fails a set that changes nothing; the block is what was asked for then.
            let name = state.split('[').next().unwrap_or(&state);
            if !success && !now.starts_with(name) {
                return Err(feedback.join("\n"));
            }
            Ok(json!({ "ok": true, "block": now }))
        }
        "fill" => {
            let (a, b) = (pos(words, 1)?, pos(words, 4)?);
            let state = id(arg(words, 7).map_err(|_| "missing block".to_string())?);
            // Vanilla's own `/fill` limit applies: at most 32768 blocks
            // (`commandModificationBlockLimit`).
            run(
                host,
                owner,
                &format!(
                    "fill {} {} {} {} {} {} {state}",
                    a[0], a[1], a[2], b[0], b[1], b[2]
                ),
            )?;
            let count: i64 = (0..3).map(|i| i64::from((a[i] - b[i]).abs() + 1)).product();
            Ok(json!({ "ok": true, "count": count }))
        }
        "getblock" => {
            let at = pos(words, 1)?;
            let level = owner_level(host, owner)?;
            Ok(json!({ "block": state_text(host, level, at) }))
        }
        "container" => container(host, owner, words),
        "xp" => {
            let n: i32 = arg(words, 1)?
                .parse()
                .map_err(|_| format!("invalid digit found in string: {}", words[1]))?;
            owner.give_levels(host, n);
            let level = owner.experience(&*host).map_or(0, |x| x.level);
            Ok(json!({ "ok": true, "level": level }))
        }
        "effect" => {
            if arg(words, 1)? == "clear" {
                run(host, owner, "effect clear @s")?;
                return ok();
            }
            let effect = id(arg(words, 1)?);
            let seconds: i32 = arg(words, 2)?
                .parse()
                .map_err(|_| format!("invalid digit found in string: {}", words[2]))?;
            let amp: i32 = match words.get(3) {
                Some(a) => a
                    .parse()
                    .map_err(|_| format!("invalid digit found in string: {a}"))?,
                None => 0,
            };
            run(
                host,
                owner,
                &format!("effect give @s {effect} {seconds} {amp}"),
            )
            .map_err(|_| "unknown effect".to_string())?;
            ok()
        }
        "enchant" => {
            let e = id(arg(words, 1)?);
            let level: u32 = arg(words, 2)?
                .parse()
                .map_err(|_| format!("invalid digit found in string: {}", words[2]))?;
            let selected = owner.selected_slot(&*host).ok_or("no held item")?;
            let shared: &dyn ServerHost = host;
            let held = owner
                .with_inventory(shared, |view| view.get(selected as u32).is_some())
                .unwrap_or(false);
            if !held {
                return Err("no held item".into());
            }
            // `set_enchantments` past the table's levels and compatibility, as the engine
            // enchanted: a book becomes an enchanted book that stores it.
            run(
                host,
                owner,
                &format!(
                    "item modify entity @s weapon.mainhand {{function:\"minecraft:set_enchantments\",enchantments:{{\"{e}\":{level}}},add:true}}"
                ),
            )
            .map_err(|_| format!("unknown enchantment {e}"))?;
            ok()
        }
        "potion" => {
            let item = id(arg(words, 1)?);
            let potion = id(arg(words, 2)?);
            let success = as_owner(
                host,
                owner,
                &format!("give @s {item}[potion_contents={{potion:\"{potion}\"}}] 1"),
            )
            .success;
            Ok(json!({ "ok": success }))
        }
        "lan-status" => Ok(lan_status(host, owner)),
        other => Err(format!("unknown command {other}; try help")),
    }
}

/// `container X Y Z [ITEM COUNT]`.
fn container(host: &mut dyn ServerHost, owner: PlayerRef, words: &[&str]) -> Result<Value, String> {
    let at = pos(words, 1)?;
    let level = owner_level(host, owner)?;
    let items = level
        .capability(host, &ITEMS, at, None)
        .ok_or("no container there")?;
    let read = |host: &mut dyn ServerHost| -> Vec<Value> {
        (0..items.size(host))
            .map(|slot| {
                let Some(resource) = items.resource(host, slot) else {
                    return Value::Null;
                };
                let count = items.amount(host, slot);
                if count == 0 {
                    return Value::Null;
                }
                let item = resource
                    .item()
                    .id(&*host)
                    .unwrap_or("minecraft:air")
                    .to_owned();
                json!({ "item": item, "count": count })
            })
            .collect()
    };
    if let Some(item) = words.get(4) {
        let item = id(item);
        let count: u32 = match words.get(5) {
            Some(c) => c
                .parse()
                .map_err(|_| format!("invalid digit found in string: {c}"))?,
            None => 1,
        };
        let slot = read(host)
            .iter()
            .position(Value::is_null)
            .ok_or("container is full")?;
        run(
            host,
            owner,
            &format!(
                "item replace block {} {} {} container.{slot} with {item} {count}",
                at[0], at[1], at[2]
            ),
        )?;
    }
    Ok(json!({ "slots": read(host) }))
}

/// `mobs [RADIUS]`: the mobs near the owner.
fn mobs(host: &mut dyn ServerHost, owner: PlayerRef, radius: f64) -> Result<Value, String> {
    let level = owner_level(host, owner)?;
    let center = owner.entity().position(&*host).unwrap_or([0.0, 0.0, 0.0]);
    let (mut count, mut projectiles, mut near) = (0usize, 0usize, Vec::new());
    let host: &dyn ServerHost = host;
    let _ = level.visit_all_entities(host, &mut |entity| {
        if host.projectile(entity).is_some() {
            projectiles += 1;
        }
        let Some(mob) = host.mob(entity) else {
            return ControlFlow::Continue(());
        };
        count += 1;
        let Some(p) = entity.position(host) else {
            return ControlFlow::Continue(());
        };
        let d2: f64 = (0..3).map(|i| (p[i] - center[i]).powi(2)).sum();
        if d2 <= radius * radius {
            let living = mob.living();
            let goals: Vec<&str> = mob
                .goals(host)
                .unwrap_or_default()
                .iter()
                .filter(|g| g.running)
                .map(|g| g.id)
                .collect();
            near.push(json!({
                "id": entity.id(),
                "kind": kind_name(host, entity),
                "pos": p,
                "health": living.health(host),
                "baby": living.baby(host).unwrap_or(false),
                "target": mob.target(host).map(|t| t.entity().id()),
                "goals": goals,
            }));
        }
        ControlFlow::Continue(())
    });
    Ok(json!({ "count": count, "near": near, "projectiles": projectiles }))
}

/// `simulation`: the owner level's clock and projectiles; `simulation blocks X1 Y1 Z1 X2 Y2 Z2`:
/// the server's own blocks in a box.
fn simulation(
    host: &mut dyn ServerHost,
    owner: PlayerRef,
    words: &[&str],
) -> Result<Value, String> {
    let level = owner_level(host, owner)?;
    if words.get(1) == Some(&"blocks") {
        let (p, q) = (pos(words, 2)?, pos(words, 5)?);
        let lo = [0, 1, 2].map(|i| p[i].min(q[i]));
        let hi = [0, 1, 2].map(|i| p[i].max(q[i]));
        let volume: i64 = (0..3).map(|i| i64::from(hi[i] - lo[i] + 1)).product();
        if volume > 32768 {
            return Err(format!("{volume} blocks; at most 32768 per request"));
        }
        let mut list = Vec::new();
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        for y in lo[1]..=hi[1] {
            for z in lo[2]..=hi[2] {
                for x in lo[0]..=hi[0] {
                    let Some(state) = level.block_state(&*host, [x, y, z]) else {
                        continue;
                    };
                    if host.block_states().is_air(state) != Some(false) {
                        continue;
                    }
                    let string = host.block_state_string(state).unwrap_or_else(|| "?".into());
                    let block = string.split('[').next().unwrap_or(&string).to_owned();
                    *counts.entry(block).or_insert(0) += 1;
                    list.push(json!([x, y, z, string]));
                }
            }
        }
        return Ok(json!({ "from": lo, "to": hi, "counts": counts, "blocks": list }));
    }
    let mut projectiles = Vec::new();
    let host: &dyn ServerHost = host;
    let _ = level.visit_all_entities(host, &mut |entity| {
        if host.projectile(entity).is_some() {
            projectiles.push(json!({
                "id": entity.id(),
                "kind": kind_name(host, entity),
                "position": entity.position(host),
                "velocity": entity.delta_movement(host),
            }));
        }
        ControlFlow::Continue(())
    });
    Ok(json!({ "game_time": level.game_time(host), "projectiles": projectiles }))
}

/// `lan status`: the hosting state and the guests.
fn lan_status(host: &mut dyn ServerHost, owner: PlayerRef) -> Value {
    if !host.server_is_published() {
        return json!({ "open": false });
    }
    let host: &dyn ServerHost = host;
    let guests: Vec<Value> = host
        .players()
        .server_players()
        .into_iter()
        .filter(|p| p.uuid() != owner.uuid())
        .map(|g| {
            let living = host.living(g.entity());
            let food = g.food(host);
            json!({
                "name": g.name(host),
                "position": g.entity().position(host),
                "game_mode": g.game_mode(host).map(crate::reads::state::game_mode_name),
                "sleeping": living.and_then(|l| l.is_sleeping(host)),
                "health": living.and_then(|l| l.health(host)),
                "absorption": living.and_then(|l| l.absorption(host)),
                "food": food.map(|f| [f64::from(f.level), f64::from(f.saturation), f64::from(f.exhaustion)]),
            })
        })
        .collect();
    json!({
        "open": true,
        "host": owner.name(host),
        "port": Value::Null,
        "guests": guests,
    })
}

// ---- the hurt log -----------------------------------------------------------

/// `living_damage_post`: a player's hurt, or a player's melee hit that landed on a mob, while
/// an agent is connected.
pub fn living_damage_post(
    entity: i32,
    kind: &str,
    source: &HurtSource<'_>,
    container: DamageContainerView<'_>,
) {
    if !AGENT.load(Ordering::Acquire) {
        return;
    }
    if kind != "minecraft:player" {
        // A player's melee blow on a mob (where `Item.hurtEnemy` is called): its cause is the
        // attacking player.
        if source.damage_type == "minecraft:player_attack" {
            let record = json!({ "target": kind, "id": entity, "landed": true });
            lock(&HURT_LOG).attacks.push((source.causing, record));
        }
        return;
    }
    let record = json!({
        "source": source.damage_type,
        "amount": container.original(),
        "blocked": container.blocked(),
        "taken": container.inflicted(),
        "hurt": container.health_damage(),
    });
    lock(&HURT_LOG).hurts.push((entity, record));
}

/// `hurtlog`: what each player logged since the last call, taken out.
fn hurt_log(host: &dyn ServerHost, owner: PlayerRef) -> Value {
    let (hurts, attacks) = {
        let mut log = lock(&HURT_LOG);
        (
            std::mem::take(&mut log.hurts),
            std::mem::take(&mut log.attacks),
        )
    };
    let players: Vec<Value> = host
        .players()
        .server_players()
        .into_iter()
        .map(|p| {
            let name = if p.uuid() == owner.uuid() {
                "host".to_owned()
            } else {
                p.name(host).unwrap_or_default().to_owned()
            };
            let id = p.entity().id() as i32;
            let hurts: Vec<&Value> = hurts.iter().filter(|h| h.0 == id).map(|h| &h.1).collect();
            let attacks: Vec<&Value> = attacks.iter().filter(|a| a.0 == id).map(|a| &a.1).collect();
            json!({ "name": name, "hurts": hurts, "attacks": attacks })
        })
        .collect();
    json!({ "ok": true, "players": players })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uuid_is_written_as_commands_take_it() {
        assert_eq!(
            uuid_text(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef),
            "01234567-89ab-cdef-0123-456789abcdef"
        );
        assert_eq!(uuid_text(1), "00000000-0000-0000-0000-000000000001");
    }

    #[test]
    fn bare_names_are_minecraft_ids() {
        assert_eq!(id("stone"), "minecraft:stone");
        assert_eq!(id("mymod:thing"), "mymod:thing");
    }
}
