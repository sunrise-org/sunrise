"""Replay a finite socket fixture through the existing dedicated scene gate."""

import argparse
from copy import deepcopy
from collections import Counter
from dataclasses import dataclass
import gzip
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
import struct
import subprocess
import time

from tools import lab, net_capture, state_digest_scene as scene, world_compare
from tools.state_digest_players import free_port, server_properties

LEVELS = {'overworld', 'the_nether', 'the_end'}
ACTORS = re.compile(r'[A-Za-z][A-Za-z0-9_]{0,14}')
LABEL = re.compile(r'[a-z][a-z0-9_-]{0,47}')
COUNTS = ('issued', 'admitted', 'completed', 'refused')
OPS = {'switch', 'move', 'portal', 'death', 'respawn', 'hopper', 'board', 'mounted_trip', 'retire_cart', 'freeze', 'thaw'}
WIRE = {'move': 'move_player_pos', 'respawn': 'client_command', 'portal': 'move_player_pos', 'board': 'interact'}
MODES = {'proof', 'timing'}


def check(condition, message):
    if not condition:
        raise ValueError(message)


def fields(value, required):
    check(isinstance(value, dict) and set(value) == set(required.split()),
          f'expected fields {required}, got {value!r}')


def integer(value, minimum=0):
    return type(value) is int and value >= minimum


def line(value):
    return isinstance(value, str) and bool(value.strip()) and not any(c in value for c in '\r\n\x00')


def position(value):
    return (isinstance(value, list) and len(value) == 3
            and all(type(x) in (int, float) and math.isfinite(x) and abs(x) <= 30_000_000 for x in value))


@dataclass(frozen=True)
class Tape:
    header: dict
    rows: list


def distinct_keys(pairs):
    result = {}
    for key, value in pairs:
        check(key not in result, f'duplicate JSON key {key}')
        result[key] = value
    return result


