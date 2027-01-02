#!/usr/bin/env python3
"""`sunrise-swap-when-empty`, Sunrise's own server.properties key, end to end on a dedicated server.

    python3 tools/server_swap_when_empty_e2e.py --bin-dir target/fast [--repeat N]

- off (default, key absent): pauses, logs neither swap line, and lets a bot join and stay connected.
- on (`sunrise-swap-when-empty=true`): after the pause, VmSwap grows, VmRSS drops under half, and
  `Moved {n} MB of unused memory to swap` is logged once per pause. A bot joins the sleeping server,
  leaves, and the server pauses and swaps again (`--repeat` times, default 2). Then it stops with
  exit code 0 and restarts on the same world.

Each server runs in a fresh folder with fresh SUNRISE_HOME and XDG folders (lab.game_env) on a
loopback free port. Build first:
    cargo build --profile fast -p sunrise-game --bin sunrise-client -p sunrise-bots
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import lab
from tools.server_bench import DONE, Server  # noqa: E402
from tools.server_sunrise_only_e2e import EXE, PLAIN, Failed, bot, joined, server  # noqa: E402

PAUSE_SECONDS = 3
PAUSE_TIMEOUT = 30
SWAP_TIMEOUT = 30
PAUSED = r'Server empty for \d+ seconds, pausing'
SWAPPED = re.compile(r'Moved (\d+) MB of unused memory to swap')
SWAP_WARN = 'Moved no memory to swap: this machine has no free swap, or its kernel does not allow it'
SWAP_ANY = f'(?:{SWAPPED.pattern})|(?:{re.escape(SWAP_WARN)})'


def swap_skip_reason():
    if sys.platform != 'linux':
        return f'not running on Linux ({sys.platform})'
    for line in Path('/proc/meminfo').read_text(encoding='utf-8').splitlines():
        if line.startswith('SwapFree:'):
            return None if int(line.split()[1]) > 0 else 'machine has no free swap (SwapFree is 0)'
    return 'SwapFree missing from /proc/meminfo'


def memory_mb(pid):
    fields = {}
    for line in Path(f'/proc/{pid}/status').read_text(encoding='utf-8').splitlines():
        key, _, rest = line.partition(':')
        if key in ('VmRSS', 'VmSwap'):
            fields[key] = round(int(rest.split()[0]) / 1024, 2)
    return {'rss_mb': fields['VmRSS'], 'swap_mb': fields['VmSwap']}


def wait_swap(s, after):
    s.wait_for(SWAP_ANY, SWAP_TIMEOUT, after=after)
    for line in s.since(after):
        if SWAP_WARN in line:
            raise Failed(f'on: {line}')
        if SWAPPED.search(line):
            return


def join_bot(bins, port, out, name):
    entry = bot(bins, port, out, name)
    if not joined(entry):
        raise Failed(f'{name} failed to join or disconnected: {entry["error"]}')
    return entry['joined_after_ms']


def check_off(bins, exe, scratch, out, repeat):
    s, port = server(bins, scratch / 'off', out, 'off',
                     {'pause-when-empty-seconds': str(PAUSE_SECONDS)}, exe=exe)
    try:
        before_pause_mb = memory_mb(s.process.pid)
        mark = 0
        after_pause_mb, after_leave_mb, join_ms = [], [], []
        for i in range(repeat):
            s.wait_for(PAUSED, PAUSE_TIMEOUT, after=mark)
            after_pause_mb.append(memory_mb(s.process.pid))
            mark = s.count()
            join_ms.append(join_bot(bins, port, out, f'Off{i}'))
            after_leave_mb.append(memory_mb(s.process.pid))
        lines = s.since(0)
    finally:
        s.stop()
    if s.process.returncode != 0:
        raise Failed(f'off: exited with {s.process.returncode}')
    if any(SWAPPED.search(l) or SWAP_WARN in l for l in lines):
        raise Failed('off: unexpected swap log line')
    return {
        'before_pause_mb': before_pause_mb,
        'after_pause_mb': after_pause_mb,
        'after_leave_mb': after_leave_mb,
        'join_ms': join_ms,
    }


def check_on(bins, exe, scratch, out, repeat):
    folder = scratch / 'on'
    s, port = server(bins, folder, out, 'on', {
        'pause-when-empty-seconds': str(PAUSE_SECONDS),
        'sunrise-swap-when-empty': 'true',
    }, exe=exe)
    try:
        before_pause_mb = memory_mb(s.process.pid)
        mark = 0
        after_pause_mb, after_leave_mb, join_ms = [], [], []
        for i in range(repeat):
            s.wait_for(PAUSED, PAUSE_TIMEOUT, after=mark)
            wait_swap(s, mark)
            paused = memory_mb(s.process.pid)
            if i == 0:
                if paused['swap_mb'] <= before_pause_mb['swap_mb']:
                    raise Failed(f'on: VmSwap did not grow: {before_pause_mb["swap_mb"]} -> {paused["swap_mb"]} MB')
                if paused['rss_mb'] * 2 >= before_pause_mb['rss_mb']:
                    raise Failed(f'on: VmRSS did not drop under half: '
                                 f'{before_pause_mb["rss_mb"]} -> {paused["rss_mb"]} MB')
            after_pause_mb.append(paused)
            mark = s.count()
            join_ms.append(join_bot(bins, port, out, f'On{i}'))
            after_leave_mb.append(memory_mb(s.process.pid))
        s.wait_for(PAUSED, PAUSE_TIMEOUT, after=mark)
        wait_swap(s, mark)
        after_pause_mb.append(memory_mb(s.process.pid))
        logged = sum(1 for l in s.since(0) if SWAPPED.search(l))
    finally:
        s.stop()
    if s.process.returncode != 0:
        raise Failed(f'on: exited with {s.process.returncode}')
    if logged != repeat + 1:
        raise Failed(f'on: expected {repeat + 1} swap lines, got {logged}')
    restarted = Server([exe, '--resources', lab.RESOURCES, '--dedicated', '--nogui'], folder, out / 'on-restart.log')
    try:
        restarted.wait_for(DONE, 300)
    finally:
        restarted.stop()
    if restarted.process.returncode != 0:
        raise Failed(f'on-restart: exited with {restarted.process.returncode}')
    return {
        'before_pause_mb': before_pause_mb,
        'after_pause_mb': after_pause_mb,
        'after_leave_mb': after_leave_mb,
        'join_ms': join_ms,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--bin-dir', default=str(lab.ROOT / 'target/fast'))
    parser.add_argument('--out', default=str(lab.LOCAL / 'server-swap-when-empty-e2e'))
    parser.add_argument('--repeat', type=int, default=2, help='number of join measurements per mode')
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error('--repeat must be at least 1')
    reason = swap_skip_reason()
    if reason is not None:
        sys.exit(f'server_swap_when_empty_e2e skipped: {reason}')
    bins, out = Path(args.bin_dir).resolve(), Path(args.out)
    exe, bots = bins / PLAIN, bins / f'sunrise-bots{EXE}'
    for path in (exe, bots):
        if not path.exists():
            sys.exit(f'{path} is missing: build with cargo build --profile fast '
                     f'-p sunrise-game --bin sunrise-client -p sunrise-bots')
    if not lab.RESOURCES.exists():
        sys.exit(f'prepared game resources are missing at {lab.RESOURCES}: prepare them with '
                 f'python3 tools/lab.py prepare from your own Minecraft client and server jars')
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    os.environ.update(lab.game_env())
    with tempfile.TemporaryDirectory(prefix='server-swap-when-empty-e2e-') as scratch:
        try:
            off = check_off(bins, exe, Path(scratch), out, args.repeat)
            print(f'off: ok (join_ms={off["join_ms"]})', file=sys.stderr)
            on = check_on(bins, exe, Path(scratch), out, args.repeat)
        except (Failed, RuntimeError) as e:
            sys.exit(f'server_swap_when_empty_e2e failed (logs in {out}): {e}')
    print(json.dumps({'off': off, 'on': on}, indent=2))


if __name__ == '__main__':
    main()
