//! Acting like a player: `move`, `jump`, `goto`, `break`, `place`, `interact`, `use-item`,
//! `attack`, `drop`, `select`, `open-inventory`, `wait`, `stop`, `look-at`, `turn --over`,
//! `mouse-move` and `chat` (`command` is the server half's, `server.rs`).
//!
//! Gameplay input goes through the vanilla key mappings (`KeyMapping.setDown` and
//! `KeyMapping.click`), as the engine's mapped events did: the client tick's key step then acts
//! on them with all its checks, sending the packets the player's own keys send. Actions that
//! take time run as a task: the command keeps its reply and [`tick`] answers it when the task
//! ends or times out, so `sunrise-ctl break 10 64 3` returns what the block dropped. Turns spread
//! over time ([`Glide`]) advance on frames and ticks both.
//!
//! Nothing here runs per tick or frame unless an endpoint is open; with one open and no task,
//! [`tick`] and [`frame`] each load one atomic. Ticks are the events family's count
//! (`events::ticks`, `state.ticks`).
use crate::events::{current_reply, ticks};
use crate::navigation::{self, Cell, Node, Plan, Progress};
use crate::protocol::Handled;
use crate::reads::entities::{FACES, face_name};
use crate::reads::item_json::{counts, item_id, stack_value};
use crate::reads::state::{in_world, screen_label};
use mod_api::control::ControlReply;
use mod_api::{
    BlockFace, BlockState, ClientHost, ClientModifiers, ClipBlock, ClipFluid, ClipOutcome,
    CollisionContext, CrosshairTarget, EntityRef, HostBlockStates, InteractionAttempt,
    InteractionKey, ItemStack, KeyAction, LevelRef, PlayerRef,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "move DIR SECONDS [--sprint] [--sneak] [--jump]  walk forward|back|left|right",
    "jump                           jump once",
    "goto X Y Z [--near R] [--sprint] [--direct] [--timeout S]  walk to a position along a path",
    "look-at X Y Z | look-at block X Y Z [FACE] | look-at entity ID  [--over S]",
    "turn DYAW DPITCH --over S      rotate the view with mouse motion spread over S seconds",
    "mouse-move DX DY               relative mouse motion, turned like a player's mouse",
    "attack [ID]                    swing at the target (after looking at entity ID)",
    "break X Y Z [--timeout S]      mine a block until it breaks; reports drops and pickups",
    "place X Y Z [--item ITEM] [--sneak]  place the held (or given) item at a position",
    "interact X Y Z [FACE] [--sneak]  right-click a block (open a door, chest, crafting table...)",
    "use-item [--hold S]            right-click with the held item (eat, drink, throw, draw a bow)",
    "select SLOT|ITEM               select a hotbar slot (1-9) or the hotbar slot holding ITEM",
    "drop [all]                     drop one of the held item (all: the stack)",
    "open-inventory                 open the inventory screen",
    "chat TEXT                      send a chat line or /command as if typed",
    "wait TICKS                     wait for game ticks to pass (held keys stay held)",
    "stop                           cancel the running action and release every key",
];

/// `require_world`'s refusal (control.rs).
const REQUIRE_WORLD: &str = "no world open; use: open WORLD [SEED] [creative]";

/// The vanilla mappings a task holds (`key.forward` is W, `key.sneak` Shift ...), let go when it
/// ends.
const MOVE_KEYS: [&str; 7] = [
    "key.forward",
    "key.back",
    "key.left",
    "key.right",
    "key.jump",
    "key.sneak",
    "key.sprint",
];

/// A task, a turn or a drop is waiting: the per-frame check reads only this.
static BUSY: AtomicBool = AtomicBool::new(false);
static AGENT: Mutex<Agent> = Mutex::new(Agent {
    task: None,
    glide: None,
    drops: Vec::new(),
    steps: 0,
    stale_click: None,
});

/// The running task's name (`goto`, `break`, `wait`...), as `state.busy` reports it.
pub fn busy() -> Option<&'static str> {
    if !BUSY.load(Ordering::Acquire) {
        return None;
    }
    agent().task.as_ref().map(|t| t.name)
}

struct Agent {
    task: Option<Task>,
    glide: Option<Glide>,
    /// `drop`s waiting for the tick that throws the stack.
    drops: Vec<(ControlReply, Value)>,
    /// Frames and ticks seen while a turn runs: a turn replies after one that follows its motion.
    steps: u64,
    /// The tick an ended `attack ID` left its click queued at: that click is dropped when the
    /// keybinds take it (on the next tick), so it never acts without its target check.
    stale_click: Option<u64>,
}

impl Agent {
    fn busy(&self) -> bool {
        self.task.is_some()
            || self.glide.is_some()
            || !self.drops.is_empty()
            || self.stale_click.is_some()
    }

    /// The running task ends: an `attack ID` click still queued must not fire later.
    fn end_task(&mut self, kind: &TaskKind) {
        if matches!(
            kind,
            TaskKind::Attack {
                aim: AttackAim::Clicked,
                ..
            }
        ) {
            self.stale_click = Some(ticks());
        }
    }
}

/// Where `attack ID`'s click is, from the turn to the tick that takes it. Each tick picks before
/// its input, so the click queued after one tick's pick is taken with the next tick's pick,
/// which can hold another entity.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AttackAim {
    /// `attack` with no ID: no target to check.
    None,
    /// Turned to the entity at this tick: the reach check waits for the next tick's pick.
    Turned(u64),
    /// Clicked: the click waits in the attack mapping's queue.
    Clicked,
    /// The entity the pick held when the tick's input took the click (and dropped it unless
    /// that is the ID).
    Taken(Option<u32>),
}

/// `interaction_key_mapping_triggered`: an attack click is about to act on the tick's
/// crosshair target. Whether to cancel it (lib answers `Flow::Cancel`): the click an
/// `attack ID` made is dropped when the pick holds another entity than the ID, as the engine
/// dropped it, and so is a click an ended `attack ID` left queued. Other clicks (the player's,
/// held mining) go on. With no task or turn running this loads one atomic.
pub fn on_interaction_triggered(
    host: &dyn ClientHost,
    key: InteractionKey,
    attempt: InteractionAttempt,
) -> bool {
    if !BUSY.load(Ordering::Acquire)
        || key != InteractionKey::Attack
        || attempt != InteractionAttempt::Press
    {
        return false;
    }
    let mut agent = agent();
    if agent.stale_click.take().is_some() {
        settle(&agent);
        return true;
    }
    let Some(Task {
        kind: TaskKind::Attack { id, aim, .. },
        ..
    }) = agent.task.as_mut()
    else {
        return false;
    };
    if *aim != AttackAim::Clicked {
        return false;
    }
    let picked = host
        .local_player()
        .and_then(|p| p.entity().eye_position(host))
        .and_then(|eye| mob_hit(host, eye))
        .map(|(e, _)| e.id());
    *aim = AttackAim::Taken(picked);
    picked != *id
}

fn agent() -> MutexGuard<'static, Agent> {
    AGENT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Store the agent back, and whether anything waits.
fn settle(agent: &Agent) {
    BUSY.store(agent.busy(), Ordering::Release);
}

/// Words of a command line: positional values and `--flag [value]` options.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Args<'a> {
    pub pos: Vec<&'a str>,
    pub flags: HashMap<&'a str, Option<&'a str>>,
}

/// Options that take a value (`--timeout 10` or `--timeout=10`).
const VALUE_FLAGS: &[&str] = &["timeout", "near", "item", "radius", "hold", "face", "over"];

pub(crate) fn parse_args<'a>(words: &[&'a str]) -> Args<'a> {
    let mut args = Args::default();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if let Some(flag) = w.strip_prefix("--") {
            if let Some((k, v)) = flag.split_once('=') {
                args.flags.insert(k, Some(v));
            } else if VALUE_FLAGS.contains(&flag) && i + 1 < words.len() {
                args.flags.insert(flag, Some(words[i + 1]));
                i += 1;
            } else {
                args.flags.insert(flag, None);
            }
        } else {
            args.pos.push(w);
        }
        i += 1;
    }
    args
}

