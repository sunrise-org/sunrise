#!/usr/bin/env python3
"""A mob keeps a departed player as its target until its own goals let go: the target timeline against vanilla 26.3.

Vanilla 26.3's dedicated server and Sunrise's (`sunrise-client --dedicated --nogui`, built with `state-digest`) each
serve a copy of one flat world vanilla generated first. LocatorBarClient joins Steve and Alex over real connections
(vanilla's own protocol code). With ticks frozen, eight zombies stand on a platform, unable to move, Steve 6 to 10
blocks from them and Alex further away but in range. The randoms are pinned on both servers right before the zombies
are summoned (`seed-sync` on vanilla's console through tools/seed_agent.py's agent, `digest-sync` on Sunrise's): each
zombie draws the same numbers and has the same entity id on both, so `NearestAttackableTargetGoal`'s interval roll and
`Mob.serverAiStep`'s `(tickCount + id) % 2` cadence line up. Ticks are then stepped one at a time. The zombies pick
Steve up; then Steve leaves, in a case of its own each:

- disconnect: his client closes its connection (`PlayerList.remove` on the server's own path);
- transfer_near: the console sends him to the Nether 6 blocks (by coordinates) from the zombies
  (`ServerPlayer.teleport` across levels): the goals keep him, out of sight, until they forget him;
- transfer_far: the same, 200 blocks away, beyond the follow range;
- respawn: the console kills him and his client asks to respawn at once, before the next tick: the new body
  (`PlayerList.respawn`) has his entity id, but the zombies hold the old one, removed;
- death: the same, with his client asking to respawn only after DEAD_TICKS ticks dead;
- creative: the console puts him in creative mode where he stands (`TargetGoal.canContinueToUse` refuses him, and
  the pass that lets him go can pick Alex up).

The respawns land on the platform where he stood (the world's spawn is set there), in the zombies' range. Four more
cases change the mobs or how they came to target Steve, each with a departure above:

- moving: transfer_near with one zombie that walks, alone so that no other body pushes it. It walks towards Steve,
  30 blocks off, and on along the path it had once he left: the melee goal keeps him without seeing him and makes
  no new path to him (`ZombieAttackGoal` does not follow an unseen target), until the target goal lets him go and it
  stops. Alex stands beyond its follow range. Its position is compared too, every tick;
- alerted_disconnect, alerted_transfer: Steve stands 40 blocks away, beyond the zombies' follow range (35, and at
  most 5 % more from `Zombie.finalizeSpawn`'s bonus), and Alex further.
  Steve hurts the last zombie summoned, the last of them to tick (`damage ... by Steve`); its `HurtByTargetGoal`
  alerts the others, which have all ticked already that tick (`alertOther` sets their target without starting a goal
  on them), and lets go itself, Steve being out of its range. As Steve leaves, Alex is brought within range: the
  alerted zombies' own `NearestAttackableTargetGoal` finds him;
- piglin_transfer: transfer_near with one piglin (a brain: `StopAttackingIfTargetInvalid` erases a target in another
  level at its first tick, and its sensors scan its own level only, each on its own wait);
- leashed_transfer: transfer_near with four wolves on Alex's leads, which Steve, standing beyond Alex, hurts: they
  hold him by `HurtByTargetGoal`, unseen, until its 300 ticks of memory run out, while Alex, whom their tick reads
  for the leads, stands in sight. Alex is in creative mode, so no wolf can take him once it lets Steve go.

After every stepped tick the console asks each mob who it targets: `execute as <mob> on target run
data get entity @s UUID`, the UUID matched to Steve's or Alex's, with no selector on the target
itself. A mob that is not there, or a target that is neither player, fails the read. As in vanilla,
`on target` names no removed entity: a disconnected player reads as no target, and so does a dead
or replaced body. Each mob's whole timeline, from its summon to the end of the case, must be the
same on both servers, tick for tick. Vanilla's run must also show what the case is for
(`proof_problems`).

    python3 tools/test_departed_target_parity.py [--binary PATH] [--case NAME]
"""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import lab, seed_agent, test_locator_bar_parity as net, test_rust_parity as base
from tools.test_dedicated_server_parity import Server

