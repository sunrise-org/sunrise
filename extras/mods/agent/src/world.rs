//! Block reads of the level this client shows: `block`, `blocks`, `light`, `find-block`.
//!
//! Every read goes through the typed level reads, so it sees what the server sent this client
//! for the chunks it holds, as the engine's commands did.
use crate::protocol::Handled;
use mod_api::{BlockState, ClientHost, HostBlockStates, LevelRef, LightLayer};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "block X Y Z                    one block: its id, its state and whether its chunk is loaded",
    "blocks X1 Y1 Z1 X2 Y2 Z2       every block that isn't air in a box, with a count per block",
    "light X1 Y1 Z1 X2 Y2 Z2        sky and block light in a box, one hex digit a block",
    "find-block BLOCK [RADIUS]      the nearest blocks of a kind around the player (radius 1..64)",
];

/// The most blocks one `blocks` or `light` request covers, as the engine's commands allowed.
const MAX_BOX: i64 = 32768;

/// The level the player is in, and the player's eye.
fn level(host: &dyn ClientHost) -> Result<(LevelRef, [f64; 3]), String> {
    let player = host.local_player().ok_or("no world yet")?;
    let entity = player.entity();
    let level = entity.level(host).ok_or("no world yet")?;
    let eye = entity.eye_position(host).ok_or("no player")?;
    Ok((level, eye))
}

fn int(words: &[&str], i: usize) -> Result<i32, String> {
    let word = words
        .get(i)
        .ok_or_else(|| format!("missing argument {i} for {}", words[0]))?;
    word.parse()
        .map_err(|_| format!("invalid digit found in string: {word}"))
}

fn pos(words: &[&str], at: usize) -> Result<[i32; 3], String> {
    Ok([int(words, at)?, int(words, at + 1)?, int(words, at + 2)?])
}

/// The two corners of a box request, lowest first, refused past [`MAX_BOX`] blocks.
fn corners(words: &[&str]) -> Result<([i32; 3], [i32; 3]), String> {
    let (p, q) = (pos(words, 1)?, pos(words, 4)?);
    let lo = [0, 1, 2].map(|i| p[i].min(q[i]));
    let hi = [0, 1, 2].map(|i| p[i].max(q[i]));
    let volume: i64 = (0..3).map(|i| i64::from(hi[i] - lo[i] + 1)).product();
    if volume > MAX_BOX {
        return Err(format!("{volume} blocks; at most {MAX_BOX} per request"));
    }
    Ok((lo, hi))
}

/// A state's block id and its full state string; air where nothing is loaded, as the engine's
/// world read answered.
pub(crate) fn names(host: &dyn ClientHost, state: Option<BlockState>) -> (String, String) {
    let Some(state) = state else {
        return ("minecraft:air".into(), "minecraft:air".into());
    };
    let string = host.block_state_string(state).unwrap_or_else(|| "?".into());
    let id = string.split('[').next().unwrap_or(&string).to_owned();
    (id, string)
}

pub(crate) fn block_json(host: &dyn ClientHost, level: LevelRef, at: [i32; 3]) -> Value {
    let (block, state) = names(host, level.block_state(host, at));
    json!({
        "pos": at,
        "block": block,
        "state": state,
        "loaded": level.is_loaded(host, at),
    })
}

pub(crate) fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let reply = match words[0] {
        "block" => {
            let (level, _) = level(host)?;
            block_json(host, level, pos(words, 1)?)
        }
        "blocks" => {
            let (level, _) = level(host)?;
            let (lo, hi) = corners(words)?;
            let mut list = Vec::new();
            let mut counts: BTreeMap<String, u32> = BTreeMap::new();
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    for x in lo[0]..=hi[0] {
                        let Some(state) = level.block_state(host, [x, y, z]) else {
                            continue;
                        };
                        if host.block_states().is_air(state) != Some(false) {
                            continue;
                        }
                        let (block, string) = names(host, Some(state));
                        *counts.entry(block).or_insert(0) += 1;
                        list.push(json!([x, y, z, string]));
                    }
                }
            }
            json!({ "from": lo, "to": hi, "counts": counts, "blocks": list })
        }
        "light" => {
            let (level, _) = level(host)?;
            let (lo, hi) = corners(words)?;
            // One hex digit per block, x fastest, then z, then y; `.` outside the loaded chunks.
            let (mut sky, mut block) = (String::new(), String::new());
            let digit = |v: Option<i32>| {
                v.and_then(|v| u32::try_from(v).ok())
                    .and_then(|v| char::from_digit(v, 16))
                    .unwrap_or('.')
            };
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    for x in lo[0]..=hi[0] {
                        sky.push(digit(level.brightness(host, LightLayer::Sky, [x, y, z])));
                        block.push(digit(level.brightness(host, LightLayer::Block, [x, y, z])));
                    }
                }
            }
            json!({ "from": lo, "to": hi, "sky": sky, "block": block })
        }
        "find-block" => {
            let (level, eye) = level(host)?;
            let name = words.get(1).ok_or("missing argument BLOCK")?;
            let want = if name.contains(':') {
                (*name).to_owned()
            } else {
                format!("minecraft:{name}")
            };
            let radius = match words.get(2) {
                Some(r) => r
                    .parse::<i32>()
                    .map_err(|_| format!("invalid digit found in string: {r}"))?,
                None => 32,
            }
            .clamp(1, 64);
            let c = eye.map(|v| v.floor() as i32);
            let mut found = Vec::new();
            // The overworld's build height, as the engine's command searched.
            for y in (c[1] - radius).max(-64)..=(c[1] + radius).min(319) {
                for z in c[2] - radius..=c[2] + radius {
                    for x in c[0] - radius..=c[0] + radius {
                        let is = level
                            .block(host, [x, y, z])
                            .and_then(|key| key.id(host))
                            .is_some_and(|id| id == want);
                        if is {
                            let d = distance(eye, [x, y, z].map(|v| f64::from(v) + 0.5));
                            found.push((d, [x, y, z]));
                        }
                    }
                }
            }
            found.sort_by(|a, b| a.0.total_cmp(&b.0));
            json!({
                "block": want,
                "count": found.len(),
                "nearest": found.iter().take(16).map(|(d, p)| json!({ "pos": p, "distance": d })).collect::<Vec<_>>(),
            })
        }
        _ => return Ok(Handled::No),
    };
    Ok(Handled::Reply(reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_is_ordered_and_bounded() {
        let words = ["blocks", "5", "70", "-3", "1", "64", "2"];
        assert_eq!(corners(&words), Ok(([1, 64, -3], [5, 70, 2])));
        let words = ["light", "0", "0", "0", "31", "31", "32"];
        assert_eq!(
            corners(&words),
            Err("33792 blocks; at most 32768 per request".to_string())
        );
    }

    #[test]
    fn distance_is_euclidean() {
        assert_eq!(distance([0.0, 0.0, 0.0], [3.0, 4.0, 0.0]), 5.0);
    }
}
