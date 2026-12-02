//! The open screen for agents: `ui` (every widget, with ids), `click ID`, `set ID VALUE`,
//! `click-button LABEL`, `click-slot`, `click-at`, `click-gui`, `drag-at`, `scroll-at`, `type`,
//! `type-back`, `book`, `close`, `resume`, `pause` and `respawn`.
//!
//! The widgets are the open screen's own children (`ClientHost::screen_widgets`: the game's
//! controls and mounted mod widgets, with their kind, value and focus), then the slots of an
//! open menu (`MenuRef::slot_boxes`). Clicks go in through vanilla's mouse entry points
//! (`MouseHandler.onMove`, `onButton`, `onScroll`) and text through the keyboard's
//! (`KeyboardHandler.charTyped`, `keyPress`), so the screen handles them as the player's own.
//!
//! Widget ids, stable while the screen shows the same controls: the label as a slug up to its
//! `:` (`FOV: 70` is `fov`, `Video Settings...` is `video-settings`), with `-2`, `-3` for a
//! repeated label; `<kind>-<n>` in the screen's own order for a widget with no label
//! (`button-0`); `slot-N` for menu slot N (`AbstractContainerMenu.slots` order, the number
//! `click-slot` and the container click packets take).
use crate::events::current_reply;
use crate::protocol::Handled;
use crate::reads::item_json::stack_value;
use crate::reads::state::screen_label;
use mod_api::client::widgets::{ScreenChild, ScreenWidgetId, WidgetKind, WidgetValue};
use mod_api::control::ControlReply;
use mod_api::text::TextContent;
use mod_api::{ClientHost, ClientModifiers, KeyAction, MenuClick, MouseButton, Text};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "ui                             every widget of the open screen: id, kind, label, bounds, value",
    "click ID [right|middle] [shift] click a widget of ui by its id (slot-N: as click-slot N)",
    "set ID VALUE                   move a slider to VALUE (0..1), as a click on its track",
    "click-button LABEL             click a button of the open screen or menu by its label",
    "click-at X Y [right]           click at GUI pixel X Y of the window",
    "click-gui X Y [right] [shift]  click at GUI pixel X Y relative to the menu's top-left corner",
    "drag-at [right] X Y X Y...     press at the first GUI point, move through the others, release",
    "scroll-at X Y STEPS            turn the wheel at GUI pixel X Y (positive scrolls up)",
    "click-slot SLOT [right] [shift] click a menu slot: its index in the open menu's slots (AbstractContainerMenu.slots order)",
    "book [next|back|take|sign|done] the open book or lectern: its page, or press one of its buttons",
    "type TEXT | type-back          type into the focused text box / delete one character",
    "close                          close the open menu",
    "resume                         leave the pause menu",
    "pause                          open the pause menu",
    "respawn                        respawn after death on a server",
];

/// A click changed the screen: widget commands wait for a frame drawn after it, so they never
/// read the screen the click left. The per-frame check reads only this.
static CLICKED: AtomicBool = AtomicBool::new(false);
static WAIT: Mutex<UiWait> = Mutex::new(UiWait {
    drawn: false,
    waiting: Vec::new(),
});

struct UiWait {
    /// A frame has started since the click: the one after it was drawn.
    drawn: bool,
    /// The widget commands that came before that frame, with their replies.
    waiting: Vec<(Vec<String>, ControlReply)>,
}

/// The open screen's container panel, `[x, y, width, height]` in GUI pixels
/// (`AbstractContainerScreen.leftPos`, `topPos`, `imageWidth`, `imageHeight`; the whole window
/// for a screen with none), as the last `screen_init_post` gave it: what `click-gui` is
/// relative to.
static PANEL: Mutex<Option<[f32; 4]>> = Mutex::new(None);

/// `screen_init_post`: the initialized screen's panel, for `click-gui`. Stored only.
pub fn screen_init_post(rect: [f32; 4]) {
    *PANEL.lock().unwrap_or_else(|p| p.into_inner()) = Some(rect);
}

fn wait() -> MutexGuard<'static, UiWait> {
    WAIT.lock().unwrap_or_else(|p| p.into_inner())
}

/// `type` lines that found nothing to type into, retried each frame until their deadline: a
/// `key t tap` just before opens the chat screen on the next client tick (`handleKeybinds`).
static TYPE_RETRY: Mutex<Vec<(Vec<String>, ControlReply, std::time::Instant)>> =
    Mutex::new(Vec::new());