impl Args<'_> {
    fn has(&self, flag: &str) -> bool {
        self.flags.contains_key(flag)
    }
    fn num(&self, flag: &str, default: f64) -> Result<f64, String> {
        match self.flags.get(flag) {
            Some(Some(v)) => v
                .parse()
                .map_err(|e: std::num::ParseFloatError| e.to_string()),
            Some(None) => Err(format!("--{flag} needs a value")),
            None => Ok(default),
        }
    }
    fn get(&self, i: usize, what: &str) -> Result<&str, String> {
        self.pos
            .get(i)
            .copied()
            .ok_or_else(|| format!("missing {what}"))
    }
    fn f64(&self, i: usize, what: &str) -> Result<f64, String> {
        let v = self.get(i, what)?;
        v.parse()
            .map_err(|_| format!("{what} must be a number, not {v}"))
    }
    /// X or Z of a goto target: a whole number names a block, so aim at its centre the way the
    /// player stands in it; a decimal is an exact position.
    fn column(&self, i: usize, what: &str) -> Result<f64, String> {
        let v = self.f64(i, what)?;
        Ok(if whole(self.get(i, what)?) {
            v + 0.5
        } else {
            v
        })
    }
    fn i32(&self, i: usize, what: &str) -> Result<i32, String> {
        let v = self.get(i, what)?;
        v.parse()
            .map_err(|_| format!("{what} must be an integer, not {v}"))
    }
    fn block_pos(&self, from: usize) -> Result<[i32; 3], String> {
        Ok([
            self.i32(from, "X")?,
            self.i32(from + 1, "Y")?,
            self.i32(from + 2, "Z")?,
        ])
    }
}

pub(crate) fn namespaced(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

/// The API's faces as the directions they face.
const BLOCK_FACES: [(BlockFace, [i32; 3]); 6] = [
    (BlockFace::Down, [0, -1, 0]),
    (BlockFace::Up, [0, 1, 0]),
    (BlockFace::North, [0, 0, -1]),
    (BlockFace::South, [0, 0, 1]),
    (BlockFace::West, [-1, 0, 0]),
    (BlockFace::East, [1, 0, 0]),
];

fn face_dir(name: &str) -> Result<[i32; 3], String> {
    FACES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, d)| *d)
        .ok_or_else(|| format!("unknown face {name} (down up north south west east)"))
}

fn block_face_dir(face: BlockFace) -> Option<[i32; 3]> {
    BLOCK_FACES
        .iter()
        .find(|(f, _)| *f == face)
        .map(|(_, d)| *d)
}

fn add(a: [i32; 3], b: [i32; 3]) -> [i32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn whole(v: &str) -> bool {
    !v.contains(['.', 'e', 'E'])
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    crate::world::distance(a, b)
}

/// Minecraft's yaw and pitch facing from `eye` towards `at` (yaw 0 faces +Z, 90 faces -X;
/// positive pitch looks down).
fn yaw_pitch(eye: [f64; 3], at: [f64; 3]) -> (f32, f32) {
    let d = [at[0] - eye[0], at[1] - eye[1], at[2] - eye[2]];
    let horizontal = (d[0] * d[0] + d[2] * d[2]).sqrt();
    (
        (-d[0]).atan2(d[2]).to_degrees() as f32,
        (-d[1]).atan2(horizontal).to_degrees() as f32,
    )
}

/// `Entity.calculateViewVector`.
fn view_vector(yaw: f32, pitch: f32) -> [f64; 3] {
    let f = f64::from(pitch).to_radians();
    let g = -f64::from(yaw).to_radians();
    [g.sin() * f.cos(), -f.sin(), g.cos() * f.cos()]
}

/// Item counts that changed between two inventories (positive: gained).
fn delta(before: &BTreeMap<String, i64>, after: &BTreeMap<String, i64>) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for key in before.keys().chain(after.keys()) {
        let d = after.get(key).copied().unwrap_or(0) - before.get(key).copied().unwrap_or(0);
        if d != 0 {
            out.insert(key.clone(), d);
        }
    }
    out
}

/// The degrees `Entity.turn` turns per unit of mouse motion (`MouseHandler.turnPlayer`:
/// `(sensitivity * 0.6 + 0.2)^3 * 8`, then 0.15 degrees a unit).
fn degrees_per_count(sensitivity: f64) -> f64 {
    let ss = sensitivity * f64::from(0.6f32) + f64::from(0.2f32);
    0.15 * ss * ss * ss * 8.0
}

fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    0.5 - 0.5 * (std::f64::consts::PI * t).cos()
}

// ---- reads ----

fn player(host: &dyn ClientHost) -> Result<PlayerRef, String> {
    in_world(host)
}

/// The world has to be open, with no screen over it.
fn require_playing_screen(host: &dyn ClientHost) -> Result<PlayerRef, String> {
    let player = player(host)?;
    if !host.playing() {
        return Err(format!(
            "the {} screen is open; close it first (close, or click-button)",
            screen_label(host)
        ));
    }
    Ok(player)
}

fn level_of(host: &dyn ClientHost, player: PlayerRef) -> Result<LevelRef, String> {
    player
        .entity()
        .level(host)
        .ok_or_else(|| in_world(host).err().unwrap_or_default())
}

fn eye(host: &dyn ClientHost, player: PlayerRef) -> Result<[f64; 3], String> {
    player
        .entity()
        .eye_position(host)
        .ok_or_else(|| "no player".to_owned())
}

fn position(host: &dyn ClientHost) -> [f64; 3] {
    host.local_player()
        .and_then(|p| p.entity().position(host))
        .unwrap_or([0.0; 3])
}

fn rotation(host: &dyn ClientHost) -> (f32, f32) {
    host.local_player()
        .and_then(|p| p.entity().rotation(host))
        .map_or((0.0, 0.0), |[yaw, pitch]| (yaw, pitch))
}

fn on_ground(host: &dyn ClientHost) -> bool {
    host.local_player()
        .and_then(|p| p.entity().on_ground(host))
        .unwrap_or(false)
}

/// How far the player reaches blocks (`Player.blockInteractionRange`).
fn reach(host: &dyn ClientHost, player: PlayerRef) -> Result<f64, String> {
    host.living(player.entity())
        .and_then(|l| l.attribute_value(host, "minecraft:block_interaction_range"))
        .ok_or_else(|| "no player".to_owned())
}

fn block_state(host: &dyn ClientHost, level: LevelRef, pos: [i32; 3]) -> Option<BlockState> {
    level.block_state(host, pos)
}

fn is_air(host: &dyn ClientHost, state: Option<BlockState>) -> bool {
    state.is_none_or(|s| host.block_states().is_air(s) != Some(false))
}

/// A bare fluid: water or lava itself, not a block holding it (a waterlogged one or kelp).
fn bare_fluid(host: &dyn ClientHost, state: BlockState) -> bool {
    let states = host.block_states();
    state.fluid_state(&states).is_some_and(|f| !f.is_empty())
        && states.is_liquid_block_container(state) == Some(false)
}

fn has_fluid(host: &dyn ClientHost, state: BlockState) -> bool {
    state
        .fluid_state(&host.block_states())
        .is_some_and(|f| !f.is_empty())
}

fn block_id(host: &dyn ClientHost, state: Option<BlockState>) -> String {
    crate::world::names(host, state).0
}

fn state_string(host: &dyn ClientHost, state: Option<BlockState>) -> String {
    crate::world::names(host, state).1
}

/// The inventory's slot `slot` (0..35 main, 36..39 armour, 40 offhand).
fn slot_stack(host: &dyn ClientHost, player: PlayerRef, slot: u32) -> Option<ItemStack> {
    player
        .with_inventory(host, |inv| inv.get(slot).and_then(|s| s.project()))
        .flatten()
}

fn held(host: &dyn ClientHost, player: PlayerRef) -> Option<ItemStack> {
    let slot = player.selected_slot(host)?;
    slot_stack(host, player, u32::try_from(slot).ok()?)
}

fn held_value(host: &dyn ClientHost, player: PlayerRef) -> Value {
    held(host, player).map_or(Value::Null, |s| stack_value(host, &s))
}

/// Every item the player has: the inventory, armour, offhand and the carried stack.
fn inventory_counts(host: &dyn ClientHost, player: PlayerRef) -> BTreeMap<String, i64> {
    let mut stacks: Vec<ItemStack> = player
        .with_inventory(host, |inv| {
            inv.iter().filter_map(|(_, s)| s.project()).collect()
        })
        .unwrap_or_default();
    if let Some(Some(carried)) = player.container_menu(host).and_then(|m| m.carried(host)) {
        stacks.push(carried);
    }
    counts(host, stacks.iter())
}

/// An entity's centre: the middle of its box.
fn centre(host: &dyn ClientHost, entity: EntityRef) -> Option<[f64; 3]> {
    let [lo, hi] = entity.bounding_box(host)?;
    Some([0, 1, 2].map(|i| (lo[i] + hi[i]) / 2.0))
}

fn health(host: &dyn ClientHost, entity: EntityRef) -> Option<f32> {
    host.living(entity).and_then(|l| l.health(host))
}

/// The entity under the crosshair (`Minecraft.hitResult`) and how far the eye is from where it
/// was hit.
fn mob_hit(host: &dyn ClientHost, eye: [f64; 3]) -> Option<(EntityRef, f64)> {
    match host.crosshair_target()? {
        CrosshairTarget::Entity { entity, point } => Some((entity, dist(eye, point))),
        // `CrosshairTarget::Block`, or a kind added later (the enum is non-exhaustive): no entity.
        _ => None,
    }
}