NAME = 'departed-target-parity'
PROPERTIES = dict(net.PROPERTIES, **{'gamemode': 'survival', 'difficulty': 'easy', 'spawn-monsters': 'false',
                                      'max-players': '4'})
PLAYERS = ['Steve', 'Alex']
# The platform's top; players and mobs stand on it, and on the same height in the Nether.
Y = 11
ZOMBIES = tuple((-7 + 2 * k, k) for k in range(8))  # (x, index); z 0.5, on the platform
WOLVES = tuple((-3 + 2 * k, k) for k in range(4))
STEVE = (0.5, 6.5)
ALEX = (0.5, 14.5)
NETHER_SPOTS = {'transfer_near': (0.5, 6.5), 'transfer_far': (0.5, 206.5)}
DEPARTURES = ('disconnect', 'transfer_near', 'transfer_far', 'respawn', 'death', 'creative')
DEATHS = ('respawn', 'death')
STILL = '{id:"minecraft:movement_speed",base:0.0d}'


class Spec(NamedTuple):
    """A case: how Steve leaves, and the mobs he leaves."""
    departure: str
    mob: str = 'zombie'
    spots: tuple = ZOMBIES
    steve: tuple = STEVE
    alex: tuple = ALEX
    # Where Alex is brought as Steve leaves, if anywhere.
    arrive: tuple = None
    attributes: tuple = (STILL,)
    # Alex's game mode, if not the server's.
    alex_mode: str = None
    # Steve hurts the last mob ('last') or every one ('all') before tick HURT_TICK + 1.
    hurt: str = None
    extra: str = ''  # more of the summon's NBT
    leash: bool = False
    positions: bool = False
    after: int = 120  # ticks stepped after Steve leaves


CASES = {
    **{departure: Spec(departure) for departure in DEPARTURES},
    'moving': Spec('transfer_near', spots=((0, 0),), steve=(0.5, 30.5), alex=(0.5, -40.5), attributes=(),
                   positions=True),
    'alerted_disconnect': Spec('disconnect', steve=(0.5, 40.5), alex=(0.5, 48.5), arrive=(0.5, 8.5), hurt='last'),
    'alerted_transfer': Spec('transfer_near', steve=(0.5, 40.5), alex=(0.5, 48.5), arrive=(0.5, 8.5), hurt='last'),
    'piglin_transfer': Spec('transfer_near', mob='piglin', spots=ZOMBIES[:1], extra=',IsImmuneToZombification:1b'),
    # A lead keeps the wolf's home at the holder (radius 5) and target goals stay inside it: Steve 4 beyond Alex.
    'leashed_transfer': Spec('transfer_near', mob='wolf', spots=WOLVES, steve=(0.5, -7.5), alex=(0.5, -3.5),
                             hurt='all', leash=True, alex_mode='creative', after=340),
}
# The randoms both servers pin before the mobs (docs/parity-workflow.md "Randoms that repeat"): per case.
PINS = {'disconnect': (41270, 4127000, 4127), 'transfer_near': (41271, 4127100, 4128),
        'transfer_far': (41273, 4127300, 4130), 'respawn': (41274, 4127400, 4131), 'death': (41275, 4127500, 4132),
        'moving': (41276, 4127600, 4133), 'alerted_disconnect': (41277, 4127700, 4134),
        'alerted_transfer': (41278, 4127800, 4135), 'piglin_transfer': (41279, 4127900, 4136),
        'leashed_transfer': (41280, 4128000, 4137), 'creative': (41281, 4128100, 4138)}
ACQUIRE_TICKS = 100  # stepped before Steve leaves
HURT_TICK = 40  # Steve hurts the mobs after this many
DEAD_TICKS = 4  # stepped with Steve dead in the death case: two full passes
READ = re.compile(r'DTREAD(\d+)X')
GONE = re.compile(r'DTGONE(\d+)X')
POS = re.compile(r'entity data: \[(-?[\d.E-]+)d, (-?[\d.E-]+)d, (-?[\d.E-]+)d\]')


