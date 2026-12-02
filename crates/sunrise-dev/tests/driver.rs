//! The Driver answers through the real game's frame loop: `sunrise-dev` started offscreen, steps
//! on its standard input, replies on its standard output.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

#[path = "../../sunrise-core/src/prepared_test_root.rs"]
mod prepared_test_root;

struct Game {
    child: Child,
    input: Option<ChildStdin>,
    replies: mpsc::Receiver<Value>,
}

impl Game {
    /// The reply to `step`, sent with `id`; the game's other output is skipped.
    fn step(&mut self, id: u64, mut step: Value) -> Value {
        step["id"] = json!(id);
        let input = self.input.as_mut().expect("standard input is open");
        writeln!(input, "{step}").unwrap();
        input.flush().unwrap();
        loop {
            let reply = self
                .replies
                .recv_timeout(Duration::from_secs(600))
                .expect("the game answers");
            if reply["id"] == json!(id) {
                return reply;
            }
        }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "daily"]
fn driver_steps_answer_through_the_frame_loop() {
    let resources = prepared_test_root::prepared_root(&[]);
    let root = tempfile::tempdir().unwrap();
    let game_dir = root.path().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_sunrise-dev"))
        .arg("--resources")
        .arg(&resources)
        .args(["--offscreen", "--no-pause"])
        .arg("--game-dir")
        .arg(&game_dir)
        .current_dir(&game_dir)
        .env("SUNRISE_HOME", root.path().join("home"))
        .env("SUNRISE_LAUNCHER_HOME", root.path().join("launcher"))
        .env("XDG_DATA_HOME", root.path().join("xdg-data"))
        .env("XDG_CONFIG_HOME", root.path().join("xdg-config"))
        .env("SUNRISE_LAUNCHER_NO_SELF_UPDATE", "1")
        .env("SUNRISE_NO_AUDIO", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let (send, replies) = mpsc::channel();
    std::thread::spawn(move || {
        for line in output.lines().map_while(Result::ok) {
            if let Ok(reply) = serde_json::from_str::<Value>(&line) {
                let _ = send.send(reply);
            }
        }
    });
    let mut game = Game {
        child,
        input: Some(input),
        replies,
    };

    // Answered on the game thread as it polls the queue: the title screen, with its renderer.
    let status = game.step(1, json!({"step": "status"}));
    assert_eq!(status["reply"]["screen"], "title", "{status}");
    assert!(status["reply"]["renderer"]["gpu"].is_string(), "{status}");

    // A bench answers on a later frame, once its second has passed: frames were drawn.
    let bench = game.step(2, json!({"step": "bench", "seconds": 1}));
    assert!(bench["reply"]["frames"].as_u64() > Some(0), "{bench}");

    // A switch's report is its command's reply.
    let sides = game.step(3, json!({"step": "section-sides", "mode": "off"}));
    assert_eq!(
        sides["reply"],
        json!({"ok": true, "sides": false}),
        "{sides}"
    );

    // Refusals are the game's reasons, and a line that is no step is refused by the binary.
    let refused = game.step(4, json!({"step": "tp", "at": [0, 64, 0]}));
    assert_eq!(refused["error"], "no player yet", "{refused}");
    let unknown = game.step(5, json!({"step": "teleport"}));
    assert!(
        unknown["error"].as_str().unwrap().starts_with("not a step"),
        "{unknown}"
    );

    // The end of standard input quits the game.
    drop(game.input.take());
    let status = game.child.wait().unwrap();
    assert!(status.success(), "{status}");
}
