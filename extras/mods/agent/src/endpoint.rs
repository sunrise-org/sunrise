//! When the endpoint opens.
//!
//! A game started for an agent (`--control`, `--control-socket PATH`: `sunrise-ctl launch`, the
//! launcher's MCP `play`) opens it at registration, before the loading window, so `hello` and
//! `wait-ready` answer while the game loads. The engine no longer reads those options: they reach
//! the mod as the arguments the engine's parser didn't take (`RegistrationContext::program_args`).
//! A game the player started opens it only when they turn Agent Control on.
use std::path::{Path, PathBuf};

/// The endpoint the command line asks for: `--control` is the default endpoint, and
/// `--control-socket PATH` names one; a relative PATH is taken from `base`, the folder the game
/// was started in (`sunrise-ctl launch` and the launcher pass absolute paths). The last of the
/// two wins, as the engine's parser let it. `None` when neither is given.
pub fn from_args(args: &[String], base: &Path, default: PathBuf) -> Option<PathBuf> {
    let mut chosen = None;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--control" => chosen = Some(default.clone()),
            "--control-socket" => {
                if let Some(path) = words.next() {
                    chosen = Some(base.join(path));
                }
            }
            _ => {}
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn the_command_line_names_the_endpoint() {
        let game = Path::new("/games/a");
        let default = PathBuf::from("/run/sunrise-control.sock");
        assert_eq!(from_args(&args(&[]), game, default.clone()), None);
        assert_eq!(
            from_args(&args(&["--foo", "bar", "--control"]), game, default.clone()),
            Some(default.clone())
        );
        assert_eq!(
            from_args(
                &args(&["--control-socket", "c.sock"]),
                game,
                default.clone()
            ),
            Some(PathBuf::from("/games/a/c.sock"))
        );
        assert_eq!(
            from_args(
                &args(&["--control-socket", "/tmp/x.json"]),
                game,
                default.clone()
            ),
            Some(PathBuf::from("/tmp/x.json"))
        );
        assert_eq!(
            from_args(
                &args(&["--control-socket", "c.sock", "--control"]),
                game,
                default.clone()
            ),
            Some(default)
        );
    }
}