/// The first block a ray from the eye stops at within `range`, and the face it entered.
fn clip(
    host: &dyn ClientHost,
    level: LevelRef,
    player: PlayerRef,
    eye: [f64; 3],
    dir: [f64; 3],
    range: f64,
) -> Option<([i32; 3], [i32; 3], [f64; 3])> {
    let to = [0, 1, 2].map(|i| eye[i] + dir[i] * range);
    let outcome = level.clip(
        host,
        eye,
        to,
        ClipBlock::Outline,
        ClipFluid::None,
        CollisionContext::Entity(player.entity()),
    );
    if let Ok(ClipOutcome::Hit(hit)) = outcome
        && !hit.miss
    {
        return Some((hit.block, block_face_dir(hit.face)?, hit.location));
    }
    None
}

/// The block under the crosshair along the current view, within reach.
fn pick(host: &dyn ClientHost) -> Option<([i32; 3], [i32; 3], [f64; 3])> {
    let player = host.local_player()?;
    let level = player.entity().level(host)?;
    let eye = player.entity().eye_position(host)?;
    let (yaw, pitch) = rotation(host);
    clip(
        host,
        level,
        player,
        eye,
        view_vector(yaw, pitch),
        reach(host, player).ok()?,
    )
}

/// Item entities near `centre` (within `radius` on each axis), with their stacks.
fn items_near(
    host: &dyn ClientHost,
    level: LevelRef,
    centre: [f64; 3],
    radius: f64,
) -> Vec<(u32, [f64; 3], ItemStack)> {
    let mut found = Vec::new();
    let min = centre.map(|v| v - radius);
    let max = centre.map(|v| v + radius);
    let _ = level.visit_entities_in(host, min, max, &mut |entity| {
        if let Some(item) = host.item_entity(entity)
            && let Some(Some(stack)) = item.with_stack(host, |s| s.project())
        {
            found.push((entity.id(), entity.position(host).unwrap_or(centre), stack));
        }
        ControlFlow::Continue(())
    });
    found
}

// ---- input ----

/// Hold a vanilla mapping down (`KeyMapping.setDown(true)`), unless it already is: a toggle
/// mapping (sneak, sprint) flips on each `true`.
fn hold(host: &mut dyn ClientHost, name: &str) {
    if let Ok(m) = host.vanilla_key_mapping(name)
        && !matches!(m.is_down(host), Ok(true))
    {
        let _ = m.set_down(host, true);
    }
}

fn let_go(host: &mut dyn ClientHost, name: &str) {
    if let Ok(m) = host.vanilla_key_mapping(name) {
        let _ = m.set_down(host, false);
    }
}

fn is_down(host: &dyn ClientHost, name: &str) -> bool {
    host.vanilla_key_mapping(name)
        .is_ok_and(|m| matches!(m.is_down(host), Ok(true)))
}

/// A left (`key.attack`) or right (`key.use`) click as the mouse makes it: a press holds the
/// mapping and adds a click, a release lets it go.
fn mouse(host: &mut dyn ClientHost, name: &str, pressed: bool) -> Result<(), String> {
    let m = host
        .vanilla_key_mapping(name)
        .map_err(|e| format!("{e:?}"))?;
    m.set_down(host, pressed).map_err(|e| format!("{e:?}"))?;
    if pressed {
        m.click(host).map_err(|e| format!("{e:?}"))?;
    }
    Ok(())
}

fn release_agent_keys(host: &mut dyn ClientHost) {
    for k in MOVE_KEYS {
        let_go(host, k);
    }
    if is_down(host, "key.attack") {
        let _ = mouse(host, "key.attack", false);
    }
    if is_down(host, "key.use") {
        let _ = mouse(host, "key.use", false);
    }
}

/// Point the view at `at` from the eye.
fn face_point(host: &mut dyn ClientHost, player: PlayerRef, at: [f64; 3]) -> Result<(), String> {
    let eye = eye(host, player)?;
    let (yaw, pitch) = yaw_pitch(eye, at);
    host.set_local_rotation(yaw, pitch.clamp(-90.0, 90.0))
        .map_err(|e| format!("{e:?}"))
}

/// Aim at a face of `pos` the crosshair can reach; the face hit.
fn aim_block(
    host: &mut dyn ClientHost,
    player: PlayerRef,
    pos: [i32; 3],
    face: Option<[i32; 3]>,
) -> Result<[i32; 3], String> {
    let eye = eye(host, player)?;
    let level = level_of(host, player)?;
    let range = reach(host, player)?;
    let centre = pos.map(|v| f64::from(v) + 0.5);
    let mut faces: Vec<[i32; 3]> = match face {
        Some(f) => vec![f],
        None => FACES.iter().map(|(_, d)| *d).collect(),
    };
    // Faces turned towards the eye first, nearest first.
    faces.sort_by(|a, b| {
        let point = |f: &[i32; 3]| [0, 1, 2].map(|i| centre[i] + f64::from(f[i]) * 0.45);
        dist(eye, point(a)).total_cmp(&dist(eye, point(b)))
    });
    // The first other block a ray stopped at, to name what is in the way.
    let mut in_the_way: Option<[i32; 3]> = None;
    for f in faces {
        for inset in [0.45, 0.3, 0.0] {
            let point = [0, 1, 2].map(|i| centre[i] + f64::from(f[i]) * inset);
            let (yaw, pitch) = yaw_pitch(eye, point);
            let hit = clip(host, level, player, eye, view_vector(yaw, pitch), range);
            if let Some((at, hit_face, _)) = hit
                && at == pos
                && (face.is_none() || hit_face == f)
            {
                host.set_local_rotation(yaw, pitch)
                    .map_err(|e| format!("{e:?}"))?;
                return Ok(hit_face);
            }
            if let Some((at, _, _)) = hit
                && at != pos
            {
                in_the_way.get_or_insert(at);
            }
        }
    }
    let d = dist(eye, centre);
    if d > range + 0.9 {
        return Err(format!(
            "block {pos:?} is {d:.1} blocks away, out of reach ({range:.1}); goto it first"
        ));
    }
    if let Some(p) = in_the_way {
        let name = block_id(host, block_state(host, level, p));
        return Err(format!(
            "no face of block {pos:?} is visible from here: {name} at {p:?} is in the way"
        ));
    }
    Err(format!("no face of block {pos:?} is visible from here"))
}

/// Select the hotbar slot holding `item`.
fn select_item(host: &mut dyn ClientHost, player: PlayerRef, item: &str) -> Result<u8, String> {
    let is = |host: &dyn ClientHost, slot: u32| {
        slot_stack(host, player, slot).is_some_and(|s| s.item().id(host) == Some(item))
    };
    if let Some(i) = (0..9u8).find(|&i| is(host, u32::from(i))) {
        host.select_hotbar_slot(i).map_err(|e| format!("{e:?}"))?;
        return Ok(i);
    }
    if (9..36).any(|i| is(host, i)) {
        return Err(format!(
            "{item} is in the main inventory, not the hotbar; move it with open-inventory and click-slot"
        ));
    }
    Err(format!("no {item} in the inventory"))
}

/// The walking cells around a node, as the path planner reads them; `None` in an unloaded chunk.
fn cell(host: &dyn ClientHost, level: LevelRef, n: Node) -> Option<Cell> {
    if !level.is_loaded(host, n) {
        return None;
    }
    let Some(state) = block_state(host, level, n) else {
        return Some(Cell::default());
    };
    let states = host.block_states();
    Some(Cell {
        solid: states.collision_is_full_block(state) == Some(true)
            || states.is_solid(state) == Some(true),
        fluid: has_fluid(host, state),
        lava: block_id(host, Some(state)) == "minecraft:lava",
    })
}

fn find_path(
    host: &dyn ClientHost,
    level: LevelRef,
    from: Node,
    goal: [f64; 3],
    near: f64,
    blocked: &[(Node, Node)],
) -> Option<Plan> {
    navigation::find_path(from, goal, near, blocked, |n| cell(host, level, n))
}

// ---- tasks ----

struct Task {
    kind: TaskKind,
    reply: ControlReply,
    deadline: Instant,
    name: &'static str,
}