def read_tape(path):
    data = [json.loads(row, object_pairs_hook=distinct_keys) for row in path.read_text().splitlines()]
    check(data, 'empty tape')
    h, *rows = data
    fields(h, 'version name scene seed transport protocol rules settings players setup warm final ticks expected receiver_transitions allowed_differences')
    check(integer(h['version'], 1) and h['version'] == 1 and h['transport'] == 'tcp' and h['protocol'] == '26.3', 'unsupported tape header')
    check(isinstance(h['scene'], str) and LABEL.fullmatch(h['scene']), 'bad scene')
    check(isinstance(h['name'], str) and LABEL.fullmatch(h['name']), 'bad tape name')
    check(integer(h['seed']) and integer(h['final'], 1) and integer(h['ticks']), 'bad seed or clock window')
    fields(h['rules'], 'spawn_mobs random_tick_speed')
    check(h['rules'] == {'spawn_mobs': False, 'random_tick_speed': 0}, 'unsupported rules')
    fields(h['settings'], 'view_distance simulation_distance pause_seconds warmup')
    settings = h['settings']
    check(integer(settings['view_distance'], 2) and settings['view_distance'] <= 32
          and integer(settings['simulation_distance'], 2) and settings['simulation_distance'] <= 32
          and settings['pause_seconds'] in (-1, 1) and integer(settings['warmup'], 1), 'bad settings')
    check(isinstance(h['setup'], list) and all(line(cmd) for cmd in h['setup']), 'bad setup')
    check(isinstance(h['warm'], list) and all(isinstance(level, str) for level in h['warm'])
          and len(set(h['warm'])) == len(h['warm'])
          and set(h['warm']) <= LEVELS, 'bad warm levels')
    check(h['allowed_differences'] == [], 'unsupported comparison exceptions')
    check(isinstance(h['players'], list), 'bad players')
    actors = {}
    for player in h['players']:
        fields(player, 'name occurrence level position')
        name = player['name']
        check(isinstance(name, str) and ACTORS.fullmatch(name) and name.lower() not in actors
              and integer(player['occurrence'], 1) and player['occurrence'] == 1 and player['level'] in h['warm']
              and position(player['position']), f'ambiguous or invalid player {player}')
        actors[name.lower()] = name
    transitions = h['receiver_transitions']
    check(isinstance(transitions, dict)
          and all(actor in actors.values() and integer(n, 1) for actor, n in transitions.items()),
          'invalid expected receiver transitions')
    check(isinstance(h['expected'], dict), 'bad expected ledger')
    for kind, counts in h['expected'].items():
        check(kind in OPS, f'unknown expected operation {kind}')
        fields(counts, 'issued admitted completed refused')
        check(all(integer(n) for n in counts.values())
              and counts['completed'] <= counts['admitted'] <= counts['issued']
              and counts['completed'] + counts['refused'] == counts['issued'],
              f'inconsistent expectations for {kind}')
    labels, wire_ticks = set(), set()
    previous = (0, 0)
    for row in rows:
        fields(row, 'tick ordinal label actor occurrence op args barrier')
        tick, ordinal, label, actor, op = (row[k] for k in ('tick', 'ordinal', 'label', 'actor', 'op'))
        check(integer(tick, 1) and tick <= h['final'] and integer(ordinal, 1)
              and (tick, ordinal) > previous, f'reversed or out-of-window row {label}')
        check(isinstance(label, str) and LABEL.fullmatch(label) and label not in labels, f'duplicate or bad label {label}')
        check(isinstance(op, str) and op in OPS and op in h['expected'], f'unknown operation {op}')
        console = op in {'freeze', 'thaw', 'hopper', 'retire_cart'}
        check(integer(row['occurrence']), f'invalid occurrence {label}')
        check((actor, row['occurrence']) == ('console', 0) if console else
              actor in actors.values() and row['occurrence'] == 1, f'ambiguous target {actor}')
        args = row['args']
        fields(args, {'switch': 'level position', 'move': 'position', 'portal': 'position',
                      'hopper': 'level block', 'mounted_trip': 'level block uuid', 'board': 'uuid', 'retire_cart': 'level tag', 'freeze': '', 'thaw': '', 'death': '', 'respawn': ''}[op])
        check('level' not in args or args['level'] in h['warm'], f'bad destination in {label}')
        check('position' not in args or position(args['position']), f'bad position in {label}')
        check('block' not in args or (position(args['block']) and all(type(x) is int for x in args['block'])),
              f'bad block in {label}')
        check('uuid' not in args or (isinstance(args['uuid'], str) and re.fullmatch('[0-9a-f]{32}', args['uuid'])),
              f'bad target UUID in {label}')
        check('tag' not in args or (isinstance(args['tag'], str) and LABEL.fullmatch(args['tag'])),
              f'bad cart tag in {label}')
        barrier = row['barrier']
        fields(barrier, 'name by wall condition')
        check(isinstance(barrier['name'], str) and LABEL.fullmatch(barrier['name'])
              and integer(barrier['by'], tick) and barrier['by'] < h['final']
              and integer(barrier['wall'], 1) and barrier['wall'] <= 120
              and (barrier['condition'] is None if op in {'freeze', 'thaw'} else
                   line(barrier['condition']) and barrier['condition'].startswith(('if ', 'unless ', 'in minecraft:'))),
              f'missing or invalid barrier in {label}')
        if op in WIRE:
            check(tick not in wire_ticks, f'ambiguous socket input at {tick}')
            wire_ticks.add(tick)
        previous = tick, ordinal
        labels.add(label)
    for row, following in zip(rows, rows[1:]):
        check(row['barrier']['by'] < following['tick'], f'phase overlaps {following["label"]}')
    return Tape(h, rows)


class Ledger:
    def __init__(self, expected):
        self.expected = expected
        self.operations = {}

    def issue(self, row):
        label = row['label']
        check(label not in self.operations, f'{label}: repeated operation')
        self.operations[label] = dict(kind=row['op'], actor=row['actor'], occurrence=row['occurrence'],
                                      issued=row['tick'], admitted=None, completed=None, refused=None)

    def record(self, label, event, stamp):
        op = self.operations[label]
        check(event in COUNTS[1:] and op[event] is None and op['completed'] is None and op['refused'] is None
              and (event != 'completed' or op['admitted'] is not None), f'{label}: invalid {event}')
        op[event] = stamp

    def summary(self):
        counts = {kind: dict.fromkeys(COUNTS, 0) for kind in self.expected}
        for op in self.operations.values():
            for event in COUNTS:
                counts[op['kind']][event] += op[event] is not None
        return counts

    def finish(self):
        check(all(op['completed'] is not None or op['refused'] is not None for op in self.operations.values()),
              'pending operation at closing boundary')
        actual = self.summary()
        check(actual == self.expected, f'wrong counts: expected {self.expected}, got {actual}')