class Console:
    """The server's console: a batch of commands, then the lines up to a `say` marker after them."""

    def __init__(self, server):
        self.server, self.n = server, 0
        # Each player's UUID as `data get entity` prints it, to its name (see `targets`).
        self.players = {}

    def __call__(self, *commands, timeout=60):
        self.n += 1
        mark = f'DEPARTMARK{self.n}X'
        start = len(self.server.lines)
        for command in commands:
            self.server.console(command)
        self.server.console('say ' + mark)
        end = time.time() + timeout
        while time.time() < end:
            lines = self.server.lines[start:]
            for i, line in enumerate(lines):
                if mark in line:
                    return lines[:i]
            if self.server.process.poll() is not None:
                raise AssertionError(f'{self.server.log_path.name}: the server exited')
            time.sleep(0.02)
        raise AssertionError(f'{self.server.log_path.name}: no reply to {commands[:1]} in {timeout} s')

    def gametime(self):
        for line in self('time query gametime'):
            found = re.search(r'time is (\d+)', line)
            if found:
                return int(found.group(1))
        raise AssertionError(f'{self.server.log_path.name}: cannot read the game time')

    def step(self):
        before = self.gametime()
        self('tick step 1')
        end = time.time() + 60
        while time.time() < end:
            now = self.gametime()
            if now == before + 1:
                return
            if now > before + 1:
                raise AssertionError(f'{self.server.log_path.name}: one tick step ran {now - before} ticks')
            time.sleep(0.02)
        raise AssertionError(f'{self.server.log_path.name}: tick step 1 did not finish')

    def targets(self, spec, relation='target'):
        """Each mob's target now (or its lead holder, relation 'leasher'), by UUID: '-' or a name.
        Fails if a mob is not there or its target is neither player."""
        name = self.server.log_path.name
        commands = []
        for _, k in spec.spots:
            mob = f'@e[tag=z{k},limit=1]'
            commands += [f'say DTREAD{k}X', f'execute unless entity {mob} run say DTGONE{k}X',
                         f'execute as {mob} on {relation} run data get entity @s UUID']
        found, k = {}, None
        for line in self(*commands):
            if gone := GONE.search(line):
                raise AssertionError(f'{name}: mob {gone.group(1)} is not there')
            if read := READ.search(line):
                k = int(read.group(1))
                found[k] = '-'
            elif 'entity data:' in line and k is not None:
                uuid = line.split('entity data:', 1)[1].strip()
                if uuid not in self.players or found[k] != '-':
                    raise AssertionError(f'{name}: mob {k} names an unknown {relation}: {line}')
                found[k] = self.players[uuid]
        if sorted(found) != [k for _, k in spec.spots]:
            raise AssertionError(f'{self.server.log_path.name}: no {relation} read for mobs '
                                 f'{sorted(set(k for _, k in spec.spots) - set(found))}')
        return [found[k] for _, k in spec.spots]

    def positions(self, spec):
        """Each mob's position now, as the console prints it."""
        lines = self(*(f'data get entity @e[tag=z{k},limit=1] Pos' for _, k in spec.spots))
        found = [line.split('entity data: ', 1)[1].strip() for line in lines if POS.search(line)]
        if len(found) != len(spec.spots):
            raise AssertionError(f'{self.server.log_path.name}: {len(found)} positions read: {lines[-3:]}')
        return found


def overworld(command):
    # Sunrise keeps the level an `execute in` named for the next plain command: name the level every time.
    return 'execute in minecraft:overworld run ' + command


def nether(command):
    return 'execute in minecraft:the_nether run ' + command