enum TaskKind {
    /// Hold mappings until a deadline.
    Move {
        keys: Vec<&'static str>,
        until: Instant,
        from: [f64; 3],
    },
    Wait {
        until_tick: u64,
    },
    Jump {
        release_tick: u64,
        from_y: f64,
    },
    Goto(Box<Goto>),
    Break(Box<Break>),
    /// A right click on a block or a placement: report after a few ticks.
    Click {
        pos: Option<[i32; 3]>,
        before: Option<BlockState>,
        inventory: BTreeMap<String, i64>,
        report_tick: u64,
        release: Option<Instant>,
        place: bool,
        /// `--sneak`: the click waits until the sneak mapping has been held.
        sneak: Option<SneakClick>,
    },
    Attack {
        id: Option<u32>,
        health: Option<f32>,
        report_tick: u64,
        aim: AttackAim,
    },
}

impl TaskKind {
    /// Whether the mappings are let go when the task ends. A wait holds nothing, so what
    /// `key w down` pressed stays down through it.
    fn releases_input(&self) -> bool {
        !matches!(self, TaskKind::Wait { .. })
    }
}

struct Goto {
    target: [f64; 3],
    near: f64,
    sprint: bool,
    path: Plan,
    blocked: Vec<(Node, Node)>,
    progress: Progress,
    next: usize,
    /// Tick of the last waypoint progress, and stuck recoveries so far.
    progress_tick: u64,
    replans: u32,
    jump_until: u64,
    warning: Option<String>,
}

struct Break {
    pos: [i32; 3],
    before: BlockState,
    items_before: HashSet<u32>,
    inventory: BTreeMap<String, i64>,
    started_tick: u64,
    /// Set once the block changed: collect drops until this tick.
    collect_until: Option<u64>,
    broke_tick: u64,
    drops: BTreeMap<u32, ItemStack>,
}

/// A right click made while sneaking (placing against a crafting table or a chest instead of
/// opening it): the sneak mapping is held for a couple of ticks first, so the server has the
/// player's shift state before the click.
struct SneakClick {
    /// Not clicked yet: click on this tick.
    click_tick: Option<u64>,
    /// The block (and face) to aim at again, as sneaking lowers the eye.
    aim: Option<([i32; 3], Option<[i32; 3]>)>,
    hold: f64,
}

/// A turn spread over time (`mouse-move`, `turn --over`, `look-at --over`), eased, through
/// `Entity.turn` as `MouseHandler.turnPlayer` turns the player.
struct Glide {
    /// The whole motion in mouse units, as replied.
    motion: (f64, f64),
    /// The same motion in `Entity.turn` units, and the share of it turned so far.
    turn: (f64, f64),
    fed: f64,
    started: Instant,
    over: Duration,
    /// The step count at the start: a turn with no motion replies after the next step.
    start_step: u64,
    /// The step count when motion was last fed: the reply waits for a step after it.
    fed_step: u64,
    deadline: Instant,
    reply: ControlReply,
    /// What `look-at` aimed at, reported once the turn is done.
    aim: Option<&'static str>,
}

fn start_task(
    agent: &mut Agent,
    name: &'static str,
    kind: TaskKind,
    timeout: f64,
) -> Result<Handled, String> {
    agent.task = Some(Task {
        kind,
        reply: current_reply()?,
        deadline: Instant::now() + Duration::from_secs_f64(timeout.clamp(0.05, 3600.0)),
        name,
    });
    settle(agent);
    Ok(Handled::Deferred)
}

/// Mouse motion turns the view only in the world with no screen open.
fn turning(host: &dyn ClientHost, agent: &Agent) -> Result<PlayerRef, String> {
    let player = require_playing_screen(host)?;
    if agent.glide.is_some() {
        return Err("already turning; wait for it or send stop".into());
    }
    Ok(player)
}

fn start_glide(
    host: &mut dyn ClientHost,
    agent: &mut Agent,
    motion: (f64, f64),
    turn: (f64, f64),
    over: f64,
    aim: Option<&'static str>,
) -> Result<Handled, String> {
    if !over.is_finite() || !(0.0..=60.0).contains(&over) {
        return Err("--over takes 0 to 60 seconds".into());
    }
    if !(motion.0.is_finite() && motion.1.is_finite()) {
        return Err("the motion must be finite".into());
    }
    let now = Instant::now();
    let over = Duration::from_secs_f64(over);
    agent.glide = Some(Glide {
        motion,
        turn,
        fed: 0.0,
        started: now,
        over,
        start_step: agent.steps,
        fed_step: agent.steps,
        deadline: now + over + Duration::from_secs(10),
        reply: current_reply()?,
        aim,
    });
    advance_glide(host, agent);
    settle(agent);
    Ok(Handled::Deferred)
}

/// The mouse motion (and `Entity.turn` motion) that turns the view by these degrees.
fn motion_for_turn(host: &dyn ClientHost, dyaw: f64, dpitch: f64) -> ((f64, f64), (f64, f64)) {
    let options = host.input_options();
    let per_count = degrees_per_count(f64::from(options.sensitivity));
    let flip = |inverted: bool| if inverted { -1.0 } else { 1.0 };
    (
        (
            dyaw / per_count * flip(options.invert_x),
            dpitch / per_count * flip(options.invert_y),
        ),
        (dyaw / 0.15, dpitch / 0.15),
    )
}

/// The `Entity.turn` motion mouse motion makes (`MouseHandler.turnPlayer`).
fn turn_for_motion(host: &dyn ClientHost, dx: f64, dy: f64) -> (f64, f64) {
    let options = host.input_options();
    let per_unit = degrees_per_count(f64::from(options.sensitivity)) / 0.15;
    let flip = |inverted: bool| if inverted { -1.0 } else { 1.0 };
    (
        dx * per_unit * flip(options.invert_x),
        dy * per_unit * flip(options.invert_y),
    )
}

/// Feed the motion due by now (eased over the turn's time); reply once all of it has been
/// turned and a step (a frame or a tick) followed, or with no motion once a step has passed.
fn advance_glide(host: &mut dyn ClientHost, agent: &mut Agent) {
    let Some(mut g) = agent.glide.take() else {
        return;
    };
    let (yaw, pitch) = rotation(host);
    if let Err(e) = require_playing_screen(host) {
        g.reply.send(
            json!({ "error": format!("stopped turning: {e}"), "yaw": yaw, "pitch": pitch })
                .to_string(),
        );
        return;
    }
    let now = Instant::now();
    let t = if g.over.is_zero() {
        1.0
    } else {
        now.duration_since(g.started).as_secs_f64() / g.over.as_secs_f64()
    };
    let due = ease_in_out(t);
    if due > g.fed && g.turn != (0.0, 0.0) {
        let share = due - g.fed;
        host.turn_player(g.turn.0 * share, g.turn.1 * share);
        g.fed = due;
        g.fed_step = agent.steps;
    }
    let turned = if g.turn == (0.0, 0.0) {
        agent.steps > g.start_step
    } else {
        agent.steps > g.fed_step
    };
    if t >= 1.0 && turned {
        let (yaw, pitch) = rotation(host);
        let mut v = json!({
            "ok": true,
            "yaw": yaw,
            "pitch": pitch,
            "motion": [g.motion.0, g.motion.1],
        });
        if g.aim.is_some_and(|aim| matches!(aim, "block" | "entity")) {
            v["target"] = crate::reads::entities::looking_at(host);
        }
        g.reply.send(v.to_string());
        return;
    }
    if now >= g.deadline {
        g.reply.send(
            json!({ "error": "no frame was drawn to turn the view", "yaw": yaw, "pitch": pitch })
                .to_string(),
        );
        return;
    }
    agent.glide = Some(g);
}

/// Once a frame while an endpoint is open: a turn feeds its motion.
pub fn frame(host: &mut dyn ClientHost) {
    if !BUSY.load(Ordering::Acquire) {
        return;
    }
    let mut agent = agent();
    if agent.glide.is_some() {
        agent.steps += 1;
        advance_glide(host, &mut agent);
    }
    settle(&agent);
}

/// Once a client tick (`client_tick_post`, after the events family counted it) while an
/// endpoint is open: the running task, turn and drops advance.
pub fn tick(host: &mut dyn ClientHost) {
    if !BUSY.load(Ordering::Acquire) {
        return;
    }
    let mut agent = agent();
    // A stale click the keybinds didn't take on the tick after it was queued is gone.
    if agent.stale_click.is_some_and(|at| ticks() > at + 1) {
        agent.stale_click = None;
    }
    // A drop's stack left with the tick's keybinds.
    for (reply, before) in std::mem::take(&mut agent.drops) {
        let held = host
            .local_player()
            .map_or(Value::Null, |p| held_value(host, p));
        reply.send(json!({ "ok": true, "dropped_from": before, "held": held }).to_string());
    }
    if agent.glide.is_some() {
        agent.steps += 1;
        advance_glide(host, &mut agent);
    }
    if let Some(mut task) = agent.task.take() {
        let timed_out = Instant::now() >= task.deadline;
        match step_task(host, &mut task.kind, timed_out) {
            Some(value) => {
                agent.end_task(&task.kind);
                if task.kind.releases_input() {
                    release_agent_keys(host);
                }
                task.reply.send(value.to_string());
            }
            None => agent.task = Some(task),
        }
    }
    settle(&agent);
}