def command(row):
    op, name, args = row['op'], row['actor'] + '0', row['args']
    if op == 'switch':
        x, y, z = args['position']
        return f'execute in minecraft:{args["level"]} run tp {name} {x} {y} {z}'
    if op == 'death':
        return f'kill {name}'
    if op == 'hopper':
        x, y, z = args['block']
        return f'execute in minecraft:{args["level"]} run setblock {x} {y} {z} air'
    if op == 'retire_cart':
        return f'execute in minecraft:{args["level"]} run kill @e[type=minecart,tag={args["tag"]},distance=0..]'
    if op == 'mounted_trip':
        x, y, z = args['block']
        return f'execute in minecraft:{args["level"]} run setblock {x} {y} {z} redstone_block'
    return {'freeze': 'tick freeze', 'thaw': 'tick unfreeze'}.get(op)


def socket_spec(row, fence, ids):
    op = row['op']
    body = b'\0' if op == 'respawn' else struct.pack('>dddB', *row['args']['position'], 1)
    return f'{fence}:{ids.index(WIRE[op])}:{body.hex()}'


def world_hash(world):
    digest = hashlib.sha256()
    for path in sorted(world.rglob('*')):
        if path.is_file() and path.name != 'session.lock':
            digest.update(path.relative_to(world).as_posix().encode() + b'\0')
            with path.open('rb') as source:
                digest.update(hashlib.file_digest(source, 'sha256').digest())
    return digest.hexdigest()


def template_manifest(args, header, world):
    definition = {key: header[key] for key in ('scene', 'seed', 'protocol', 'rules', 'setup', 'warm')}
    definition['preparation'] = 5
    definition['distances'] = [header['settings'][key] for key in ('view_distance', 'simulation_distance')]
    return {
        'definition': hashlib.sha256(json.dumps(definition, sort_keys=True).encode()).hexdigest(),
        'resources': hashlib.sha256((args.resources / 'sunrise-prepare.json').read_bytes()).hexdigest(),
        'sha256': world_hash(world),
    }


def prepare(directory, port, header, template=None):
    directory.mkdir()
    settings = header['settings']
    props = dict(server_properties(port), **{'allow-flight': 'true'})
    props.update({'level-seed': header['seed'], 'server-ip': '127.0.0.1', 'max-players': 64,
                  'view-distance': settings['view_distance'], 'simulation-distance': settings['simulation_distance'],
                  'pause-when-empty-seconds': settings['pause_seconds']})
    (directory / 'server.properties').write_text(''.join(f'{k}={v}\n' for k, v in props.items()))
    (directory / 'eula.txt').write_text('eula=true\n')
    if template:
        shutil.copytree(template, directory / 'world', ignore=shutil.ignore_patterns('session.lock', 'session.lock_old'))


def environment(home, digest):
    env = scene.scratch_env(home, None, False)
    for key in ('WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'SUNRISE_STATE_DIGEST_DETAIL', 'SUNRISE_STATE_DIGEST',
                'SUNRISE_STATE_TRANSCRIPT', 'SUNRISE_CRASH_FIXTURE'):
        env.pop(key, None)
    if digest:
        return lab.game_env(env, SUNRISE_TEST_SCENE_TICKS='1',
                            SUNRISE_STATE_DIGEST=digest, SUNRISE_STATE_DIGEST_DETAIL='1')
    return lab.game_env(env, SUNRISE_TEST_SCENE_TICKS='1')


def warm(server, h):
    for level in h['warm']:
        server.run([f'scene-warm minecraft:{level}'], timeout=125)


def prepare_end_fight(world):
    path = world / 'dimensions/minecraft/the_end/data/minecraft/ender_dragon_fight.dat'
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = {'needs_state_scanning': 0, 'dragon_killed': 1, 'previously_killed': 1,
             'sunrise_crystals_placed': 1}
    entries = b''.join(b'\x01' + struct.pack('>H', len(name)) + name.encode() + bytes([value])
                       for name, value in flags.items())
    location = b'\x0b\x00\x14exit_portal_location' + struct.pack('>iiii', 3, 0, 64, 0)
    path.write_bytes(gzip.compress(b'\x0a\x00\x00\x0a\x00\x04data' + entries + location + b'\0\0', mtime=0))


def initial_entities(header):
    return [cmd for cmd in header['setup'] if cmd.startswith('summon ') or ' run summon ' in cmd]


def sync_seeds(server, entity_id=scene.SYNC[1]):
    uniquifier, _, level_seed = scene.SYNC
    lines = server.run([f'digest-sync {uniquifier} {entity_id} {level_seed}'])
    check(any('digest-sync done' in line for line in lines), 'server did not synchronize digest seeds')


