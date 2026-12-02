//! Raw input and the view: `key`, `release`, `mouse`, `look`, `turn`, `hotbar`, `window-focus`.
//!
//! Keys go in through vanilla's keyboard entry point (`ClientHost::inject_key`, which is
//! `KeyboardHandler.keyPress`), mouse buttons through `MouseHandler.onButton`, so the game
//! treats them as it treats the player's own: debug keys, screens, then key mappings.
use crate::protocol::Handled;
use mod_api::{ClientHost, ClientModifiers, KeyAction};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// The keys and mouse buttons this mod holds down now, so `release` lets go of each.
static HELD: Mutex<Held> = Mutex::new(Held {
    keys: BTreeSet::new(),
    buttons: BTreeSet::new(),
});

struct Held {
    keys: BTreeSet<String>,
    buttons: BTreeSet<i32>,
}

fn held() -> std::sync::MutexGuard<'static, Held> {
    HELD.lock().unwrap_or_else(|p| p.into_inner())
}

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "key KEY down|up|tap|repeat     press, release or auto-repeat a key (w a s d space shift ctrl e q esc f3 1-9 arrows ...)",
    "release                        release every key and mouse button",
    "mouse left|right|middle down|up|click",
    "look YAW PITCH                 set the view direction in degrees",
    "turn DYAW DPITCH               rotate the view",
    "hotbar 1-9                     select a hotbar slot",
    "window-focus true|false        deliver a window focus change, as losing or regaining focus does",
];

/// The vanilla key name (`key.keyboard.w`) for a key as a control line names it: a vanilla
/// name as a recording writes it, a single letter or digit, or one of the short names.
pub fn vanilla_key(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    if name.starts_with("key.keyboard.") {
        return Some(name);
    }
    if let [c @ (b'a'..=b'z' | b'0'..=b'9')] = name.as_bytes() {
        return Some(format!("key.keyboard.{}", char::from(*c)));
    }
    let key = match name.as_str() {
        "space" => "space",
        "shift" | "lshift" => "left.shift",
        "ctrl" | "control" | "lctrl" => "left.control",
        // The edit modifier on macOS (Cmd+A selects all there).
        "super" | "cmd" | "meta" => "left.win",
        "esc" | "escape" => "escape",
        "tab" => "tab",
        "enter" | "return" => "enter",
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f11" => name.as_str(),
        "slash" | "/" => "slash",
        "backspace" => "backspace",
        "pageup" => "page.up",
        "pagedown" => "page.down",
        "left" | "right" | "up" | "down" => name.as_str(),
        _ => return None,
    };
    Some(format!("key.keyboard.{key}"))
}

fn ok() -> Result<Handled, String> {
    Ok(Handled::Reply(json!({ "ok": true })))
}

fn arg<'a>(words: &[&'a str], i: usize) -> Result<&'a str, String> {
    words
        .get(i)
        .copied()
        .ok_or_else(|| format!("missing argument {i} for {}", words[0]))
}

fn number(words: &[&str], i: usize) -> Result<f32, String> {
    let word = arg(words, i)?;
    word.parse()
        .map_err(|_| format!("invalid float literal: {word}"))
}