/// One tick of a task: Some(reply) when it is over.
fn step_task(host: &mut dyn ClientHost, kind: &mut TaskKind, timed_out: bool) -> Option<Value> {
    let ticks = ticks();
    // Leaving the world (death, the title) ends movement tasks.
    let player = host.local_player();
    let interrupted = match player {
        None => Some("the world closed"),
        Some(p) if p.entity().is_alive(host) == Some(false) => Some("the player died"),
        Some(_) => None,
    };
    match kind {
        TaskKind::Move { keys, until, from } => {
            if let Some(why) = interrupted {
                return Some(json!({ "error": why, "position": position(host) }));
            }
            for &k in keys.iter() {
                hold(host, k);
            }
            if Instant::now() < *until && !timed_out {
                return None;
            }
            let to = position(host);
            Some(json!({ "ok": true, "from": from, "position": to, "moved": dist(*from, to) }))
        }
        TaskKind::Wait { until_tick } => {
            if ticks >= *until_tick {
                Some(json!({ "ok": true, "ticks": ticks }))
            } else if timed_out {
                Some(json!({ "error": "game ticks are not advancing (paused?)", "ticks": ticks }))
            } else {
                None
            }
        }
        TaskKind::Jump {
            release_tick,
            from_y,
        } => {
            if ticks >= *release_tick || timed_out {
                let_go(host, "key.jump");
                if on_ground(host) || timed_out {
                    return Some(
                        json!({ "ok": true, "from_y": from_y, "position": position(host) }),
                    );
                }
            }
            None
        }
        TaskKind::Goto(goto) => {
            if let Some(why) = interrupted {
                return Some(json!({ "error": why, "position": position(host) }));
            }
            if !host.playing() {
                return Some(json!({
                    "error": format!("the {} screen opened", screen_label(host)),
                    "position": position(host),
                }));
            }
            step_goto(host, goto, timed_out)
        }
        TaskKind::Break(b) => step_break(host, b, timed_out, interrupted),
        TaskKind::Click {
            pos,
            before,
            inventory,
            report_tick,
            release,
            place,
            sneak,
        } => {
            if let Some(s) = sneak
                && let Some(at) = s.click_tick
            {
                if ticks < at && !timed_out && interrupted.is_none() {
                    return None;
                }
                s.click_tick = None;
                if interrupted.is_none() && !timed_out {
                    if let (Some((p, f)), Some(player)) = (s.aim, player) {
                        let _ = aim_block(host, player, p, f);
                    }
                    let _ = mouse(host, "key.use", true);
                    if s.hold > 0.0 {
                        *release = Some(Instant::now() + Duration::from_secs_f64(s.hold));
                    } else {
                        let _ = mouse(host, "key.use", false);
                    }
                    *report_tick = ticks + 2;
                    return None;
                }
            }
            if let Some(at) = release {
                if Instant::now() < *at && !timed_out && interrupted.is_none() {
                    return None;
                }
                let _ = mouse(host, "key.use", false);
                *release = None;
                *report_tick = ticks + 2;
            }
            if ticks < *report_tick && !timed_out {
                return None;
            }
            let level = player.and_then(|p| p.entity().level(host));
            let now = |p: [i32; 3]| level.and_then(|l| block_state(host, l, p));
            let changed = match (*pos, *before) {
                (Some(p), Some(b)) => now(p) != Some(b),
                _ => false,
            };
            // A client of a server sees the block once the server's answer comes.
            if *place && !changed && ticks < *report_tick + 20 && !timed_out {
                return None;
            }
            let counts_now = player.map(|p| inventory_counts(host, p));
            // Likewise a block's menu (crafting table, furnace, chest) opens once the server's
            // open-screen packet comes: wait for it while nothing else came of the click yet.
            if !*place
                && pos.is_some()
                && !changed
                && host.playing()
                && counts_now.as_ref() == Some(inventory)
                && ticks < *report_tick + 20
                && !timed_out
            {
                return None;
            }
            if sneak.is_some() {
                let_go(host, "key.sneak");
            }
            let after = match (*pos, level) {
                (Some(p), Some(l)) => crate::world::block_json(host, l, p),
                _ => Value::Null,
            };
            let used = delta(inventory, &counts_now.unwrap_or_default());
            let mut v = json!({
                "ok": !*place || changed,
                "block_before": before.map(|b| state_string(host, Some(b))),
                "block": after,
                "changed": changed,
                "inventory_change": used,
                "screen": screen_label(host),
            });
            if *place && !changed {
                // The player's own box (0.6 wide, 1.8 high) in the cell is the usual reason:
                // say so.
                let p = position(host);
                let player_inside = pos.is_some_and(|b| {
                    (0..3).all(|i| {
                        let (lo, hi) = if i == 1 {
                            (p[1], p[1] + 1.8)
                        } else {
                            (p[i] - 0.3, p[i] + 0.3)
                        };
                        lo < f64::from(b[i]) + 1.0 && hi > f64::from(b[i])
                    })
                });
                v["error"] = json!(if player_inside {
                    "the block did not change: the player is standing in that cell; move out of it first"
                } else {
                    "the block did not change (blocked by an entity, or the item cannot be placed)"
                });
            }
            Some(v)
        }
        TaskKind::Attack {
            id,
            health: health_before,
            report_tick,
            aim,
        } => {
            if let AttackAim::Turned(at) = *aim {
                if ticks <= at && !timed_out && interrupted.is_none() {
                    return None;
                }
                if let Some(why) = interrupted {
                    return Some(json!({ "error": why }));
                }
                if timed_out {
                    return Some(json!({ "error": "game ticks are not advancing (paused?)" }));
                }
                let eye = player.and_then(|p| p.entity().eye_position(host));
                let target = eye.and_then(|eye| mob_hit(host, eye)).map(|(e, _)| e);
                if target.map(|e| e.id()) != *id {
                    return Some(
                        json!({ "error": "that entity is out of reach or hidden; get closer" }),
                    );
                }
                *health_before = target.and_then(|e| health(host, e));
                if let Err(e) = require_playing_screen(host)
                    .and_then(|_| mouse(host, "key.attack", true))
                    .and_then(|()| mouse(host, "key.attack", false))
                {
                    return Some(json!({ "error": e }));
                }
                *aim = AttackAim::Clicked;
                *report_tick = ticks + 4;
                return None;
            }
            // The check above read an earlier pick: the one the click was taken with decides,
            // and on another target the click was dropped.
            if let AttackAim::Taken(picked) = *aim
                && picked != *id
            {
                return Some(json!({
                    "error": "another target was under the crosshair when the click was taken; nothing was clicked",
                    "picked": picked,
                }));
            }
            if ticks < *report_tick && !timed_out {
                return None;
            }
            if *aim == AttackAim::Clicked {
                return Some(json!({ "error": "the attack click was not taken" }));
            }
            let now = id.and_then(|id| host.entity(id));
            Some(json!({
                "ok": true,
                "target": id,
                "health_before": health_before,
                "health": now.and_then(|e| health(host, e)),
                "alive": now.is_some_and(|e| e.is_alive(host) == Some(true)),
                "hit": id.is_some(),
            }))
        }
    }
}