def generate(args, tape):
    port = free_port()
    args.out.mkdir(exist_ok=False, parents=True)
    prepare(args.out / 'seed', port, tape.header)
    prepare_end_fight(args.out / 'seed' / 'world')
    server = scene.Server(args.binary, args.resources, args.out / 'seed', environment(args.out / 'home', None), freeze=True)
    try:
        server.wait_for('Scene tick gate ready', timeout=60)
        server.run(['gamerule spawn_mobs false', 'gamerule random_tick_speed 0',
                    'gamerule advance_time false', 'gamerule advance_weather false',
                    'time set 1000', 'weather clear'])
        preloads = [cmd for cmd in tape.header['setup'] if 'forceload add ' in cmd]
        server.run(preloads)
        warm(server, tape.header)
        server.run([cmd for cmd in tape.header['setup'] if cmd not in preloads and cmd not in initial_entities(tape.header)])
        advance(server, 1, 120)
        server.run([f'execute in minecraft:{level} run kill @e[type=item,distance=0..]'
                    for level in tape.header['warm']])
        if 'the_end' in tape.header['warm']:
            server.run(['execute in minecraft:the_end run kill @e[type=end_crystal,distance=0..]'])
        server.run(['save-all flush'], timeout=120)
    finally:
        server.stop()
    world = args.out / 'seed' / 'world'
    check(server.process.returncode == 0 and (world / 'level.dat').exists(), 'scene generation failed')
    (args.out / 'template.json').write_text(json.dumps(template_manifest(args, tape.header, world), indent=2) + '\n')


def join(server, player, args, rows, port, env, offset, entity_id, processes):
    name = player['name']
    ids = net_capture.load_names()['play', 'serverbound']
    actions = [row for row in rows if row['actor'] == name and row['op'] in WIRE]
    packets = [socket_spec(row, row['tick'] + offset, ids) for row in actions if row['op'] != 'board']
    interactions = [f'{row["tick"] + offset}:{row["args"]["uuid"]}' for row in actions if row['op'] == 'board']
    if args.control == 'repeat-input' and packets:
        packets = [packets[0], *packets]
    options = ['--raw', ','.join(packets)] if packets else []
    if interactions:
        options.extend(['--scene-interact', ','.join(interactions)])
    with (args.out / f'{name}.log').open('w') as log:
        processes.append(subprocess.Popen(
            [args.bots, '--server', f'127.0.0.1:{port}', '--bots', '1', '--name', name, '--scene-tape',
             '--view-distance', str(args.view_distance), *options],
            cwd=args.out, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, env=env))
    start = len(server.lines)
    server.run([f'scene-config {name}0', 'scene-ticks 2'], timeout=60)
    sync_seeds(server, entity_id)
    server.run([f'scene-join {name}0', 'scene-ticks 1'], timeout=60)
    server.wait_for(f'{name}0 joined the game', start=start, timeout=10)
    x, y, z = player['position']
    server.run([f'execute in minecraft:{player["level"]} run tp {name}0 {x} {y} {z}'])


def advance(server, count, timeout):
    if count:
        server.run([f'scene-ticks {count}'], timeout=timeout)


def witness(server, condition, label, timeout):
    marker = 'ROUTETAPE-' + label
    replies = server.run([f'execute {condition} run say {marker}'], timeout=timeout)
    count = sum(reply.endswith(marker) for reply in replies)
    check(count <= 1, f'{label}: repeated witness')
    return bool(count)


def captured_boundaries(path, expected_connections):
    boundaries = dict(opening=Counter(), closing=Counter())
    markers = {f'ROUTETAPE-{key.upper()}'.encode().hex(): key for key in boundaries}
    with path.open() as source:
        for line in source:
            event = json.loads(line)
            if event.get('state') == 'play' and event.get('dir') == 's2c' and event.get('name') == 'disguised_chat':
                for payload, boundary in markers.items():
                    if payload in event['data']:
                        boundaries[boundary][event['conn']] += 1
    for name, seen in boundaries.items():
        check(len(seen) == expected_connections and all(count == 1 for count in seen.values()),
              f'{name} boundary: expected one receipt for each of {expected_connections} peers, got {dict(seen)}')
    check(boundaries['opening'].keys() == boundaries['closing'].keys(), 'boundary connection occurrences differ')
    return {key: sorted(seen) for key, seen in boundaries.items()}


def report(out, row):
    (out / 'result.json').write_text(json.dumps(row, indent=2, sort_keys=True) + '\n')


def socket_receipts(path):
    return Counter((int(tick), int(packet))
                   for tick, packet in re.findall(r'^scene input (\d+) (\d+)$', path.read_text(), re.M))


