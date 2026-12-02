//! `sunrise-dev`: the official game, built-in mods on, driven through the engine's typed Driver
//! (sunrise#7300, R2 and R3) by the program that started it. Never shipped: the perf and
//! diagnostic harnesses (`tools/driver.py`) build it in the release profile, so a built-in's PR
//! measures the same game players run.
//!
//! The game's own arguments pass through (`--resources`, `--offscreen`, `--game-dir`...). Each line
//! of standard input is one step, `{"id": ID, "step": NAME, ...its fields}`
//! (`sunrise_sim::driver::Step`), and each gets one line on standard output, in order:
//! `{"id": ID, "reply": REPORT}`, the JSON its control command replied with, or
//! `{"id": ID, "error": REASON}`; a reader matches replies by `id` and skips the other lines the
//! game prints. The game quits when standard input ends. No socket: the steps travel inside the
//! process.
#![forbid(unsafe_code)]

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};
use sunrise_sim::driver::{self, Client, Step};

/// The longest a step may take: a 24-hour bench, then the benchmark's 10-minute load limit.
const STEP_LIMIT: Duration = Duration::from_secs(86_400 + 600);

fn main() {
    let (client, queue) = driver::channel();
    if driver::install(queue).is_err() {
        eprintln!("Sunrise: another driver already holds this game");
        std::process::exit(1);
    }
    std::thread::Builder::new()
        .name("sunrise-dev-steps".into())
        .spawn(move || steps(&client))
        .expect("spawn the step reader");
    sunrise_official::register();
    sunrise_game::main_with(sunrise_official::BUILTINS);
}

/// Answers standard input's steps one at a time; at its end, quits the game.
fn steps(client: &Client) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let answer = answer(client, &line).to_string();
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{answer}")
            .and_then(|()| out.flush())
            .is_err()
        {
            break;
        }
    }
    let _ = client.call(Step::Quit, STEP_LIMIT);
}

/// One input line's answer, carrying the line's `id` back.
fn answer(client: &Client, line: &str) -> Value {
    let mut request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(e) => return json!({ "id": null, "error": format!("not a JSON step: {e}") }),
    };
    let id = request
        .as_object_mut()
        .and_then(|fields| fields.remove("id"))
        .unwrap_or(Value::Null);
    let step: Step = match serde_json::from_value(request) {
        Ok(step) => step,
        Err(e) => return json!({ "id": id, "error": format!("not a step: {e}") }),
    };
    match client.call(step, STEP_LIMIT) {
        Ok(report) => json!({ "id": id, "reply": report }),
        Err(error) => json!({ "id": id, "error": error }),
    }
}
