"""The game's typed Driver for harnesses (sunrise#7300): `sunrise-dev` started as a child, steps on its
standard input, one reply line each on its standard output.

`sunrise-dev` is the official game with its built-in mods (crates/sunrise-dev); build it in the release
profile to measure:

    cargo build --release -p sunrise-dev

A step is the `step` name with its fields (crates/sunrise-sim/src/driver.rs, `Step`), and its reply is
the JSON the control command of the same name replied with:

    game = driver.DevGame(driver.binary(build), ["--resources", res, "--offscreen"], cwd=work, env=env, log=log)
    game("status")["screen"]
    game("bench", seconds=4, raw=True)["frame_ms"]
    game.fly(start, end, 12, 30, raw=True)
    game.quit()

A refused step raises `StepError` with the game's reason. No socket: the steps travel inside the game's
process.
"""

import json
import queue
import subprocess
import sys
import threading
from pathlib import Path


class StepError(RuntimeError):
    """The game refused a step; the message is its reason."""


def binary(build):
    """`sunrise-dev` in a Cargo profile folder (`target/release`)."""
    return Path(build).resolve() / ("sunrise-dev.exe" if sys.platform == "win32" else "sunrise-dev")


class DevGame:
    """A `sunrise-dev` child: `game(step, **fields)` sends a step and returns its reply."""

    def __init__(self, exe, args=(), cwd=None, env=None, log=None):
        exe = Path(exe)
        if not exe.exists():
            raise FileNotFoundError(f"{exe} missing: cargo build --release -p sunrise-dev")
        self.log = log
        self.proc = subprocess.Popen([str(exe), *map(str, args)], cwd=cwd, env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=log or subprocess.DEVNULL, text=True,
                                     encoding="utf-8", bufsize=1)
        self.pid = self.proc.pid
        self._next = 0
        self._replies = queue.Queue()
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()

    def _read(self):
        """Replies to the queue; whatever else the game prints to the log."""
        for line in self.proc.stdout:
            reply = None
            if line.startswith("{"):
                try:
                    reply = json.loads(line)
                except ValueError:
                    pass
            if isinstance(reply, dict) and "id" in reply:
                self._replies.put(reply)
            elif self.log:
                self.log.write(line)
                self.log.flush()
        self._replies.put(None)

    def __call__(self, step, timeout=600, **fields):
        """Sends `step` with `fields` and returns its reply; `StepError` when the game refuses it."""
        return self.send({"step": step, **fields}, timeout)

    def send(self, step, timeout=600):
        """Sends a whole step (a dict with its `step` name) and returns its reply."""
        self._next += 1
        ident = self._next
        try:
            self.proc.stdin.write(json.dumps({"id": ident, **step}) + "\n")
            self.proc.stdin.flush()
        except (OSError, ValueError) as e:
            raise OSError(f"the game has exited: {e}") from e
        while True:
            try:
                reply = self._replies.get(timeout=timeout)
            except queue.Empty:
                raise TimeoutError(f"{step['step']}: no reply in {timeout} s") from None
            if reply is None:
                raise OSError(f"{step['step']}: the game exited (status {self.proc.poll()})")
            if reply["id"] == ident:
                break
        if "error" in reply:
            raise StepError(f"{step['step']}: {reply['error']}")
        return reply["reply"]

    def fly(self, start, end, seconds, pitch=10, raw=False, timeout=600):
        """`fly`: the camera from `start` to `end` in `seconds`; the flight's frame summary."""
        return self("fly", timeout=timeout, **{"from": list(start), "to": list(end), "seconds": seconds,
                                               "pitch": pitch, "raw": raw})

    def hold(self, at, pitch):
        """A zero-length flight: the player held at `at`, flying."""
        return self.fly(at, at, 0.1, pitch)

    def quit(self, timeout=60):
        """Saves and quits, then waits for the process; kills it if it does not end."""
        try:
            self("quit", timeout=timeout)
        except (OSError, TimeoutError, StepError):
            pass
        self.stop(timeout)

    def stop(self, timeout=60):
        """Ends standard input (the game quits at its end) and waits; kills the game if it does not end."""
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self._reader.join(timeout=10)
        self.proc.stdout.close()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.stop()