def terminal_witness(args, server, row, label, timeout):
    condition = row['barrier']['condition']
    if not witness(server, condition, label, timeout):
        return False
    if row['op'] in {'board', 'mounted_trip'}:
        log = (args.out / f'{row["actor"]}.log').read_text()
        seats = re.findall(r'^scene seat (\w+)$', log, re.M)
        return bool(seats and seats[-1] == row['args']['uuid'])
    return True


def receiver_transitions(out, offsets):
    return {name: (out / f'{name}.log').read_text().splitlines().count('scene transition') for name in offsets}


def replay(args, tape, ledger, server, offsets):
    ids = net_capture.load_names()['play', 'serverbound']
    index = 0
    initial = server.game_time()
    before_transitions = receiver_transitions(args.out, offsets)
    trace = []
    for row in tape.rows:
        label, tick, barrier = row['label'], row['tick'], row['barrier']
        deadline = time.monotonic() + barrier['wall']

        def remaining():
            duration = deadline - time.monotonic()
            check(duration > 0, f'{label}: watchdog at invocation {index}')
            return duration

        advance(server, tick - index - 1, remaining())
        index = tick - 1
        if barrier['condition']:
            check(not terminal_witness(args, server, row, 'before-' + label, remaining()),
                  f'{label}: {barrier["name"]} was already true before the operation')
        ledger.issue(row)
        if row['op'] in WIRE:
            fence = tick + offsets[row['actor']]
            emitted = socket_receipts(args.out / f'{row["actor"]}.log')[(fence, ids.index(WIRE[row['op']]))]
            check(emitted == 1, f'{label}: expected one socket input at fence {fence}, saw {emitted}')
        cmd = command(row)
        if args.control == 'skip-transfer' and row['op'] == 'hopper':
            cmd = None
        if cmd:
            replies = server.run([cmd], timeout=remaining())
            success = {'switch': 'Teleported ', 'death': 'Killed ', 'retire_cart': 'Killed ', 'hopper': 'Changed the block at ',
                       'mounted_trip': 'Changed the block at ', 'freeze': 'The game is frozen', 'thaw': 'The game is running normally'}[row['op']]
            matches = [reply for reply in replies if success in reply]
            check(len(matches) <= 1, f'{label}: duplicate command result')
            if not matches:
                ledger.record(label, 'refused', 'missing positive command response')
                continue
            ledger.record(label, 'admitted', tick)
        advance(server, 1, remaining())
        index = tick
        while barrier['condition'] and not terminal_witness(args, server, row, label, remaining()):
            check(index < barrier['by'], f'{label}: missing {barrier["name"]} at invocation {index}')
            advance(server, 1, remaining())
            index += 1
        if row['op'] in WIRE:
            ledger.record(label, 'admitted', tick)
        if row['op'] == 'hopper':
            check(cmd is not None, f'{label}: transfer observed without its trigger')
        ledger.record(label, 'completed', index)
        trace.append({'label': label, 'condition': barrier['name'], 'index': index})
    advance(server, tape.header['final'] - index - 1, 120)
    server.run(['say ROUTETAPE-CLOSING'], timeout=15)
    advance(server, 1, 15)
    final = server.game_time()
    check(final - initial == tape.header['ticks'], f'wrong simulation delta: {final - initial}')
    ledger.finish()
    transitions = {name: count - before_transitions[name]
                   for name, count in receiver_transitions(args.out, offsets).items()
                   if count != before_transitions[name]}
    check(transitions == tape.header['receiver_transitions'],
          f'wrong receiver transitions: expected {tape.header["receiver_transitions"]}, got {transitions}')
    return initial, final, transitions, trace