fn step_goto(host: &mut dyn ClientHost, g: &mut Goto, timed_out: bool) -> Option<Value> {
    let ticks = ticks();
    let p = position(host);
    let grounded = on_ground(host);
    let horizontal =
        |a: [f64; 3], b: [f64; 3]| ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    if navigation::arrived(p, g.target, g.near) {
        return Some(json!({
            "ok": true, "arrived": true, "position": p, "target": g.target,
            "distance": dist(p, g.target), "horizontal_distance": horizontal(p, g.target),
            "warning": g.warning,
        }));
    }
    if timed_out {
        return Some(json!({
            "error": "timed out before arriving", "arrived": false, "position": p,
            "target": g.target, "distance": dist(p, g.target),
            "horizontal_distance": horizontal(p, g.target), "warning": g.warning,
        }));
    }
    let previous_next = g.next;
    let mut aim = g.path.aim(p, &mut g.next, g.target);
    if let Some(aim) = aim {
        if g.next != previous_next {
            g.progress = Progress::new(p, aim);
            g.progress_tick = ticks;
        } else if g.progress.advance(p, aim) {
            g.progress_tick = ticks;
        }
    }
    let stalled = ticks.saturating_sub(g.progress_tick);
    if stalled > 60 && grounded {
        g.jump_until = ticks + 4;
    }
    if aim.is_none() || stalled > 120 {
        if stalled > 120 {
            g.replans += 1;
            if g.replans > 3 {
                return Some(json!({
                    "error": "stuck: cannot make progress", "arrived": false,
                    "position": p, "target": g.target, "distance": dist(p, g.target),
                    "horizontal_distance": horizontal(p, g.target),
                }));
            }
            if g.next > 0 && g.next < g.path.nodes.len() {
                let edge = (g.path.nodes[g.next - 1], g.path.nodes[g.next]);
                if edge.0 != edge.1 && !g.blocked.contains(&edge) {
                    g.blocked.push(edge);
                }
            }
        }
        let from = [
            p[0].floor() as i32,
            p[1].round() as i32,
            p[2].floor() as i32,
        ];
        let level = host.local_player().and_then(|pl| pl.entity().level(host));
        let path =
            level.and_then(|level| find_path(host, level, from, g.target, g.near, &g.blocked));
        let Some(path) = path else {
            return Some(json!({
                "error": "no further walking progress through loaded terrain",
                "arrived": false, "position": p, "target": g.target,
                "distance": dist(p, g.target), "horizontal_distance": horizontal(p, g.target),
                "warning": g.warning,
            }));
        };
        g.path = path;
        g.next = 1;
        g.progress_tick = ticks;
        aim = g.path.aim(p, &mut g.next, g.target);
        g.progress = Progress::new(p, aim.unwrap_or(g.target));
    }
    let Some(aim) = aim else {
        return Some(json!({
            "error": "path did not provide a new walking waypoint",
            "arrived": false, "position": p, "target": g.target,
        }));
    };
    let d = [aim[0] - p[0], aim[2] - p[2]];
    if d[0].abs() + d[1].abs() > 1e-3 {
        let (_, pitch) = rotation(host);
        let _ = host.set_local_rotation((-d[0]).atan2(d[1]).to_degrees() as f32, pitch);
    }
    hold(host, "key.forward");
    if g.sprint {
        hold(host, "key.sprint");
    }
    // Step up onto the next block, or out of water.
    let in_water = host
        .local_player()
        .and_then(|pl| pl.entity().level(host))
        .and_then(|level| block_state(host, level, p.map(|v| v.floor() as i32)))
        .is_some_and(|state| has_fluid(host, state));
    if aim[1] > p[1] + 0.5 && horizontal(p, aim) < 1.6 && grounded {
        g.jump_until = ticks + 4;
    }
    if ticks < g.jump_until || in_water {
        hold(host, "key.jump");
    } else {
        let_go(host, "key.jump");
    }
    None
}

/// Whether a mined block is gone: air, or the bare fluid a waterlogged block or ice leaves.
fn block_gone(host: &dyn ClientHost, state: Option<BlockState>) -> bool {
    is_air(host, state) || state.is_some_and(|s| bare_fluid(host, s))
}

fn step_break(
    host: &mut dyn ClientHost,
    b: &mut Break,
    timed_out: bool,
    interrupted: Option<&str>,
) -> Option<Value> {
    let ticks = ticks();
    let player = host.local_player();
    let level = player.and_then(|p| p.entity().level(host));
    let state = level.and_then(|l| block_state(host, l, b.pos));
    if b.collect_until.is_none() {
        if let Some(why) = interrupted {
            return Some(json!({ "error": why, "pos": b.pos }));
        }
        let (Some(player), Some(state)) = (player, state) else {
            return Some(json!({ "error": "the world closed", "pos": b.pos }));
        };
        if state != b.before && !block_gone(host, Some(state)) {
            // Changed into another block while mined (dirt spread to grass, a crop grew,
            // copper weathered): keep mining it.
            b.before = state;
        }
        if state != b.before {
            // Broken: collect what drops for a moment.
            let _ = mouse(host, "key.attack", false);
            b.broke_tick = ticks;
            b.collect_until = Some(ticks + 20);
        } else if timed_out {
            let _ = mouse(host, "key.attack", false);
            // The held item explains most slow breaks: a tool that broke mid-vein leaves the
            // bare hand, and stone never breaks by hand.
            return Some(json!({
                "error": "timed out before the block broke", "pos": b.pos,
                "block": state_string(host, Some(state)), "ticks": ticks - b.started_tick,
                "held": held_value(host, player),
            }));
        } else if !host.playing() {
            return Some(json!({
                "error": format!("the {} screen opened", screen_label(host)),
                "pos": b.pos,
            }));
        } else {
            // Keep the crosshair on the block (the player may drift).
            if pick(host).is_none_or(|(at, _, _)| at != b.pos)
                && let Err(e) = aim_block(host, player, b.pos, None)
            {
                let _ = mouse(host, "key.attack", false);
                return Some(json!({ "error": e, "pos": b.pos }));
            }
            if !is_down(host, "key.attack") {
                let _ = mouse(host, "key.attack", true);
            }
            return None;
        }
    }
    // New item entities near the block are its drops.
    let centre = b.pos.map(|v| f64::from(v) + 0.5);
    let near = level.map_or_else(Vec::new, |l| items_near(host, l, centre, 3.0));
    for (id, at, stack) in &near {
        if !b.items_before.contains(id) && dist(centre, *at) < 3.0 {
            b.drops.insert(*id, stack.clone());
        }
    }
    let still: Vec<(u32, [f64; 3], ItemStack)> = b
        .drops
        .keys()
        .filter_map(|id| {
            let entity = host.entity(*id)?;
            let stack = host
                .item_entity(entity)?
                .with_stack(host, |s| s.project())??;
            Some((*id, entity.position(host)?, stack))
        })
        .collect();
    let remaining = still.len();
    let until = b.collect_until.unwrap_or(0);
    if (ticks < until && (remaining > 0 || ticks < b.broke_tick + 3)) && !timed_out {
        return None;
    }
    let picked_up = player.map(|p| delta(&b.inventory, &inventory_counts(host, p)));
    Some(json!({
        "ok": true,
        "pos": b.pos,
        "block_before": state_string(host, Some(b.before)),
        "block": state_string(host, state),
        "ticks": b.broke_tick - b.started_tick,
        "drops": counts(host, b.drops.values()),
        "picked_up": picked_up,
        "held": player.map_or(Value::Null, |p| held_value(host, p)),
        "items_left_on_ground": remaining,
        "on_ground": still.iter().map(|(id, at, s)| json!({
            "id": id, "item": item_id(host, s), "count": s.count(), "pos": at,
        })).collect::<Vec<_>>(),
    }))
}

