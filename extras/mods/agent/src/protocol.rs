//! The control protocol `sunrise-ctl` speaks: one text line in, one JSON line out
//! (docs/agent-control.md). Only this mod and its `sunrise-ctl` speak it; the engine has no
//! control-line seam.
use serde_json::{Value, json};

/// The control protocol's version (`docs/api/stability.md`): before 1.0 an
/// addition makes the next patch and a breaking change the next line.
pub const PROTOCOL: &str = "0.1.0";

/// The command groups the game serves, as `help` chains them: what `hello` reports as its
/// features. Unchanged by the move out of the engine, so `sunrise-ctl --api` and the
/// launcher's `game_hello` see the same game.
pub const FEATURES: &[&str] = &[
    "game", "station", "blocks", "lan", "friends", "render", "sculk", "agent", "ui", "options",
    "events", "saves", "pad",
];

/// `hello`: the protocol the socket speaks, the game's release and the command groups it serves.
pub fn hello(release: &str) -> Value {
    json!({
        "protocol": PROTOCOL,
        "release": release,
        "features": FEATURES,
    })
}

/// What a command family made of a line.
#[derive(Debug, PartialEq)]
pub enum Handled {
    /// Answer now.
    Reply(Value),
    /// The family keeps the reply channel and answers on a later frame or tick.
    Deferred,
    /// Not this family's command.
    No,
}

/// The JSON line an error is answered with: `{"error": "..."}`, as the engine answered.
pub fn error_line(message: &str) -> String {
    json!({ "error": message }).to_string()
}

/// The words of a line, split as the engine split them (on whitespace).
pub fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_reports_the_protocol_release_and_features() {
        assert_eq!(
            hello("26.3.0").to_string(),
            r#"{"features":["game","station","blocks","lan","friends","render","sculk","agent","ui","options","events","saves","pad"],"protocol":"0.1.0","release":"26.3.0"}"#
        );
    }

    #[test]
    fn errors_are_one_json_object() {
        assert_eq!(error_line("no \"world\""), r#"{"error":"no \"world\""}"#);
    }

    #[test]
    fn words_split_on_any_whitespace() {
        assert_eq!(words("  key\tw  down "), ["key", "w", "down"]);
        assert!(words("   ").is_empty());
    }
}