def run(args, tape):
    h = tape.header
    manifest = json.loads((args.template / 'template.json').read_text())
    world = args.template / 'seed' / 'world'
    check(manifest == template_manifest(args, h, world), 'template identity mismatch')
    args.out.mkdir(exist_ok=False, parents=True)
    port = free_port()
    prepare(args.out / 'server', port, h, world)
    proof = args.mode == 'proof'
    env = environment(args.out / 'home', args.out / 'digest.txt' if proof else None)
    server = scene.Server(args.binary, args.resources, args.out / 'server', env, freeze=True)
    proxy, processes = None, []
    ledger = Ledger(h['expected'])
    result = {'template': manifest, 'control': args.control, 'admission': 'positive command reply or end-to-end socket effect', 'tape_sha256': hashlib.sha256(args.tape.read_bytes()).hexdigest(),
              'mode': args.mode, 'status': 'invalid', 'final_invocation': h['final']}
    try:
        with args.binary.open('rb') as binary:
            result['server_sha256'] = hashlib.file_digest(binary, 'sha256').hexdigest()
        result['scene'] = h['scene']
        server.wait_for('Scene tick gate ready', timeout=60)
        bot_port = free_port() if proof else port
        if proof:
            proxy = net_capture.start_background(bot_port, f'127.0.0.1:{port}', args.out / 'packets.jsonl', full=True)
            result['ordered_packet_comparison'] = 'pending #7642'
        args.view_distance = h['settings']['view_distance']
        warm(server, h)
        entities = initial_entities(h)
        warmup = h['settings']['warmup']
        offsets = {p['name']: 3 * (len(h['players']) - i - 1) + warmup + bool(entities)
                   for i, p in enumerate(h['players'])}
        for i, player in enumerate(h['players']):
            join(server, player, args, tape.rows, bot_port, env, offsets[player['name']],
                 scene.SYNC[1] + 100 * i, processes)
        warm(server, h)
        advance(server, warmup, 120)
        if 'the_end' in h['warm']:
            server.run(['execute in minecraft:the_end run kill @e[type=end_crystal,distance=0..]'])
        sync_seeds(server, scene.SYNC[1] * 2)
        if entities:
            replies = server.run(entities)
            check(sum('Summoned new ' in line for line in replies) == len(entities),
                  'fixture entities were not all instantiated at the held setup boundary')
            advance(server, 1, 120)
        if h['players']:
            server.run([f'scene-expect {name}0 {offset + 1}' for name, offset in offsets.items()], timeout=120)
        if not h['players'] and h['settings']['pause_seconds'] == 1:
            advance(server, 20, 120)
            server.wait_for('seconds, pausing', timeout=10)
        server.run(['tick unfreeze'])
        server.run(['say ROUTETAPE-OPENING'], timeout=15)
        started = time.monotonic()
        initial, final, transitions, trace = replay(args, tape, ledger, server, offsets)
        if proof:
            server.run(['save-all flush'], timeout=120)
        result['receiver_transitions'] = transitions
        result['game_time'] = [initial, final]
        if proof:
            result['packet_boundaries'] = captured_boundaries(args.out / 'packets.jsonl', len(h['players']))
            (args.out / 'route-transcript.jsonl').write_text(''.join(json.dumps(row) + '\n' for row in trace))
        else:
            result['fenced_seconds'] = time.monotonic() - started
            result['timing_limit'] = 'stepped gate with forced fences and console latency; release-default timing pending'
            result['tick_query'] = server.run(['tick query'], timeout=15)
        result['status'] = 'valid'
    except (ValueError, OSError, SystemExit) as error:
        result['error'] = str(error)
        raise
    finally:
        try:
            server.stop()
            server.process.wait(timeout=10)
        finally:
            for process in processes:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            if proxy:
                proxy.set()
            if proof and server.process.returncode == 0:
                result['saved_files'] = saved_files(args.out / 'server' / 'world')
                original = terrain_keys(saved_files(world))
                added = sorted(terrain_keys(result['saved_files']) - original)
                result['terrain_records'] = {'template': len(original), 'new': added}
                if added and result['status'] == 'valid':
                    result.update(status='invalid', error=f'{len(added)} terrain records were absent from the template')
            result['counts'] = ledger.summary()
            result['operations'] = ledger.operations
            failed_shutdown = result['status'] == 'valid' and server.process.returncode != 0
            if failed_shutdown:
                result.update(status='invalid', error=f'server exit {server.process.returncode}')
            report(args.out, result)
            if failed_shutdown or (proof and result.get('terrain_records', {}).get('new') and 'game_time' in result):
                raise ValueError(result['error'])