/// `--sneak` on place or interact: hold the sneak mapping now and click a couple of ticks later,
/// from the lowered eye (see [`SneakClick`]).
fn sneak_click(
    host: &mut dyn ClientHost,
    a: &Args<'_>,
    aim: Option<([i32; 3], Option<[i32; 3]>)>,
    hold_for: f64,
) -> Option<SneakClick> {
    if !a.has("sneak") {
        return None;
    }
    hold(host, "key.sneak");
    Some(SneakClick {
        click_tick: Some(ticks() + 2),
        aim,
        hold: hold_for,
    })
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let name = words[0];
    let a = parse_args(&words[1..]);
    let ok = |v: Value| Ok(Handled::Reply(v));
    let mut agent = agent();
    let blocking = matches!(
        name,
        "move" | "jump" | "goto" | "break" | "place" | "interact" | "use-item" | "attack" | "wait"
    );
    if blocking && let Some(task) = &agent.task {
        return Err(format!("busy with {}; wait for it or send stop", task.name));
    }
    match name {
        "move" => {
            let player = require_playing_screen(host)?;
            let key = match a.get(0, "DIR")? {
                "forward" | "w" => "key.forward",
                "back" | "backward" | "s" => "key.back",
                "left" | "a" => "key.left",
                "right" | "d" => "key.right",
                other => return Err(format!("DIR is forward, back, left or right, not {other}")),
            };
            let seconds = a.f64(1, "SECONDS")?.clamp(0.0, 600.0);
            let mut keys = vec![key];
            if a.has("sprint") {
                keys.push("key.sprint");
            }
            if a.has("sneak") {
                keys.push("key.sneak");
            }
            if a.has("jump") {
                keys.push("key.jump");
            }
            for &k in &keys {
                hold(host, k);
            }
            let from = player.entity().position(host).unwrap_or([0.0; 3]);
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            start_task(
                &mut agent,
                "move",
                TaskKind::Move { keys, until, from },
                seconds + 5.0,
            )
        }
        "jump" => {
            let player = require_playing_screen(host)?;
            hold(host, "key.jump");
            let from_y = player.entity().position(host).map_or(0.0, |p| p[1]);
            let release_tick = ticks() + 3;
            start_task(
                &mut agent,
                "jump",
                TaskKind::Jump {
                    release_tick,
                    from_y,
                },
                5.0,
            )
        }
        "goto" => {
            let player = require_playing_screen(host)?;
            let target = [a.column(0, "X")?, a.f64(1, "Y")?, a.column(2, "Z")?];
            let near = a.num("near", 0.6)?.max(0.3);
            let timeout = a.num("timeout", 60.0)?;
            let p = player
                .entity()
                .position(host)
                .ok_or_else(|| "no player".to_owned())?;
            let level = level_of(host, player)?;
            let from = [
                p[0].floor() as i32,
                p[1].round() as i32,
                p[2].floor() as i32,
            ];
            let (path, warning) = match find_path(host, level, from, target, near, &[]) {
                Some(path) => (path, None),
                None if a.has("direct") => (
                    Plan {
                        nodes: Vec::new(),
                        complete: true,
                    },
                    Some("no path found through loaded terrain; walking straight".to_owned()),
                ),
                None => {
                    return Err(format!(
                        "no walking path to {target:?} through loaded terrain (climbs of more than one block, drops of more than three, lava and unloaded chunks are avoided); pick a nearer or lower spot, raise --near, or use --direct to walk straight at it"
                    ));
                }
            };
            let mut next = 1;
            let aim = path.aim(p, &mut next, target).unwrap_or(target);
            let goto = Goto {
                target,
                near,
                sprint: a.has("sprint"),
                path,
                blocked: Vec::new(),
                progress: Progress::new(p, aim),
                next,
                progress_tick: ticks(),
                replans: 0,
                jump_until: 0,
                warning,
            };
            start_task(&mut agent, "goto", TaskKind::Goto(Box::new(goto)), timeout)
        }
        "mouse-move" => {
            turning(host, &agent)?;
            let motion = (a.f64(0, "DX")?, a.f64(1, "DY")?);
            let turn = turn_for_motion(host, motion.0, motion.1);
            start_glide(host, &mut agent, motion, turn, 0.0, None)
        }
        "turn" if a.has("over") => {
            turning(host, &agent)?;
            let (dyaw, dpitch) = (a.f64(0, "DYAW")?, a.f64(1, "DPITCH")?);
            let (motion, turn) = motion_for_turn(host, dyaw, dpitch);
            start_glide(host, &mut agent, motion, turn, a.num("over", 0.0)?, None)
        }
        "look-at" => {
            let player = player(host)?;
            let over = a.has("over").then(|| a.num("over", 0.0)).transpose()?;
            // An entity's target is reported once a step has picked along the new view.
            if over.is_some() || a.pos.first() == Some(&"entity") {
                turning(host, &agent)?;
            }
            let before = rotation(host);
            let (aim, value) = match a.pos.first().copied() {
                Some("block") => {
                    let pos = a.block_pos(1)?;
                    let face = a.pos.get(4).map(|f| face_dir(f)).transpose()?;
                    let hit = aim_block(host, player, pos, face)?;
                    let (yaw, pitch) = rotation(host);
                    (
                        "block",
                        json!({ "ok": true, "yaw": yaw, "pitch": pitch, "face": face_name(hit) }),
                    )
                }
                Some("entity") => {
                    let id: u32 = a
                        .get(1, "ID")?
                        .parse()
                        .map_err(|e: std::num::ParseIntError| e.to_string())?;
                    let entity = host.entity(id).ok_or_else(|| format!("no entity {id}"))?;
                    let c = centre(host, entity).ok_or_else(|| format!("no entity {id}"))?;
                    face_point(host, player, c)?;
                    // The crosshair target is picked once per tick and per frame: with no
                    // motion to feed, the reply waits for the next step along the new view.
                    if over.is_none() {
                        return start_glide(
                            host,
                            &mut agent,
                            (0.0, 0.0),
                            (0.0, 0.0),
                            0.0,
                            Some("entity"),
                        );
                    }
                    // Only the turn below replies.
                    ("entity", Value::Null)
                }
                _ => {
                    let at = [a.f64(0, "X")?, a.f64(1, "Y")?, a.f64(2, "Z")?];
                    face_point(host, player, at)?;
                    let (yaw, pitch) = rotation(host);
                    ("point", json!({ "ok": true, "yaw": yaw, "pitch": pitch }))
                }
            };
            let Some(over) = over else {
                return ok(value);
            };
            // Turn there with the mouse instead: the shorter way round.
            let target = rotation(host);
            host.set_local_rotation(before.0, before.1)
                .map_err(|e| format!("{e:?}"))?;
            let dyaw = f64::from(target.0 - before.0 + 180.0).rem_euclid(360.0) - 180.0;
            let dpitch = f64::from(target.1 - before.1);
            let (motion, turn) = motion_for_turn(host, dyaw, dpitch);
            start_glide(host, &mut agent, motion, turn, over, Some(aim))
        }
        "attack" => {
            let player = require_playing_screen(host)?;
            let id = a
                .pos
                .first()
                .map(|i| i.parse::<u32>())
                .transpose()
                .map_err(|e| e.to_string())?;
            if let Some(id) = id {
                let entity = host.entity(id).ok_or_else(|| format!("no entity {id}"))?;
                let c = centre(host, entity).ok_or_else(|| format!("no entity {id}"))?;
                face_point(host, player, c)?;
                // The crosshair pick is still the old view's until the next tick picks.
                return start_task(
                    &mut agent,
                    "attack",
                    TaskKind::Attack {
                        id: Some(id),
                        health: None,
                        report_tick: 0,
                        aim: AttackAim::Turned(ticks()),
                    },
                    5.0,
                );
            }
            let eye = eye(host, player)?;
            let target = mob_hit(host, eye).map(|(e, _)| (e.id(), health(host, e)));
            mouse(host, "key.attack", true)?;
            mouse(host, "key.attack", false)?;
            start_task(
                &mut agent,
                "attack",
                TaskKind::Attack {
                    id: target.map(|t| t.0),
                    health: target.and_then(|t| t.1),
                    report_tick: ticks() + 4,
                    aim: AttackAim::None,
                },
                5.0,
            )
        }
        "break" => {
            let player = require_playing_screen(host)?;
            let pos = a.block_pos(0)?;
            let level = level_of(host, player)?;
            let before = block_state(host, level, pos);
            let Some(before) = before.filter(|s| !is_air(host, Some(*s))) else {
                return Err(format!("there is no block at {pos:?}"));
            };
            aim_block(host, player, pos, None)?;
            let timeout = a.num("timeout", 30.0)?;
            let centre = pos.map(|v| f64::from(v) + 0.5);
            let task = Break {
                pos,
                before,
                items_before: items_near(host, level, centre, 3.0)
                    .into_iter()
                    .map(|(id, _, _)| id)
                    .collect(),
                inventory: inventory_counts(host, player),
                started_tick: ticks(),
                collect_until: None,
                broke_tick: 0,
                drops: BTreeMap::new(),
            };
            mouse(host, "key.attack", true)?;
            start_task(
                &mut agent,
                "break",
                TaskKind::Break(Box::new(task)),
                timeout,
            )
        }
        "place" => {
            let player = require_playing_screen(host)?;
            let pos = a.block_pos(0)?;
            if let Some(Some(item)) = a.flags.get("item") {
                select_item(host, player, &namespaced(item))?;
            }
            let held = held(host, player).ok_or("nothing in hand to place; select an item")?;
            let held = item_id(host, &held);
            let level = level_of(host, player)?;
            let before = block_state(host, level, pos);
            let replaceable =
                before.is_some_and(|s| host.block_states().replaceable(s) == Some(true));
            if !replaceable && !is_air(host, before) {
                return Err(format!(
                    "{pos:?} holds {}; break it first",
                    block_id(host, before)
                ));
            }
            // A replaceable block there (grass, snow) is clicked itself, as a player would;
            // otherwise the face of a neighbour touching it.
            let outlined = before.is_some_and(|s| {
                s.outline(&host.block_states())
                    .is_some_and(|o| !o.is_empty())
            });
            let mut aimed =
                !is_air(host, before) && outlined && aim_block(host, player, pos, None).is_ok();
            let mut aim_at = aimed.then_some((pos, None));
            for (_, d) in FACES.iter().filter(|_| !aimed) {
                let support = add(pos, *d);
                let state = block_state(host, level, support);
                if is_air(host, state)
                    || state.is_some_and(|s| {
                        host.block_states().replaceable(s) == Some(true) || bare_fluid(host, s)
                    })
                {
                    continue;
                }
                let face = d.map(|v| -v);
                if aim_block(host, player, support, Some(face)).is_ok() {
                    aimed = true;
                    aim_at = Some((support, Some(face)));
                    break;
                }
            }
            if !aimed {
                return Err(format!(
                    "no visible face to place {held} against at {pos:?}; it needs a solid neighbour in reach"
                ));
            }
            let inventory = inventory_counts(host, player);
            let sneak = sneak_click(host, &a, aim_at, 0.0);
            if sneak.is_none() {
                mouse(host, "key.use", true)?;
                mouse(host, "key.use", false)?;
            }
            let report_tick = ticks() + 2;
            start_task(
                &mut agent,
                "place",
                TaskKind::Click {
                    pos: Some(pos),
                    before,
                    inventory,
                    report_tick,
                    release: None,
                    place: true,
                    sneak,
                },
                5.0,
            )
        }
        "interact" | "use-item" => {
            let player = require_playing_screen(host)?;
            let hold_for = a.num("hold", 0.0)?;
            let mut aim_at = None;
            let pos = if name == "interact" {
                let pos = a.block_pos(0)?;
                let face = a.pos.get(3).map(|f| face_dir(f)).transpose()?;
                aim_block(host, player, pos, face)?;
                aim_at = Some((pos, face));
                Some(pos)
            } else {
                None
            };
            let level = level_of(host, player)?;
            let before = pos.and_then(|p| block_state(host, level, p));
            let inventory = inventory_counts(host, player);
            let sneak = sneak_click(host, &a, aim_at, hold_for);
            let release = if sneak.is_some() {
                None
            } else {
                mouse(host, "key.use", true)?;
                if hold_for > 0.0 {
                    Some(Instant::now() + Duration::from_secs_f64(hold_for))
                } else {
                    mouse(host, "key.use", false)?;
                    None
                }
            };
            let report_tick = ticks() + 2;
            start_task(
                &mut agent,
                if name == "interact" {
                    "interact"
                } else {
                    "use-item"
                },
                TaskKind::Click {
                    pos,
                    before,
                    inventory,
                    report_tick,
                    release,
                    place: false,
                    sneak,
                },
                hold_for + 5.0,
            )
        }
        "select" => {
            let player = player(host)?;
            let what = a.get(0, "SLOT or ITEM")?;
            let selected = match what.parse::<u8>() {
                Ok(n) if (1..=9).contains(&n) => {
                    host.select_hotbar_slot(n - 1)
                        .map_err(|e| format!("{e:?}"))?;
                    n - 1
                }
                Ok(_) => return Err("hotbar slots are 1..9".into()),
                Err(_) => select_item(host, player, &namespaced(what))?,
            };
            ok(json!({
                "ok": true,
                "selected": selected + 1,
                "held": held_value(host, player),
            }))
        }
        "drop" => {
            let player = require_playing_screen(host)?;
            let all = a.pos.first() == Some(&"all");
            let before = held_value(host, player);
            let mapping = host
                .vanilla_key_mapping("key.drop")
                .map_err(|e| format!("{e:?}"))?;
            // The drop key with Control throws the stack (`Player.drop(hasControlDown)`).
            let key = mapping
                .binding(host)
                .ok()
                .filter(|k| k.starts_with("key.keyboard.") && *k != "key.keyboard.unknown")
                .map(str::to_owned);
            match key {
                Some(key) if all => {
                    let control = ClientModifiers::new(2);
                    host.inject_key(&key, KeyAction::Press, control);
                    host.inject_key(&key, KeyAction::Release, control);
                }
                _ => mapping.click(host).map_err(|e| format!("{e:?}"))?,
            }
            // The tick's keybinds throw it: the reply follows that tick.
            agent.drops.push((current_reply()?, before));
            settle(&agent);
            Ok(Handled::Deferred)
        }
        "open-inventory" => {
            require_playing_screen(host)?;
            if !host.open_inventory() {
                return Err("the inventory did not open (a spectator, or in a portal)".into());
            }
            crate::ui::reply_after_frame(crate::events::current_reply()?);
            Ok(Handled::Deferred)
        }
        "chat" => {
            // The words after `chat`, as the line split them.
            let text = words[1..].join(" ");
            let text = text.as_str();
            // Client commands run on the title and options screens too, before any world opens.
            if host.local_player().is_none() && !text.starts_with('/') {
                return Err(REQUIRE_WORLD.into());
            }
            host.send_chat(text).map_err(|e| {
                if host.local_player().is_none() {
                    REQUIRE_WORLD.to_owned()
                } else {
                    e
                }
            })?;
            ok(json!({ "ok": true, "chat": chat_lines(host, 5) }))
        }
        "wait" => {
            player(host)?;
            let ticks_to_wait: u64 = a
                .get(0, "TICKS")?
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?;
            let until_tick = ticks() + ticks_to_wait;
            let timeout = ticks_to_wait as f64 / 20.0 * 4.0 + 10.0;
            start_task(&mut agent, "wait", TaskKind::Wait { until_tick }, timeout)
        }
        "stop" => {
            let cancelled = json!({ "error": "cancelled by stop", "cancelled": true }).to_string();
            let task = agent.task.take().inspect(|t| {
                t.reply.send(cancelled.clone());
            });
            // A cancelled `attack ID` must not leave its queued click to fire later.
            if let Some(t) = &task {
                agent.end_task(&t.kind);
            }
            let task = task.map(|t| t.name);
            let turning = agent.glide.take().map(|g| {
                g.reply.send(cancelled.clone());
                "turn"
            });
            settle(&agent);
            release_agent_keys(host);
            ok(json!({ "ok": true, "cancelled": task.or(turning) }))
        }
        _ => Ok(Handled::No),
    }
}