/// Whether [`TYPE_RETRY`] holds a line: the per-frame check reads only this.
static TYPE_RETRYING: AtomicBool = AtomicBool::new(false);
/// How long a `type` line waits for something to type into.
const TYPE_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

thread_local! {
    /// Set while a held `type` line is retried, so a failure comes back instead of being held again.
    static RETRYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Once a frame: the held `type` lines are tried again.
fn retry_type(host: &mut dyn ClientHost) {
    if !TYPE_RETRYING.load(Ordering::Acquire) {
        return;
    }
    let held = std::mem::take(&mut *TYPE_RETRY.lock().unwrap_or_else(|p| p.into_inner()));
    let mut kept = Vec::new();
    for (words, reply, deadline) in held {
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        let last = std::time::Instant::now() >= deadline;
        RETRYING.with(|r| r.set(true));
        let result = command(host, &refs);
        RETRYING.with(|r| r.set(false));
        match result {
            Ok(Handled::Reply(value)) => {
                reply.send(value.to_string());
            }
            Err(message) if last => {
                reply.send(crate::protocol::error_line(&message));
            }
            Err(_) | Ok(Handled::Deferred | Handled::No) => kept.push((words, reply, deadline)),
        }
    }
    let mut list = TYPE_RETRY.lock().unwrap_or_else(|p| p.into_inner());
    list.extend(kept);
    TYPE_RETRYING.store(!list.is_empty(), Ordering::Release);
}

/// `open-inventory` opened the inventory: its reply names the screen once a frame has drawn it,
/// as a click's widget commands wait.
pub fn reply_after_frame(reply: ControlReply) {
    clicked();
    wait().waiting.push((vec!["open-inventory".into()], reply));
}

/// The screen changed: widget commands wait for it to be drawn again.
fn clicked() {
    let mut w = wait();
    w.drawn = false;
    CLICKED.store(true, Ordering::Release);
}

/// Once a frame while an endpoint is open, before its lines are answered: the frame the last
/// click was drawn in has passed, so the widget commands held for it run.
pub fn frame(host: &mut dyn ClientHost) {
    retry_type(host);
    if !CLICKED.load(Ordering::Acquire) {
        return;
    }
    let waiting = {
        let mut w = wait();
        if !w.drawn {
            w.drawn = true;
            return;
        }
        CLICKED.store(false, Ordering::Release);
        std::mem::take(&mut w.waiting)
    };
    for (words, reply) in waiting {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        if words == ["open-inventory"] {
            reply.send(json!({ "ok": true, "screen": screen_label(host) }).to_string());
            continue;
        }
        let line = match widget_command(host, &words) {
            Ok(Handled::Reply(value)) => value.to_string(),
            Ok(Handled::Deferred | Handled::No) => continue,
            Err(message) => crate::protocol::error_line(&message),
        };
        reply.send(line);
    }
}

/// One widget of the `ui` tree.
#[derive(Clone, Debug, PartialEq)]
struct Node {
    id: String,
    kind: &'static str,
    label: Option<String>,
    rect: [f32; 4],
    enabled: bool,
    value: Option<Value>,
    /// The menu slot a `slot-N` node is.
    slot: Option<usize>,
}

/// The `ui` kind names, as the engine's widget tree named them: check boxes, cycle buttons and
/// mounted widgets are buttons to click, edit boxes are fields, list rows are rows.
const KINDS: [(WidgetKind, &str); 8] = [
    (WidgetKind::Button, "button"),
    (WidgetKind::Checkbox, "button"),
    (WidgetKind::Cycle, "button"),
    (WidgetKind::Slider, "slider"),
    (WidgetKind::EditBox, "field"),
    (WidgetKind::Tab, "tab"),
    (WidgetKind::List, "row"),
    (WidgetKind::Other, "button"),
];

fn kind_name(kind: WidgetKind) -> &'static str {
    // A kind added to the API after this mod is a button to click, as the engine's mounted
    // widgets were.
    KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("button", |(_, name)| name)
}

fn value_json(host: &dyn ClientHost, value: &WidgetValue) -> Option<Value> {
    if let WidgetValue::Number(v) = value {
        Some(json!(v))
    } else if let WidgetValue::Text(text) = value {
        Some(json!(text))
    } else if let WidgetValue::Choice(choice) = value {
        Some(json!(host.text_string(choice)))
    } else if let WidgetValue::Checked(checked) = value {
        Some(json!(checked))
    } else {
        None
    }
}