def variant(tape, control):
    header, rows = deepcopy(tape.header), deepcopy(tape.rows)
    if control == 'zero':
        rows = []
    elif control == 'suppress':
        check(rows, 'no operation to suppress')
        rows = rows[1:]
    elif control == 'repeat-input':
        check(any(row['op'] in WIRE for row in rows), 'no socket input to repeat')
    elif control == 'skip-transfer':
        check(any(row['op'] == 'hopper' for row in rows), 'no hopper transfer to skip')
    elif control in {'empty', 'paused'}:
        header['players'] = []
        header['expected'] = {}
        header['receiver_transitions'] = {}
        rows = []
        if control == 'paused':
            header['settings']['pause_seconds'] = 1
            header['ticks'] = 0
    elif control == 'frozen':
        header['final'] += 5
        header['ticks'] += 1
        for row in rows:
            row['tick'] += 5
            row['barrier']['by'] += 5
        for label, tick in [('freeze', 1), ('thaw', 5)]:
            header['expected'][label] = dict(issued=1, admitted=1, completed=1, refused=0)
            rows.insert(tick != 1, dict(tick=tick, ordinal=1, label=label, actor='console', occurrence=0,
                                      op=label, args={}, barrier=dict(name=label, by=tick, wall=15, condition=None)))
        check(not any(row['tick'] <= 5 and row['op'] in WIRE for row in rows),
              'frozen variant needs one gap between thaw and first socket action')
    return Tape(header, rows)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tape', type=Path)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--resources', required=True, type=Path)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--template', type=Path)
    parser.add_argument('--bots', type=Path)
    parser.add_argument('--mode', choices=sorted(MODES), default='proof')
    parser.add_argument('--generate', action='store_true')
    parser.add_argument('--control', choices=('zero', 'suppress', 'repeat-input', 'skip-transfer',
                                              'empty', 'frozen', 'paused'))
    args = parser.parse_args(argv)
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.resolve())
    try:
        tape = read_tape(args.tape)
        if args.generate:
            generate(args, tape)
        else:
            check(args.template is not None and args.bots is not None, 'replay needs --template and --bots')
            run(args, variant(tape, args.control))
    except (ValueError, OSError) as error:
        parser.exit(1, f'{error}\n')


ADVANCEMENT_TIME = re.compile(r'\d{4}-\d\d-\d\d \d\d:\d\d:\d\d [+-]\d{4}')


def level_content(body):
    value = world_compare.parse_nbt(body).get('Data', {}).get('LastPlayed')
    if type(value) is int:
        field = b'\x04\x00\x0aLastPlayed' + struct.pack('>q', value)
        if body.count(field) == 1:
            return body.replace(field, b'\x04\x00\x0aLastPlayed' + bytes(8))
    return body


def advancement_content(body):
    data = json.loads(body)
    times = Counter(value for entry in data.values() if isinstance(entry, dict)
                    for value in entry.get('criteria', {}).values()
                    if isinstance(value, str) and ADVANCEMENT_TIME.fullmatch(value))
    for value, count in times.items():
        token = json.dumps(value).encode()
        if body.count(token) != count:
            return None
        body = body.replace(token, b'"<criterion wall clock>"')
    return body


def terrain_keys(index):
    return {(path, chunk) for path, entry in index.items()
            if Path(path).parent.name == 'region' for chunk in entry.get('records', {})}


def saved_files(world):
    index = {}
    for path in sorted(world.rglob('*')):
        if not path.is_file() or path.name in {'session.lock', 'session.lock_old'}:
            continue
        name = path.relative_to(world).as_posix()
        with path.open('rb') as source:
            entry = {'bytes': hashlib.file_digest(source, 'sha256').hexdigest()}
        if path.suffix == '.mca':
            entry['records'] = {f'{x},{z}': hashlib.sha256(body).hexdigest()
                                for (x, z), body in world_compare.region_records(path)}
        elif path.suffix in {'.dat', '.dat_old'}:
            body = path.read_bytes()
            if body.startswith(b'\x1f\x8b'):
                body = gzip.decompress(body)
                entry['named_nbt'] = hashlib.sha256(body).hexdigest()
                if name in {'level.dat', 'level.dat_old'}:
                    entry['without_clock'] = hashlib.sha256(level_content(body)).hexdigest()
        elif path.parent.name == 'advancements' and path.suffix == '.json':
            body = advancement_content(path.read_bytes())
            if body is not None:
                entry['without_clock'] = hashlib.sha256(body).hexdigest()
        index[name] = entry
    return index


def saved_differences(left, right):
    differences = {}
    for path in sorted(left.keys() | right.keys()):
        a, b = left.get(path), right.get(path)
        if a == b:
            continue
        if a is None or b is None:
            differences[path] = {'change': 'only_right' if a is None else 'only_left'}
        elif 'records' in a and 'records' in b:
            records = a['records'], b['records']
            chunks = {key: ('only_right' if key not in records[0] else
                            'only_left' if key not in records[1] else 'payload')
                      for key in sorted(records[0].keys() | records[1].keys())
                      if records[0].get(key) != records[1].get(key)}
            differences[path] = {'change': 'region_payload' if chunks else 'region_framing', 'records': chunks}
        elif 'named_nbt' in a and a['named_nbt'] == b.get('named_nbt'):
            differences[path] = {'change': 'gzip_framing'}
        elif 'without_clock' in a and a['without_clock'] == b.get('without_clock'):
            differences[path] = {'change': 'wall_clock_metadata',
                                 'field': 'Data.LastPlayed' if path.startswith('level.dat') else 'criteria timestamps'}
        else:
            differences[path] = {'change': 'file_bytes'}
    return differences


