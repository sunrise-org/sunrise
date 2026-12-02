//! The reads: `state`, `status`, `inventory`, `looking-at`, `entities`, `menu`, `effects`,
//! `screen`, `messages` and `chat-log`, and the item JSON they share (`item_json`).
//!
//! Each reads the game through the typed client API only, so it answers what this client has
//! been sent, as the engine's commands did.
pub mod entities;
pub mod item_json;
pub mod screen;
pub mod state;
pub mod title;

use crate::protocol::Handled;
use mod_api::ClientHost;

/// The `help` lines of this family, as the engine listed them.
pub const HELP: &[&str] = &[
    "state                          player, world, screen and crosshair target in one reply",
    "looking-at                     the block or entity under the crosshair (distance, face)",
    "entities [RADIUS] [TYPE]       mobs, dropped items and orbs near the player, nearest first",
    "inventory                      hotbar, main inventory, armor, offhand and carried stack",
    "screen                         the open screen or menu, its slots and its buttons",
    "messages [N]                   recent chat and system messages, title and action bar",
    "status                         game and player state",
    "chat-log [N]                   the newest N chat messages (default 10)",
    "menu                           JSON dump of the open menu, carried stack and inventory",
    "effects                        list active status effects",
];

/// The optional count argument at `i`, `default` when absent.
fn count(words: &[&str], i: usize, default: usize) -> Result<usize, String> {
    words.get(i).map_or(Ok(default), |n| {
        n.parse()
            .map_err(|_| "invalid digit found in string".to_string())
    })
}

/// This family's commands; `Handled::No` for any other.
pub fn command(host: &mut dyn ClientHost, words: &[&str]) -> Result<Handled, String> {
    let reply = match words[0] {
        "state" => state::state_value(host, state::extras()),
        "status" => state::status_value(host, state::extras().input),
        "looking-at" | "target" => {
            state::in_world(host)?;
            entities::looking_at(host)
        }
        "entities" => {
            state::in_world(host)?;
            let radius = words.get(1).map_or(Ok(32.0), |r| {
                r.parse::<f64>()
                    .map_err(|_| "invalid float literal".to_string())
            })?;
            entities::entities_value(host, radius, words.get(2).copied())
        }
        "inventory" => screen::inventory_value(host)?,
        "screen" => screen::screen_value(host),
        "menu" => screen::menu_value(host),
        "effects" => entities::effects_value(host),
        "messages" => screen::messages_value(host, count(words, 1, 20)?),
        "chat-log" => screen::chat_log_value(host, count(words, 1, 10)?),
        _ => return Ok(Handled::No),
    };
    Ok(Handled::Reply(reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_default_and_refuse_as_the_engine_did() {
        assert_eq!(count(&["messages"], 1, 20), Ok(20));
        assert_eq!(count(&["messages", "5"], 1, 20), Ok(5));
        assert_eq!(
            count(&["chat-log", "x"], 1, 10),
            Err("invalid digit found in string".to_string())
        );
    }
}