/// `Video Settings...` is `video-settings`, `FOV: 70` is `fov`.
fn slug(label: &str) -> String {
    let name = label.split(':').next().unwrap_or(label);
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Name the nodes: the label's slug (`-2`, `-3` for repeats), else `<kind>-<n>`.
fn name_nodes(nodes: &mut [Node]) {
    let mut seen = HashMap::<String, usize>::new();
    for node in nodes {
        if node.slot.is_some() {
            continue;
        }
        let base = node
            .label
            .as_deref()
            .map(slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| node.kind.to_owned());
        let n = seen.entry(base.clone()).or_default();
        *n += 1;
        node.id = if node.label.is_none() {
            format!("{base}-{}", *n - 1)
        } else if *n > 1 {
            format!("{base}-{n}")
        } else {
            base
        };
    }
}

/// The GUI-scaled window size (`Window.getGuiScaledWidth/Height`); none without a window.
fn gui_size(host: &dyn ClientHost) -> Option<[f32; 2]> {
    let [w, h] = host.window_size()?;
    let scale = host.gui_scale()?.max(1);
    Some([w.div_ceil(scale) as f32, h.div_ceil(scale) as f32])
}

/// The open screen's children as the last frame drew them.
fn children(host: &mut dyn ClientHost) -> Vec<ScreenChild> {
    host.screen_widgets()
        .map(|w| w.children().to_vec())
        .unwrap_or_default()
}

/// The open screen's widgets, then the slots of an open menu.
fn nodes(host: &mut dyn ClientHost) -> Vec<Node> {
    let children = children(host);
    let host: &dyn ClientHost = host;
    let size = gui_size(host);
    let mut nodes: Vec<Node> = children
        .iter()
        .filter(|c| c.visible)
        // What lies off screen (layout probes) is left out.
        .filter(|c| {
            size.is_none_or(|[w, h]| {
                let [x, y, nw, nh] = c.rect;
                x >= -0.5 && y >= -0.5 && x + nw <= w + 0.5 && y + nh <= h + 0.5
            })
        })
        .map(|c| Node {
            id: String::new(),
            kind: kind_name(c.kind),
            label: c.message.as_ref().map(|m| host.text_string(m)),
            rect: c.rect,
            enabled: c.active,
            value: c.value.as_ref().and_then(|v| value_json(host, v)),
            slot: None,
        })
        .collect();
    name_nodes(&mut nodes);
    let menu = host.local_player().and_then(|p| p.container_menu(host));
    if let Some(menu) = menu
        && let Some(boxes) = menu.slot_boxes(host)
    {
        for (i, rect) in boxes.into_iter().enumerate() {
            let Some(rect) = rect else {
                continue;
            };
            let stack = menu.slot(host, i).flatten();
            nodes.push(Node {
                id: format!("slot-{i}"),
                kind: "slot",
                label: None,
                rect,
                enabled: true,
                value: Some(stack.map_or(Value::Null, |s| stack_value(host, &s))),
                slot: Some(i),
            });
        }
    }
    nodes
}

fn node_value(node: &Node) -> Value {
    let mut v = json!({
        "id": node.id,
        "kind": node.kind,
        "bounds": node.rect,
        "enabled": node.enabled,
    });
    if let Some(label) = &node.label {
        v["label"] = json!(label);
    }
    if let Some(value) = &node.value {
        v[if node.slot.is_some() {
            "stack"
        } else {
            "value"
        }] = value.clone();
    }
    v
}

fn find_node(host: &mut dyn ClientHost, id: &str) -> Result<Node, String> {
    let nodes = nodes(host);
    nodes.iter().find(|n| n.id == id).cloned().ok_or_else(|| {
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        format!(
            "no widget {id:?} on the {} screen; widgets: {ids:?}",
            screen_label(host)
        )
    })
}

/// GLFW's mouse button index for `right`/`middle` words, left otherwise.
fn button_of(words: &[&str]) -> i32 {
    if words.contains(&"middle") {
        2
    } else if words.contains(&"right") {
        1
    } else {
        0
    }
}

/// The pointer moving to GUI pixel (x, y) and a press and release there.
fn click_at(
    host: &mut dyn ClientHost,
    x: f32,
    y: f32,
    button: i32,
    modifiers: ClientModifiers,
) -> Result<(), String> {
    drag(host, &[(x, y)], button, modifiers)
}

/// A press at the first GUI point, moves through the others and a release at the last (one
/// point is a click).
fn drag(
    host: &mut dyn ClientHost,
    points: &[(f32, f32)],
    button: i32,
    modifiers: ClientModifiers,
) -> Result<(), String> {
    if host.window_size().is_none() {
        return Err("no window yet".into());
    }
    for (i, &(x, y)) in points.iter().enumerate() {
        if !host.inject_pointer_move(x, y) {
            return Err("no window yet".into());
        }
        if i == 0 {
            host.inject_pointer_button(button, true, modifiers);
        }
    }
    host.inject_pointer_button(button, false, modifiers);
    Ok(())
}

/// A key pressed and let go through `KeyboardHandler.keyPress`.
fn tap(host: &mut dyn ClientHost, key: &str) -> bool {
    host.inject_key(key, KeyAction::Press, ClientModifiers::default())
        && host.inject_key(key, KeyAction::Release, ClientModifiers::default())
}

fn number(words: &[&str], i: usize, what: &str) -> Result<f32, String> {
    let v = words.get(i).ok_or_else(|| format!("missing {what}"))?;
    v.parse()
        .map_err(|_| format!("{what} must be a number, not {v}"))
}

/// Whether `text` is the translation `key` (or, as some screens build their labels, already
/// that text).
fn is_key(text: &Text, key: &str) -> bool {
    matches!(&text.content, TextContent::Translatable { key: k, .. } if k == key)
}

/// The visible, active child whose message is one of `keys`.
fn child_with_key(children: &[ScreenChild], keys: &[&str]) -> Option<ScreenWidgetId> {
    children
        .iter()
        .find(|c| {
            c.is_active()
                && c.message
                    .as_ref()
                    .is_some_and(|m| keys.iter().any(|k| is_key(m, k)))
        })
        .map(|c| c.id)
}

fn press(host: &mut dyn ClientHost, id: ScreenWidgetId) -> bool {
    host.screen_widgets().is_some_and(|w| w.press(id))
}

/// `click-slot SLOT [right] [shift]`: a click on vanilla's menu slot `slot` (the index in
/// `AbstractContainerMenu.slots`, the one `ServerboundContainerClickPacket` carries), through the
/// menu's own click (`MenuRef::click`): a pickup with the left or right button, a quick move
/// with shift.
fn click_slot(host: &mut dyn ClientHost, slot: usize, words: &[&str]) -> Result<(), String> {
    let menu = host
        .local_player()
        .and_then(|p| p.container_menu(host))
        .ok_or_else(|| "no menu is open".to_owned())?;
    let click = if words.contains(&"shift") {
        MenuClick::QuickMove { slot }
    } else {
        MenuClick::Pickup {
            slot: Some(slot),
            button: if words.contains(&"right") {
                MouseButton::Right
            } else {
                MouseButton::Left
            },
        }
    };
    if !menu.click(host, &[click]) {
        let count = menu.slot_count(host).unwrap_or(0);
        return Err(format!(
            "the open menu refused a click on slot {slot}; its slots are 0..{count} in AbstractContainerMenu.slots order"
        ));
    }
    clicked();
    Ok(())
}

/// `ui`, `click` and `set`: they read the last drawn frame.
fn widget_command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let id = || {
        words
            .get(1)
            .copied()
            .ok_or_else(|| "missing the widget id; see ui".to_owned())
    };
    match words[0] {
        "ui" => {
            let Some([w, h]) = gui_size(host) else {
                return Err("ui needs a window".into());
            };
            let widgets: Vec<Value> = nodes(host).iter().map(node_value).collect();
            Ok(Handled::Reply(json!({
                "screen": screen_label(host),
                "gui_size": [w.round(), h.round()],
                "widgets": widgets,
            })))
        }
        "click" => {
            let node = find_node(host, id()?)?;
            if !node.enabled {
                return Err(format!("widget {:?} is disabled", node.id));
            }
            let (x, y) = (
                node.rect[0] + node.rect[2] / 2.0,
                node.rect[1] + node.rect[3] / 2.0,
            );
            // A slot is clicked as click-slot clicks it; the middle button goes to the widget's
            // centre, slots included.
            match node.slot {
                Some(slot) if !words.contains(&"middle") => click_slot(host, slot, words)?,
                _ => {
                    click_at(host, x, y, button_of(words), ClientModifiers::default())?;
                    clicked();
                }
            }
            Ok(Handled::Reply(
                json!({ "ok": true, "clicked": node.id, "screen": screen_label(host) }),
            ))
        }
        "set" => {
            let node = find_node(host, id()?)?;
            let value: f32 = words
                .get(2)
                .ok_or("set ID VALUE: missing the value")?
                .parse()
                .map_err(|_| "set ID VALUE: the value is a number from 0 to 1")?;
            if node.kind != "slider" {
                return Err(format!(
                    "widget {:?} is a {}; set moves sliders (click a button, type into a field)",
                    node.id, node.kind
                ));
            }
            if !node.enabled {
                return Err(format!("widget {:?} is disabled", node.id));
            }
            // AbstractSliderButton.setValueFromMouse: (x - (left + 4)) / (width - 8).
            let [left, top, width, height] = node.rect;
            let x = left + 4.0 + value.clamp(0.0, 1.0) * (width - 8.0);
            click_at(host, x, top + height / 2.0, 0, ClientModifiers::default())?;
            clicked();
            Ok(Handled::Reply(
                json!({ "ok": true, "set": node.id, "screen": screen_label(host) }),
            ))
        }
        _ => Ok(Handled::No),
    }
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let ok = || Ok(Handled::Reply(json!({ "ok": true })));
    match words[0] {
        "ui" | "click" | "set" => {
            if CLICKED.load(Ordering::Acquire) {
                let reply = current_reply()?;
                wait()
                    .waiting
                    .push((words.iter().map(|w| (*w).to_owned()).collect(), reply));
                return Ok(Handled::Deferred);
            }
            widget_command(host, words)
        }
        "click-button" => {
            // The words after `click-button`, as the line split them.
            let label = words[1..].join(" ");
            let label = label.trim_matches('"');
            if label.is_empty() {
                return Err("click-button LABEL".into());
            }
            let children = children(host);
            let buttons: Vec<(String, &ScreenChild)> = children
                .iter()
                .filter(|c| c.visible)
                .filter_map(|c| Some((host.text_string(c.message.as_ref()?), c)))
                .collect();
            let want = label.trim().to_lowercase();
            let exact: Vec<&(String, &ScreenChild)> = buttons
                .iter()
                .filter(|(l, _)| l.to_lowercase() == want)
                .collect();
            let partial: Vec<&(String, &ScreenChild)> = buttons
                .iter()
                .filter(|(l, _)| l.to_lowercase().contains(&want))
                .collect();
            // The top-most wins among equals.
            let (name, child) = match (exact.last(), partial.as_slice()) {
                (Some(found), _) | (None, [found]) => *found,
                (None, []) => {
                    return Err(format!(
                        "no button labelled {label:?}; buttons: {:?}",
                        buttons.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>()
                    ));
                }
                (None, many) => {
                    return Err(format!(
                        "{label:?} matches several buttons: {:?}",
                        many.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>()
                    ));
                }
            };
            if !child.active {
                return Err(format!("button {name:?} is disabled"));
            }
            let [x, y, w, h] = child.rect;
            let name = name.clone();
            click_at(
                host,
                x + w / 2.0,
                y + h / 2.0,
                0,
                ClientModifiers::default(),
            )?;
            clicked();
            Ok(Handled::Reply(
                json!({ "ok": true, "clicked": name, "screen": screen_label(host) }),
            ))
        }
        "click-at" => {
            let (x, y) = (number(words, 1, "X")?, number(words, 2, "Y")?);
            let button = if words.get(3) == Some(&"right") { 1 } else { 0 };
            click_at(host, x, y, button, ClientModifiers::default())?;
            clicked();
            Ok(Handled::Reply(
                json!({ "ok": true, "screen": screen_label(host) }),
            ))
        }
        "click-gui" => {
            let arg = |i: usize| {
                words
                    .get(i)
                    .ok_or_else(|| "click-gui needs more arguments".to_owned())?
                    .parse::<f32>()
                    .map_err(|e| e.to_string())
            };
            let (x, y) = (arg(1)?, arg(2)?);
            let flag = |name: &str| words[1..].contains(&name);
            let [left, top, ..] = PANEL
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .ok_or_else(|| "no menu is open".to_owned())?;
            // Shift is GLFW's `MOD_SHIFT`.
            let modifiers = ClientModifiers::new(u32::from(flag("shift")));
            click_at(host, left + x, top + y, i32::from(flag("right")), modifiers)?;
            clicked();
            ok()
        }
        "drag-at" => {
            let right = words.get(1) == Some(&"right");
            let numbers = &words[1 + usize::from(right)..];
            let points = numbers
                .chunks(2)
                .map(|c| match c {
                    [x, y] => Ok((
                        x.parse::<f32>().map_err(|e| e.to_string())?,
                        y.parse::<f32>().map_err(|e| e.to_string())?,
                    )),
                    _ => Err("drag-at needs X Y pairs".to_owned()),
                })
                .collect::<Result<Vec<_>, String>>()?;
            if points.is_empty() {
                return Err("drag-at needs X Y pairs".into());
            }
            drag(host, &points, i32::from(right), ClientModifiers::default())?;
            clicked();
            Ok(Handled::Reply(
                json!({ "ok": true, "screen": screen_label(host) }),
            ))
        }
        "scroll-at" => {
            let (x, y) = (number(words, 1, "X")?, number(words, 2, "Y")?);
            let steps = number(words, 3, "STEPS")?;
            if host.window_size().is_none() {
                return Err("no window yet".into());
            }
            host.inject_pointer_move(x, y);
            for _ in 0..steps.abs() as u32 {
                host.inject_scroll(x, y, 0.0, steps.signum());
            }
            clicked();
            Ok(Handled::Reply(
                json!({ "ok": true, "screen": screen_label(host) }),
            ))
        }
        "click-slot" => {
            let slot: usize = words
                .get(1)
                .ok_or_else(|| "click-slot needs more arguments".to_owned())?
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?;
            click_slot(host, slot, words)?;
            ok()
        }
        "type" => {
            let mut text = words[1..].join(" ");
            let title = host.local_player().is_none();
            // `--field ID` focuses that box first, as a player does: a click on its centre
            // (vanilla's EditBox takes focus on the click). `name` and `seed`, Create World's
            // boxes as the engine's command named them, are the one text field of the open tab
            // (Game holds the name, World the seed).
            if let Some(rest) = text.strip_prefix("--field ") {
                let (id, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let node = match find_node(host, id) {
                    Ok(node) => node,
                    Err(e) if matches!(id, "name" | "seed") => {
                        let fields: Vec<Node> = nodes(host)
                            .into_iter()
                            .filter(|n| n.kind == "field")
                            .collect();
                        match <[Node; 1]>::try_from(fields) {
                            Ok([node]) => node,
                            Err(_) => return Err(e),
                        }
                    }
                    Err(e) => return Err(e),
                };
                if node.kind != "field" {
                    return Err(format!("widget {:?} is not a text field", node.id));
                }
                let (x, y) = (
                    node.rect[0] + node.rect[2] / 2.0,
                    node.rect[1] + node.rect[3] / 2.0,
                );
                click_at(host, x, y, 0, ClientModifiers::default())?;
                text = rest.to_owned();
            }
            // `--replace` clears the field first on the title screens.
            if title && let Some(rest) = text.strip_prefix("--replace") {
                text = rest.trim_start().to_owned();
                for _ in 0..64 {
                    tap(host, "key.keyboard.backspace");
                }
            }
            if !title && host.observed_screen_id().is_none() && host.open_dialog().is_none() {
                crate::reads::state::in_world(host)?;
            }
            let typed = if text == "\\b" {
                tap(host, "key.keyboard.backspace")
            } else {
                text.chars().all(|c| host.inject_char(c))
            };
            if !typed && !RETRYING.with(std::cell::Cell::get) {
                let reply = current_reply()?;
                TYPE_RETRY.lock().unwrap_or_else(|p| p.into_inner()).push((
                    words.iter().map(|w| (*w).to_owned()).collect(),
                    reply,
                    std::time::Instant::now() + TYPE_WAIT,
                ));
                TYPE_RETRYING.store(true, Ordering::Release);
                return Ok(Handled::Deferred);
            }
            if !typed {
                return Err(
                    "type needs the chat screen (key t tap), a sign or book, the language search, the creative search, the anvil or World Options".into(),
                );
            }
            ok()
        }
        "type-back" => {
            tap(host, "key.keyboard.backspace");
            ok()
        }
        "book" => {
            if host.open_book().is_none() {
                return Err("no book is open".into());
            }
            let children = children(host);
            let pressed = match words.get(1).copied() {
                None => None,
                // The page buttons have no label: forward right of the page's middle, back left.
                Some(turn @ ("next" | "back")) => {
                    let middle = gui_size(host).map_or(0.0, |[w, _]| w / 2.0);
                    children
                        .iter()
                        .find(|c| {
                            c.is_active()
                                && c.message.is_none()
                                && c.kind == WidgetKind::Button
                                && (c.rect[0] > middle) == (turn == "next")
                        })
                        .map(|c| c.id)
                }
                Some("take") => {
                    Some(child_with_key(&children, &["lectern.take_book"]).ok_or("not a lectern")?)
                }
                // The book and quill's buttons: Sign, then Sign and Close.
                Some("sign") => Some(
                    child_with_key(&children, &["book.finalizeButton"])
                        .or_else(|| child_with_key(&children, &["book.signButton"]))
                        .ok_or("not a book and quill")?,
                ),
                // Done (which saves), then Cancel while signing.
                Some("done") => child_with_key(&children, &["gui.done"])
                    .or_else(|| child_with_key(&children, &["gui.cancel"])),
                Some(other) => return Err(format!("unknown book button {other}")),
            };
            if let Some(id) = pressed {
                press(host, id);
            }
            Ok(Handled::Reply(match host.open_book() {
                Some(book) => json!({
                    "page": book.page,
                    "pages": book.pages,
                    "lectern": book.lectern.map(|pos| [pos.x, pos.y, pos.z]),
                }),
                None => json!({ "closed": true }),
            }))
        }
        "close" => {
            host.close_screen();
            ok()
        }
        "resume" => {
            if host.observed_screen_id().is_some_and(|s| s.id == "paused") {
                host.close_screen();
            }
            ok()
        }
        "pause" => {
            crate::reads::state::in_world(host)?;
            if !host.playing() {
                return Err(format!(
                    "the {} screen is open; close it first (close, or click-button)",
                    screen_label(host)
                ));
            }
            tap(host, "key.keyboard.escape");
            Ok(Handled::Reply(
                json!({ "ok": true, "screen": screen_label(host) }),
            ))
        }
        "respawn" => {
            if host.local_player().is_none() || screen_label(host) != "dead" {
                return Err("respawn needs the death screen on a server".into());
            }
            let children = children(host);
            let button =
                child_with_key(&children, &["deathScreen.respawn", "deathScreen.spectate"])
                    .ok_or("the respawn button is not active yet")?;
            press(host, button);
            ok()
        }
        _ => Ok(Handled::No),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: &'static str, label: Option<&str>) -> Node {
        Node {
            id: String::new(),
            kind,
            label: label.map(str::to_owned),
            rect: [0.0; 4],
            enabled: true,
            value: None,
            slot: None,
        }
    }

    #[test]
    fn labels_become_slugs() {
        assert_eq!(slug("Video Settings..."), "video-settings");
        assert_eq!(slug("FOV: 70"), "fov");
        assert_eq!(slug("  Done "), "done");
        assert_eq!(slug("..."), "");
    }

    #[test]
    fn ids_are_slugs_with_repeats_and_kinds_without_labels() {
        let mut nodes = vec![
            node("button", Some("Done")),
            node("button", None),
            node("button", Some("Done")),
            node("slider", Some("FOV: 70")),
            node("button", None),
            node("field", Some("")),
        ];
        name_nodes(&mut nodes);
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            ["done", "button-0", "done-2", "fov", "button-1", "field"]
        );
    }

    #[test]
    fn every_widget_kind_has_a_ui_kind() {
        assert_eq!(kind_name(WidgetKind::EditBox), "field");
        assert_eq!(kind_name(WidgetKind::Slider), "slider");
        assert_eq!(kind_name(WidgetKind::Cycle), "button");
        assert_eq!(kind_name(WidgetKind::List), "row");
    }

    #[test]
    fn mouse_words_pick_the_button() {
        assert_eq!(button_of(&["click", "x"]), 0);
        assert_eq!(button_of(&["click", "x", "right"]), 1);
        assert_eq!(button_of(&["click", "x", "middle"]), 2);
    }
}