/// One key action through `KeyboardHandler.keyPress`; an error when the game refused it.
fn press(host: &mut dyn ClientHost, key: &str, action: KeyAction) -> Result<(), String> {
    if host.inject_key(key, action, ClientModifiers::default()) {
        match action {
            KeyAction::Release => held().keys.remove(key),
            _ => held().keys.insert(key.to_owned()),
        };
        Ok(())
    } else {
        Err("no world or screen takes keys now".into())
    }
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    match words[0] {
        "key" => {
            let name = arg(words, 1)?;
            let key = vanilla_key(name).ok_or_else(|| format!("unknown key {name}"))?;
            match arg(words, 2)? {
                "down" => press(host, &key, KeyAction::Press)?,
                "repeat" => press(host, &key, KeyAction::Repeat)?,
                "up" => press(host, &key, KeyAction::Release)?,
                "tap" => {
                    press(host, &key, KeyAction::Press)?;
                    press(host, &key, KeyAction::Release)?;
                }
                action => {
                    return Err(format!(
                        "key action must be down, up, tap or repeat, not {action}"
                    ));
                }
            }
            ok()
        }
        "release" => {
            // What this mod holds, each let go through the same entry point that pressed it.
            let (keys, buttons) = {
                let mut held = held();
                (
                    std::mem::take(&mut held.keys),
                    std::mem::take(&mut held.buttons),
                )
            };
            for key in keys {
                host.inject_key(&key, KeyAction::Release, ClientModifiers::default());
            }
            for button in buttons {
                host.inject_pointer_button(button, false, ClientModifiers::default());
            }
            ok()
        }
        "mouse" => {
            let button = match arg(words, 1)? {
                "left" => 0,
                "right" => 1,
                "middle" => 2,
                other => return Err(format!("unknown mouse button {other}")),
            };
            let mut click = |pressed: bool| {
                if host.inject_pointer_button(button, pressed, ClientModifiers::default()) {
                    if pressed {
                        held().buttons.insert(button);
                    } else {
                        held().buttons.remove(&button);
                    }
                    Ok(())
                } else {
                    Err("no world takes mouse buttons now".to_string())
                }
            };
            match arg(words, 2)? {
                "down" => click(true)?,
                "up" => click(false)?,
                "click" => {
                    click(true)?;
                    click(false)?;
                }
                other => {
                    return Err(format!(
                        "mouse action must be down, up or click, not {other}"
                    ));
                }
            }
            ok()
        }
        "look" => {
            let yaw = number(words, 1)?;
            let pitch = number(words, 2)?.clamp(-90.0, 90.0);
            host.set_local_rotation(yaw, pitch)
                .map_err(|e| format!("{e:?}"))?;
            ok()
        }
        "turn" => {
            let yaw = number(words, 1)?;
            let pitch = number(words, 2)?;
            // Degrees, as `Entity.turn` degrees: the engine's 0.15-degree units.
            if !host.turn_player(f64::from(yaw / 0.15), f64::from(pitch / 0.15)) {
                return Err("no player yet".into());
            }
            ok()
        }
        "window-focus" => {
            let focused = match arg(words, 1)? {
                "true" => true,
                "false" => false,
                _ => return Err("window-focus true|false".into()),
            };
            if !host.inject_window_focus(focused) {
                return Err("no game window takes focus events now".into());
            }
            ok()
        }
        "hotbar" => {
            let slot: u8 = arg(words, 1)?
                .parse()
                .map_err(|_| "hotbar slot must be 1..9".to_string())?;
            if !(1..=9).contains(&slot) {
                return Err("hotbar slot must be 1..9".into());
            }
            host.select_hotbar_slot(slot - 1)
                .map_err(|e| format!("{e:?}"))?;
            ok()
        }
        _ => Ok(Handled::No),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_map_to_vanilla_key_names() {
        assert_eq!(vanilla_key("w").as_deref(), Some("key.keyboard.w"));
        assert_eq!(vanilla_key("7").as_deref(), Some("key.keyboard.7"));
        assert_eq!(
            vanilla_key("Shift").as_deref(),
            Some("key.keyboard.left.shift")
        );
        assert_eq!(vanilla_key("esc").as_deref(), Some("key.keyboard.escape"));
        assert_eq!(
            vanilla_key("pageup").as_deref(),
            Some("key.keyboard.page.up")
        );
        assert_eq!(vanilla_key("f3").as_deref(), Some("key.keyboard.f3"));
        assert_eq!(vanilla_key("/").as_deref(), Some("key.keyboard.slash"));
        assert_eq!(
            vanilla_key("key.keyboard.left.alt").as_deref(),
            Some("key.keyboard.left.alt")
        );
        assert_eq!(vanilla_key("f7"), None);
        assert_eq!(vanilla_key("ab"), None);
    }
}
