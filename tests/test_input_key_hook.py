"""Run the panel key callback with a fake game."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from tests.native_hook_sources import native_hook_sources

from tests.test_world_input_capture import method

ROOT = Path(__file__).resolve().parents[1]


class InputKeyHookTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("rustc"), "requires Rust")
    def test_panel_receives_named_nonrepeat_presses(self):
        source = native_hook_sources()
        actual = method(source.replace("    pub(super) fn native_panel_key_event(", "    fn native_panel_key_event("), "native_panel_key_event")
        fixture = r"""
type KeyCode = i32;
mod game { pub struct ClientTurn; }
use game::ClientTurn;
mod keybinds {
    pub fn key_name(key: i32) -> Option<&'static str> {
        (key == 1).then_some("key.keyboard.a")
    }
}
#[derive(Default)]
struct Game { calls: Vec<&'static str> }
impl Game {
    fn native_panel_key(&mut self, _lp: &mut ClientTurn, name: &'static str) { self.calls.push(name); }
    METHOD
}
#[test]
fn panel_receives_only_named_nonrepeat_presses() {
    let mut game = Game::default();
    let mut lp = ClientTurn;
    game.native_panel_key_event(&mut lp, 1, true, false);
    game.native_panel_key_event(&mut lp, 1, true, true);
    game.native_panel_key_event(&mut lp, 1, false, false);
    game.native_panel_key_event(&mut lp, 2, true, false);
    assert_eq!(game.calls, ["key.keyboard.a"]);
}
""".replace("METHOD", actual)
        target = ROOT / "target"
        target.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=target) as folder:
            src, exe = Path(folder) / "panel.rs", Path(folder) / "panel.exe"
            src.write_text(fixture, encoding="utf-8")
            subprocess.run(["rustc", "--edition=2024", "--test", str(src), "-o", str(exe)], check=True)
            subprocess.run([str(exe)], check=True)