def digest_samples(path, initial, final):
    samples = {}
    with path.open() as source:
        for row in source:
            if not row.startswith('tick='):
                continue
            values = dict(field.split('=', 1) for field in row.split() if '=' in field)
            tick = int(values.pop('tick'))
            dim = values.pop('dim')
            if values.pop('run') == '1' and initial <= tick <= final:
                check((tick, dim) not in samples, f'duplicate running digest sample at {(tick, dim)}')
                samples[tick, dim] = values
    return samples


def compare_runs(left, right):
    runs = [json.loads((path / 'result.json').read_text()) for path in (left, right)]
    first, second = runs
    check(all(run['status'] == 'valid' and run['mode'] == 'proof' for run in runs), 'compare needs two valid proof runs')
    for field in ('tape_sha256', 'template', 'control', 'game_time'):
        check(first[field] == second[field], f'input mismatch: {field}')
    a, b = (digest_samples(path / 'digest.txt', *run['game_time']) for path, run in zip((left, right), runs))
    check(a and b, 'comparison window has no running digest samples')
    a_fields, b_fields = digest_fields(a), digest_fields(b)
    groups = {field: a_fields.get(field) == b_fields.get(field) for field in sorted(a_fields.keys() | b_fields.keys())}
    first_differences = {}
    for field, equal in groups.items():
        if equal:
            continue
        av, bv = a_fields.get(field, {}), b_fields.get(field, {})
        for tick, dim in sorted(av.keys() | bv.keys()):
            left_value, right_value = av.get((tick, dim)), bv.get((tick, dim))
            if left_value != right_value:
                first_differences[field] = dict(tick=tick, level=dim, left=left_value, right=right_value)
                break
    order = next((dict(left=x, right=y) for x, y in zip(a, b) if x != y), None)
    last_a = dict(a.keys())
    last_b = dict(b.keys())
    findings = parent_findings(first, last_a != last_b)
    return {
        'first_digest_differences': first_differences,
        'first_level_visit_difference': order,
        'equal_ledger': all(first[key] == second[key] for key in ('operations', 'counts', 'receiver_transitions')),
        'equal_level_visit_order': list(a) == list(b),
        'missing_samples': {'left': len(b.keys() - a.keys()), 'right': len(a.keys() - b.keys())},
        'equal_digest_groups': [key for key, equal in groups.items() if equal],
        'different_digest_groups': [key for key, equal in groups.items() if not equal],
        'parent_findings': findings,
        'saved_differences': saved_differences(first['saved_files'], second['saved_files']),
    }


SERVER_DIGEST_FIELDS = {'server_entity_state', 'server_portal_travel', 'server_player_transit',
                        'server_thrown_potions', 'server_thrown_eyes'}


def digest_fields(samples):
    fields = {}
    for (tick, level), values in samples.items():
        for name, value in values.items():
            if name not in SERVER_DIGEST_FIELDS:
                fields.setdefault(name, {})[tick, level] = value
            elif value != '-':
                series = fields.setdefault(name, {})
                check((tick, 'server') not in series, f'duplicate server digest {name} at {tick}')
                series[tick, 'server'] = value
    return fields


def parent_findings(run, different_last_level=False):
    if run['scene'] == 'mixed-levels' and run['server_sha256'] == (
        '18fa9bec8cb3e50a8ae74129a2955623cab69e81a0ef0693cacb70347dd017a5'
    ):
        findings = {'level_visit_order': {
            'status': 'not repeatable on the parent, excluded from equivalence',
            'cause': 'WorldgenOverrides.level_stems iterates a randomly seeded HashMap (overrides.rs:250,575); '
                     'level_shapes forwards that order (world_loading.rs:541–563) to server tick phases (levels.rs:1723–1728).',
        }}
        if different_last_level:
            findings['server_portal_travel'] = {
                'status': 'not repeatable on the parent, excluded from equivalence',
                'cause': 'state_digest_memory.rs:169–177 emits travel only on the last level; '
                         'travel hashes that level’s End gateway state at :299–317 together with server-wide travel.',
            }
        return findings
    return {}