def block(spot):
    return int(spot[0] // 1), int(spot[1] // 1)


def scene(console, spec):
    """The platform and the Nether's landing spots, with the players on their spots."""
    spots = [spec.steve, spec.alex, *([spec.arrive] if spec.arrive else [])]
    low = min([-3] + [block(s)[1] - 1 for s in spots])
    high = max([18] + [block(s)[1] + 1 for s in spots])
    lines = console(
        'gamerule spawn_mobs false', 'gamerule advance_time false', 'gamerule advance_weather false',
        'gamerule random_tick_speed 0', 'time set 18000', 'weather clear',
        overworld(f'forceload add -32 {min(-16, low)} 31 {max(31, high)}'), nether('forceload add -32 -16 31 223'),
        overworld(f'fill -10 {Y - 1} {low} 10 {Y - 1} {high} minecraft:stone'),
        overworld(f'fill -10 {Y} {low} 10 {Y + 4} {high} minecraft:air'),
    )
    for x, z in NETHER_SPOTS.values():
        bx, bz = int(x // 1), int(z // 1)
        console(nether(f'fill {bx - 2} {Y} {bz - 2} {bx + 2} {Y + 3} {bz + 2} minecraft:air'),
                nether(f'fill {bx - 2} {Y - 1} {bz - 2} {bx + 2} {Y - 1} {bz + 2} minecraft:emerald_block'))
    for player in PLAYERS:
        console(f'effect give {player} minecraft:resistance infinite 4 true',
                f'effect give {player} minecraft:saturation infinite 0 true')
    if spec.alex_mode and not any('game mode' in l.lower() for l in console(f'gamemode {spec.alex_mode} Alex')):
        raise AssertionError(f'Alex was not put in {spec.alex_mode} mode')
    console(overworld(f'tp Steve {spec.steve[0]} {Y} {spec.steve[1]} 180 0'),
            overworld(f'tp Alex {spec.alex[0]} {Y} {spec.alex[1]} 180 0'))
    return lines


def pin(console, label, case):
    """Pins the randoms and the entity counter; fails unless the server says the pin took."""
    u, e, s = PINS[case]
    command = 'seed-sync' if label == 'vanilla' else 'digest-sync'
    lines = console(f'{command} {u} {e} {s}')
    if not any(f'{command} done' in l for l in lines) or any(f'{command} failed' in l or f'{command}:' in l
                                                             for l in lines):
        raise AssertionError(f'{label}: the random pin did not take: {lines[-5:]}')


def uuid_of(console, entity):
    found = [l for l in console(f'data get entity {entity} UUID') if 'entity data' in l]
    if not found:
        raise AssertionError(f'no UUID read for {entity}')
    return found[0].split('entity data:', 1)[1].strip()


def summon(console, spec, holder):
    """The mobs, in one console batch right after the pin. An entity summoned with data skips finalizeSpawn, so
    none draws from the level's random; with no movement speed none walks."""
    attributes = f',attributes:[{",".join(spec.attributes)}]' if spec.attributes else ''
    leash = f',leash:{{UUID:{holder}}}' if holder else ''
    console(*(overworld(f'summon minecraft:{spec.mob} {x + 0.5} {Y} 0.5 {{Tags:["z","z{k}"],Rotation:[0f,0f],'
                        f'PersistenceRequired:1b{attributes}{leash}{spec.extra}}}')
              for x, k in spec.spots))
    return [uuid_of(console, f'@e[tag=z{k},limit=1]') for _, k in spec.spots]


def respawn(label, console, client):
    """Steve's client asks to respawn (the death screen's button); returns once his new body is alive."""
    client.tell('respawn Steve')
    end = time.time() + 60
    while time.time() < end:
        if any('entity data: 20.0f' in l for l in console('data get entity Steve Health')):
            return
        time.sleep(0.1)
    raise AssertionError(f'{label}: Steve did not respawn')


def hurt(label, console, spec):
    victims = spec.spots[-1:] if spec.hurt == 'last' else spec.spots
    lines = console(*(f'damage @e[tag=z{k},limit=1] 1 minecraft:player_attack by Steve' for _, k in victims))
    if sum('Applied 1' in l for l in lines) != len(victims):
        raise AssertionError(f'{label}: Steve did not hurt the mobs: {lines[-3:]}')


def depart(label, server, console, client, spec):
    if spec.arrive:
        x, z = spec.arrive
        console(overworld(f'tp Alex {x} {Y} {z} 180 0'))
    case = spec.departure
    if case in DEATHS:
        lines = console('kill Steve')
        if not any('Killed Steve' in l for l in lines):
            raise AssertionError(f'{label}: Steve was not killed: {lines[-3:]}')
        if case == 'respawn':
            respawn(label, console, client)
    elif case == 'creative':
        lines = console('gamemode creative Steve')
        if not any('game mode' in l.lower() for l in lines):
            raise AssertionError(f'{label}: Steve was not put in creative mode: {lines[-3:]}')
    elif case == 'disconnect':
        start = len(server.lines)
        client.tell('quit Steve')
        server.wait_for(r'Steve left the game', timeout=60, after=start)
    else:
        x, z = NETHER_SPOTS[case]
        lines = console(f'execute in minecraft:the_nether run tp Steve {x} {Y} {z} 180 0')
        if not any('Teleported Steve' in l for l in lines):
            raise AssertionError(f'{label}: Steve was not sent to the Nether: {lines[-3:]}')


def run_case(label, server_command, client_command, build, world, case, env=None):
    spec = CASES[case]
    directory = build / f'{label}-{case}'
    port = net.server_dir(directory, world)
    (directory / 'server.properties').write_text(
        ''.join(f'{k}={v}\n' for k, v in dict(PROPERTIES, **{'server-port': str(port)}).items()), encoding='iso-8859-1')
    server = Server(server_command, directory, f'{label}-{case}', env=env)
    timeline = []

    def read(when):
        timeline.append((when, console.targets(spec)))
        if spec.positions:
            timeline.append((f'{when} pos', console.positions(spec)))

    try:
        server.wait_for(r'Done \(')
        with (build / f'{label}-{case}-client.log').open('w') as log:
            client = net.Client(client_command, port, build / f'{label}-{case}.txt', log)
            try:
                for player in PLAYERS:
                    client.tell(f'join {player}')
                    server.wait_for(rf'{player} joined the game', timeout=120)
                console = Console(server)
                console('tick freeze')
                scene(console, spec)
                console.players = {uuid_of(console, player): player for player in PLAYERS}
                if spec.departure in DEATHS:
                    console(overworld(f'setworldspawn {int(STEVE[0] // 1)} {Y} {int(STEVE[1] // 1)}'))
                holder = uuid_of(console, 'Alex') if spec.leash else None
                pin(console, label, case)
                uuids = summon(console, spec, holder)
                read('summoned')
                for tick in range(1, ACQUIRE_TICKS + spec.after + 1):
                    if spec.hurt and tick == HURT_TICK + 1:
                        hurt(label, console, spec)
                        read('hurt')
                    if tick == ACQUIRE_TICKS + 1:
                        if spec.leash:
                            timeline.append(('leashers', console.targets(spec, 'leasher')))
                        depart(label, server, console, client, spec)
                        read('departed')
                    if spec.departure == 'death' and tick == ACQUIRE_TICKS + DEAD_TICKS + 1:
                        respawn(label, console, client)
                        read('respawned')
                    console.step()
                    read(tick)
                client.end()
            finally:
                client.kill()
    finally:
        server.stop()
    return uuids, timeline


def proof_problems(case, timeline):
    """Why vanilla's run does not show what the case is for, or []. A full selector pass comes every other tick
    (`Mob.serverAiStep`), so the first one after Steve leaves is within two ticks of it. `on target` skips a removed
    entity (`ExecuteCommand.expandOneToOneEntityRelation`), nor `Mob.getTarget` an invalid one
    (`Mob.asValidTarget`): after a disconnect or in creative mode every zombie reads '-' at once, and
    a zombie on Alex by the second tick picked him up in the pass that let Steve go. A player in another level is
    not removed, so after a transfer that pass shows as Steve, then Alex, with no '-' between. A dead player is no
    valid target (`Mob.asValidTarget`), nor is the body a respawn replaced: after a death every zombie reads '-' at
    once, and one must later read Steve, his new body, for the respawn to be covered. The other cases' proofs are
    in their branches."""
    spec = CASES[case]
    reads = dict(timeline)
    count = len(spec.spots)
    problems = []
    after = [targets for when, targets in timeline
             if when in ('departed', 'respawned') or (isinstance(when, int) and when > ACQUIRE_TICKS)]
    held = range(count - 1) if spec.hurt == 'last' else range(count)
    if any(reads[ACQUIRE_TICKS][k] != 'Steve' for k in held):
        problems.append(f'not every mob targets Steve before he leaves: {reads[ACQUIRE_TICKS]}')
    if spec.hurt == 'last':
        # The alerted hold Steve by `alertOther` alone; the hurt one let go, and one must take Alex.
        if reads[ACQUIRE_TICKS][count - 1] != '-':
            problems.append(f'the mob Steve hurt still targets him: {reads[ACQUIRE_TICKS]}')
        if not any(targets[k] == 'Alex' for targets in after for k in held):
            problems.append('no alerted mob picks Alex up')
        return problems
    if spec.mob == 'piglin':
        if 'Steve' in reads[ACQUIRE_TICKS + 1]:
            problems.append(f'a piglin keeps Steve past its first brain tick: {reads[ACQUIRE_TICKS + 1]}')
        if not any('Alex' in targets for targets in after):
            problems.append('no piglin takes Alex')
        return problems
    if spec.leash:
        if reads['leashers'] != ['Alex'] * count:
            problems.append(f'not every wolf is on Alex\'s lead: {reads["leashers"]}')
        if after[0] != ['Steve'] * count:
            problems.append(f'a wolf let go of Steve as he left: {after[0]}')
        if all(targets == ['Steve'] * count for targets in after):
            problems.append('no wolf forgets Steve: the unseen memory is not covered')
        return problems
    if spec.positions:
        # The zombie walks on while it holds Steve in the Nether, then lets him go.
        seq = [targets[0] for targets in after]
        held_ticks = next((i for i, t in enumerate(seq) if t != 'Steve'), len(seq))
        if held_ticks == len(seq):
            problems.append('the zombie never lets Steve go')
        moved = {positions[0] for when, positions in timeline
                 if isinstance(when, str) and when.endswith(' pos') and when.split()[0].isdigit()
                 and ACQUIRE_TICKS <= int(when.split()[0]) <= ACQUIRE_TICKS + held_ticks - 1}
        if len(moved) < 2:
            problems.append('the zombie stands still while it holds Steve in the Nether')
        return problems
    if spec.departure in DEATHS:
        if after[0] != ['-'] * count:
            problems.append(f'a zombie still names Steve once he died: {after[0]}')
        if not any('Steve' in targets for targets in after[1:]):
            problems.append("no zombie takes Steve's new body")
        return problems
    # A mob keeps Steve unseen past the first full pass (tick ACQUIRE_TICKS + 2) before letting go.
    if case == 'transfer_near' and 'Steve' not in after[3]:
        problems.append(f'no zombie holds Steve past tick {ACQUIRE_TICKS + 2}: {after[3]}')
    picked, let_go = False, False
    for k in range(count):
        seq = [targets[k] for targets in after]
        if spec.departure in ('disconnect', 'creative'):
            if seq[0] != '-':
                problems.append(f'zombie {k} still names Steve after he left: {seq[:3]}')
            picked |= 'Alex' in seq[1:3]
            let_go |= seq[1:3] == ['-', '-']
        else:
            first = next((t for t in seq if t != 'Steve'), None)
            picked |= first == 'Alex'
            let_go |= first == '-'
    if not picked:
        problems.append('no zombie picks Alex up in the pass that lets Steve go')
    if not let_go:
        problems.append('every zombie picks Alex up at once: a pass that lets go without a pickup is not covered')
    return problems


def table(spec, timeline):
    return [f'{when}: ' + ' '.join(f'z{k}={t}' for (_, k), t in zip(spec.spots, values)) for when, values in timeline]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--binary', type=Path, help='an existing state-digest sunrise-client')
    parser.add_argument('--case', action='append', choices=CASES)
    args = parser.parse_args()
    lock, jars, libraries = base.verify_artifacts()
    build = lab.LOCAL / NAME
    shutil.rmtree(build, ignore_errors=True)
    build.mkdir(parents=True)
    java_major = lock['minecraft']['java_major']
    dependencies = os.pathsep.join(map(str, [jars['server'], *libraries]))
    classes = build / 'classes'
    classes.mkdir()
    subprocess.run(['javac', '--release', str(java_major), '-proc:none', '-nowarn', '-sourcepath',
                    lab.ROOT / 'mods/sunrise/src/test/java', '-cp', dependencies, '-d', classes,
                    lab.ROOT / 'mods/sunrise/src/test/java/dev/sunriselab/parity/LocatorBarClient.java'],
                   cwd=lab.ROOT, check=True, capture_output=True)
    agent = seed_agent.java_option(build, java_major, options=('console-sync',))
    vanilla_server = ['java', '-Xmx2g', '-Duser.timezone=UTC', agent, '-cp', dependencies, 'net.minecraft.server.Main',
                      'nogui']
    if args.binary:
        binary = args.binary.resolve(strict=True)
    else:
        subprocess.run(['cargo', 'build', '--locked', '--profile', 'fast', '-p', 'sunrise-game', '--bin',
                        'sunrise-client', *lab.VANILLA_GAME[:-1], f'{lab.VANILLA_FEATURES},sunrise-client/state-digest'],
                       cwd=lab.ROOT, check=True)
        binary = lab.binary(lab.cargo_target() / 'fast', 'sunrise-client').resolve(strict=True)
    sunrise_server = [binary, '--resources', lab.RESOURCES, '--dedicated', '--nogui']
    client = ['java', '-Xmx1g', '-cp', str(classes) + os.pathsep + dependencies, 'dev.sunriselab.parity.LocatorBarClient']
    world = net.generate_world(vanilla_server, build)
    failed = []
    for case in args.case or CASES:
        spec = CASES[case]
        vanilla_uuids, vanilla = run_case('vanilla', vanilla_server, client, build, world, case)
        (build / f'vanilla-{case}.timeline').write_text('\n'.join(table(spec, vanilla)) + '\n')
        problems = proof_problems(case, vanilla)
        if problems:
            failed.append(case)
            print(f'{case}: vanilla run is no proof: ' + '; '.join(problems) + ' (pick other PINS)', flush=True)
            continue
        sunrise_uuids, sunrise = run_case('sunrise', sunrise_server, client, build, world, case,
                                          env=dict(os.environ, **seed_agent.ENV))
        (build / f'sunrise-{case}.timeline').write_text('\n'.join(table(spec, sunrise)) + '\n')
        if sunrise_uuids != vanilla_uuids:
            failed.append(case)
            print(f'{case}: the mobs differ before any tick (the pins did not line up): '
                  f'vanilla {vanilla_uuids}, sunrise {sunrise_uuids}', flush=True)
            continue
        diff = [(v, s) for v, s in zip(table(spec, vanilla), table(spec, sunrise)) if v != s]
        if diff or len(vanilla) != len(sunrise):
            failed.append(case)
            print(f'{case}: the timelines differ from {diff[0][0].split(":")[0] if diff else "the end"}:', flush=True)
            for v, s in diff[:6]:
                print(f'  vanilla {v}\n  sunrise {s}')
        else:
            print(f'{case}: the same timeline on both servers ({len(vanilla)} reads)', flush=True)
    print('departed target: ' + (f'FAILED {failed}' if failed else 'every case matches vanilla') + f' (logs in {build})')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
