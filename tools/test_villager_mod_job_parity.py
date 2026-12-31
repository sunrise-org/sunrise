#!/usr/bin/env python3
"""A mod's villager job on a dedicated server, against Java's.

`shop:clerk` works at a bookshelf (`shop:desk`, two villagers, a range of 2), has a name of its own and an anvil's work
sound. On Java ModJob registers it in front of the vanilla dedicated server; on Sunrise it is the example
`villager_job_probe`, a game with that mod compiled in. Three villagers stand in cells at the corners of
one bookshelf, which only that range reaches: two have the job at a time. The answers of the console and the log's
complaints are compared. Then a player joins, hears a villager with the job work and opens its trading screen: the
sound and the screen's title are compared too.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import lab, test_locator_bar_parity as join_harness  # noqa: E402

PARITY_MANUAL = 'a proof run by hand: cargo build --profile fast -p sunrise-mod-host --example villager_job_probe, then --binary BIN'
NAME = 'villager-mod-job-parity'
PACK = {
    'data/minecraft/tags/point_of_interest_type/acquirable_job_site.json': {'values': ['shop:desk']},
    'data/shop/tags/point_of_interest_type/desks.json': {'values': ['shop:desk']},
    'data/shop/trade_set/clerk.json': {'amount': 1, 'trades': 'shop:paper', 'random_sequence': 'shop:clerk'},
    'data/shop/villager_trade/paper.json': {'wants': {'id': 'minecraft:emerald', 'count': 3},
                                            'gives': {'id': 'minecraft:paper', 'count': 2}, 'max_uses': 12, 'xp': 1},
}
CLERK = '@e[type=villager,nbt={VillagerData:{profession:"shop:clerk"}}]'
COUNT = f'execute if entity {CLERK}'
CELLS = ((1, 1), (-1, 1), (1, -1))
SETUP = ['gamerule spawn_mobs false', 'gamerule advance_time false', 'time set 2000', 'forceload add -8 -8 8 8',
         'fill -4 -60 -4 4 -55 4 minecraft:stone', 'setblock 0 -60 0 minecraft:bookshelf',
         *(f'fill {x} -60 {z} {x} -59 {z} minecraft:air' for x, z in CELLS)]
SUMMON = 'summon villager {} -60 {} {{Silent:1b,PersistenceRequired:1b,Tags:["c{}"]}}'
# They stand in cells of their own and see nobody, so no villager gives its site to another.
SHORT = 'attribute @e[tag=c{},limit=1] minecraft:follow_range base set 0.5'
ASK = [COUNT,  'locate poi shop:desk', 'locate poi #shop:desks', 'locate poi #minecraft:acquirable_job_site',
       'locate poi shop:none', f'data get entity {CLERK[:-1]},limit=1] VillagerData.profession',
       f'data get entity {CLERK[:-1]},limit=1] Brain.memories."minecraft:job_site"',
       f'tag {CLERK[:-1]},limit=1] add seen']
# One more, not silent, and a player on the stone above it.
WORKER = ('summon villager 1.5 -60 1.5 {PersistenceRequired:1b,UUID:[I;1,2,3,4],Xp:1,VillagerData:{type:"minecraft:plains",'
          'profession:"shop:clerk",level:1},Brain:{memories:{"minecraft:job_site":{value:{dimension:"minecraft:overworld",'
          'pos:[I;0,-60,0]}}}}}')
LAST = [COUNT, 'locate poi shop:desk', 'locate poi #shop:desks', 'kill @e[type=villager]']


def wait_answer(server, line, wanted=lambda lines: lines or None, timeout=30):
    """Send a console line and wait until `wanted` accepts what the log says after it."""
    start, end = len(server.lines), time.monotonic() + timeout
    server.console(line)
    while not (found := wanted(server.lines[start:])):
        if time.monotonic() > end:
            raise AssertionError(f'no answer to {line!r}: {server.lines[start:]}')
        time.sleep(0.05)
    return found


def meet(server, client_command, port, build, label):
    """What a player hears of the worker and the title of its trading screen."""
    out = build / f'{label}-client.txt'
    with (build / f'{label}-client.log').open('w') as log:
        client = join_harness.Client(client_command, port, out, log)
        try:
            for line in ('sounds on', 'menus on', 'step meets', 'join Alice'):
                client.tell(line)
            server.wait_for(r'Alice joined the game', timeout=120)
            client.tell('fly Alice on')
            client.tell('cmd Alice tp @s 1.5 -54 1.5')
            client.wait(server, ['Alice'], 20)
            wait_answer(server, WORKER)
            wait_answer(server, 'tick sprint 2000', lambda lines: next((x for x in lines if 'print completed' in x), None), timeout=120)
            client.wait(server, ['Alice'], 20)
            client.tell('interact Alice minecraft:villager')
            client.wait(server, ['Alice'], 20)
            client.end()
        finally:
            client.kill()
    heard, titles = set(), []
    for line in out.read_text(encoding='utf-8').splitlines():
        if ' sound-wire ' in line:
            sound = json.loads(line.split(' sound-wire ', 1)[1])
            # How often it works and each pitch are chance.
            if 'entity.villager' not in sound['event']:
                heard.add(f"hears {sound['event']} {sound['source_name']} volume {sound['volume']}")
        elif ' menu-wire ' in line and '"kind":"open"' in line:
            menu = json.loads(line.split(' menu-wire ', 1)[1])
            titles.append(f"opens {menu['type']} {json.dumps(menu['title'], sort_keys=True)}")
        elif ' error ' in line or 'disconnected' in line:
            titles.append(line)
    return sorted(heard) + titles


def play(label, command, client_command, build):
    directory = build / label
    port = join_harness.server_dir(directory, properties={'level-type': 'minecraft:flat', 'generate-structures': 'false'})
    pack = directory / 'world/datapacks/shop'
    for path, value in PACK.items():
        (pack / path).parent.mkdir(parents=True, exist_ok=True)
        (pack / path).write_text(json.dumps(value))
    (pack / 'pack.mcmeta').write_text(json.dumps({'pack': {'description': 'Shop', 'min_format': 121, 'max_format': 121}}))
    server = join_harness.Server(command, directory, build / f'{label}.log')
    answers = []

    def ask(line):
        start = len(server.lines)
        wait_answer(server, line, lambda lines: lines or None, timeout=20)
        # A command may answer in more than one line: this one is the end of them.
        wait_answer(server, 'time query gametime', lambda lines: next((x for x in lines if re.search(r'time is|game ?time', x, re.I)), None), timeout=20)
        for answer in server.lines[start:][:-1]:
            text = re.sub(r'^\[[^]]*\] \[[^]]*\]: ', '', answer)
            # How long a search took and where a villager stood differ from run to run.
            if not re.search(r'^Locating element .* took|died, message', text):
                answers.append(f'{line} -> {text}')
    try:
        server.wait_for(re.compile(r'Done \('), timeout=240)
        for line in SETUP:
            wait_answer(server, line, lambda lines: lines or None, timeout=20)
        wait_answer(server, 'tick freeze', lambda lines: lines or None)
        for i, (x, z) in enumerate(CELLS):
            wait_answer(server, SUMMON.format(x + 0.5, z + 0.5, i), lambda lines: lines or None)
            wait_answer(server, SHORT.format(i), lambda lines: next((x for x in lines if 'Follow Range' in x), None))
        wait_answer(server, 'tick unfreeze', lambda lines: lines or None)
        # When a villager looks for a job is chance: go on until two of them have it.
        for _ in range(40):
            wait_answer(server, 'tick sprint 600', lambda lines: next((x for x in lines if 'print completed' in x), None), timeout=120)
            if 'Count: 2' in wait_answer(server, COUNT, lambda lines: next((x for x in lines if 'Test ' in x), None)):
                break
        wait_answer(server, 'tick sprint 3000', lambda lines: next((x for x in lines if 'print completed' in x), None), timeout=120)
        for line in ASK:
            ask(line)
        wait_answer(server, 'reload', lambda lines: lines or None, timeout=60)
        wait_answer(server, 'tick sprint 200', lambda lines: next((x for x in lines if 'print completed' in x), None), timeout=120)
        for line in LAST:
            ask(line)
        answers += meet(server, client_command, port, build, label)
    finally:
        server.stop()
    # What a log says of the job, its work site and the tags that name it.
    answers += [f'log: {line}' for line in server.lines if re.search(r"acquirable_job_site|villager professions refused|[Cc]ouldn't (bind|load) .*point_of", line)
                and 'nearest' not in line and 'Locating' not in line]
    return answers


def main():
    binary = Path(sys.argv[sys.argv.index('--binary') + 1]).resolve()
    lock, jars, libraries = join_harness.base.verify_artifacts()
    build = lab.LOCAL / NAME
    shutil.rmtree(build, ignore_errors=True)
    classes = build / 'classes'
    classes.mkdir(parents=True)
    dependencies = os.pathsep.join(map(str, [jars['server'], *libraries]))
    sources = lab.ROOT / 'mods/sunrise/src/test/java'
    subprocess.run(['javac', '--release', str(lock['minecraft']['java_major']), '-proc:none', '-nowarn', '-cp', dependencies,
                    '-sourcepath', sources, '-d', classes, sources / 'dev/sunriselab/parity/ModJob.java',
                    sources / 'dev/sunriselab/parity/LocatorBarClient.java'], check=True)
    client = ['java', '-Xmx1g', '-Dparity.modJob=true', '-cp', str(classes) + os.pathsep + dependencies,
              'dev.sunriselab.parity.LocatorBarClient']
    # A code mod's package stands beside the game it is compiled into.
    package = binary.parent / 'sunrise-native-mods/shop'
    (package / 'src').mkdir(parents=True, exist_ok=True)
    (package / 'src/lib.rs').write_text('// crates/sunrise-mod-host/examples/villager_job_probe.rs\n')
    (package / 'Cargo.toml').write_text('[package]\nname = "shop"\nversion = "0.1.0"\n')
    (package / 'sunrise-mod.toml').write_text(
        'id = "shop"\nname = "Shop"\nversion = "0.1.0"\ndescription = "A villager job"\napi = "0.2"\nside = "server"\n'
        f'[native]\ngame = "{lock["minecraft"]["version"]}"\nsunrise = "{"a" * 40}"\nmixins = "{"b" * 40}"\n')
    vanilla = play('vanilla', ['java', '-Xmx2g', '-Duser.timezone=UTC', '-cp', str(classes) + os.pathsep + dependencies,
                               'dev.sunriselab.parity.ModJob', 'nogui'], client, build)
    if 'Count: 2' not in vanilla[0] or not any('opens' in line and 'Shop Clerk' in line for line in vanilla) \
            or not any('anvil.use' in line for line in vanilla):
        raise AssertionError('vanilla did not play the job:\n' + '\n'.join(vanilla))
    sunrise = play('sunrise', [binary, '--resources', lab.RESOURCES, '--dedicated', '--nogui'], client, build)
    for name, lines in (('vanilla', vanilla), ('sunrise', sunrise)):
        (build / f'{name}.txt').write_text('\n'.join(lines) + '\n', encoding='utf-8')
    if vanilla != sunrise:
        import difflib
        raise AssertionError('\n'.join(difflib.unified_diff(vanilla, sunrise, 'vanilla', 'sunrise', n=0, lineterm='')))
    print(f'{NAME}: {len(sunrise)} answers match')


if __name__ == '__main__':
    main()