/// The newest `n` chat messages as plain text, oldest first.
pub fn chat_lines(host: &dyn ClientHost, n: u32) -> Vec<String> {
    host.chat_lines(n)
        .iter()
        .map(|t| host.text_string(t))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_goto_coordinates_name_a_block() {
        assert!(whole("10"));
        assert!(whole("-3"));
        assert!(!whole("10.5"));
        assert!(!whole("1e3"));
    }

    #[test]
    fn parses_flags_and_values() {
        let a = parse_args(&["1", "--timeout", "5", "--sprint", "--near=2", "3"]);
        assert_eq!(a.pos, ["1", "3"]);
        assert_eq!(a.flags.get("timeout"), Some(&Some("5")));
        assert_eq!(a.flags.get("near"), Some(&Some("2")));
        assert_eq!(a.flags.get("sprint"), Some(&None));
        assert_eq!(a.num("timeout", 0.0), Ok(5.0));
        assert_eq!(a.num("radius", 7.0), Ok(7.0));
        assert_eq!(
            parse_args(&["--over"]).num("over", 0.0),
            Err("--over needs a value".to_string())
        );
        assert_eq!(a.i32(9, "X"), Err("missing X".to_string()),);
        assert_eq!(
            parse_args(&["a"]).f64(0, "X"),
            Err("X must be a number, not a".to_string())
        );
    }

    #[test]
    fn yaw_and_pitch_follow_minecraft() {
        let (yaw, pitch) = yaw_pitch([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        assert_eq!((yaw, pitch), (0.0, 0.0));
        let (yaw, _) = yaw_pitch([0.0, 0.0, 0.0], [-1.0, 0.0, 0.0]);
        assert!((yaw - 90.0).abs() < 1e-4);
        let (_, pitch) = yaw_pitch([0.0, 0.0, 0.0], [0.0, -1.0, 0.0]);
        assert!((pitch - 90.0).abs() < 1e-4);
        let v = view_vector(90.0, 0.0);
        assert!((v[0] + 1.0).abs() < 1e-9 && v[1].abs() < 1e-9 && v[2].abs() < 1e-9);
    }

    #[test]
    fn faces_round_trip() {
        for (name, dir) in FACES {
            assert_eq!(face_dir(name), Ok(dir));
            assert_eq!(face_name(dir), name);
        }
        for (face, dir) in BLOCK_FACES {
            assert_eq!(block_face_dir(face), Some(dir));
        }
        assert!(face_dir("sideways").is_err());
    }

    #[test]
    fn inventory_delta() {
        let before = BTreeMap::from([("a".to_owned(), 2), ("b".to_owned(), 1)]);
        let after = BTreeMap::from([("a".to_owned(), 1), ("c".to_owned(), 4)]);
        let d = delta(&before, &after);
        assert_eq!(d.get("a"), Some(&-1));
        assert_eq!(d.get("b"), Some(&-1));
        assert_eq!(d.get("c"), Some(&4));
    }

    #[test]
    fn mouse_motion_and_turn_agree() {
        // Half sensitivity: (0.5 * 0.6 + 0.2)^3 * 8 = 1, so a unit of motion is 0.15 degrees.
        assert!((degrees_per_count(0.5) - 0.15).abs() < 1e-6);
        assert_eq!(ease_in_out(0.0), 0.0);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-12);
        assert_eq!(ease_in_out(2.0), 1.0);
    }
}
