#!/usr/bin/env python3
"""Mobs summoned with a saved base for every attribute, read, saved and read again after a restart, against 26.3.

`/summon` with NBT loads the mob from it (`EntityType.loadEntityRecursive`, no `finalizeSpawn`), and
`LivingEntity.readAdditionalSaveData` hands the `attributes` list to `AttributeMap.load`: each attribute the type has
takes its saved base, and one it lacks is skipped. A zombie, a horse, a bee and a cow are summoned with a base other
than their type's for each attribute in `tools/test_mob_attribute_nbt_parity.py`'s `SAVED_BASES`, in one forceloaded
chunk of a flat 26.3 world, with ticks frozen. Vanilla's dedicated server and Sunrise's (`sunrise-client --dedicated
--nogui`) each answer `attribute <mob> <attribute> base get` for every one, save (`save-all flush`) and stop, then start
again and answer once more. Every reply must match vanilla's exactly.

    python3 tools/test_mob_summon_attribute_bases_parity.py [--binary PATH]
"""
import argparse
import os
from pathlib import Path
import shutil
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import lab, test_locator_bar_parity as net, test_rust_parity as base
from tools import test_redstone_reload_parity as reload
from tools.test_mob_attribute_nbt_parity import SAVED_BASES

NAME = 'mob-summon-attribute-bases-parity'
MOBS = ['minecraft:zombie', 'minecraft:horse', 'minecraft:bee', 'minecraft:cow']
ATTRIBUTES = ','.join(f'{{id:"minecraft:{name}",base:{value}}}' for name, value in SAVED_BASES.items())


def tag(i):
    return f'summoned_attribute_bases_{i}'


def read(console):
    """`attribute ... base get` of every attribute of every summoned mob, once each is loaded."""
    lines = []
    for i, mob in enumerate(MOBS):
        console.until(reload.overworld(f'execute if entity @e[tag={tag(i)}]'), 'Test passed')
        for name in SAVED_BASES:
            lines += [f'{mob} {name}: {line}' for line in
                      console(reload.overworld(f'attribute @e[tag={tag(i)},limit=1] minecraft:{name} base get'))]
    return lines


def run_side(label, command, build, world):
    """The replies after the summons, then the replies after a save and a restart."""
    directory = build / label
    net.server_dir(directory, world)
    server, console = reload.start(command, directory, label)
    try:
        console(*(reload.overworld(
            f'summon {mob} {reload.X + 2 * i + 0.5} {reload.Y} {reload.Z + 0.5} '
            f'{{NoAI:1b,PersistenceRequired:1b,Tags:["{tag(i)}"],attributes:[{ATTRIBUTES}]}}')
            for i, mob in enumerate(MOBS)))
        summoned = read(console)
        at = len(server.lines)
        server.console('save-all flush')
        server.wait_for('Saved the game', timeout=120, after=at)
        # The ticket is saved with the world: kept, the restart would load and tick the chunk before `tick freeze`.
        console(reload.overworld(f'forceload remove {reload.X} {reload.Z}'))
    finally:
        server.stop()
    # A new process: the mobs are loaded from the entity file the first one wrote.
    server, console = reload.start(command, directory, label + '-restarted')
    try:
        restarted = read(console)
    finally:
        server.stop()
    return ['summoned ' + l for l in summoned] + ['restarted ' + l for l in restarted]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--binary', type=Path, help='an existing sunrise-client')
    args = parser.parse_args()
    lock, jars, libraries = base.verify_artifacts()
    build = lab.LOCAL / NAME
    shutil.rmtree(build, ignore_errors=True)
    build.mkdir(parents=True)
    dependencies = os.pathsep.join(map(str, [jars['server'], *libraries]))
    vanilla = ['java', '-Xmx2g', '-Duser.timezone=UTC', '-cp', dependencies, 'net.minecraft.server.Main', 'nogui']
    if args.binary:
        binary = args.binary.resolve(strict=True)
    else:
        import subprocess
        # One line, as CI's warm-up step (parity.yml) finds this build by it.
        cargo = ['cargo', 'build', '--locked', '--profile', 'fast', '-p']
        subprocess.run([*cargo, 'sunrise-game', '--bin', 'sunrise-client', *lab.VANILLA_GAME], cwd=lab.ROOT, check=True)
        binary = lab.binary(lab.cargo_target() / 'fast', 'sunrise-client').resolve(strict=True)
    sunrise = [binary, '--resources', lab.RESOURCES, '--dedicated', '--nogui']
    world = net.generate_world(vanilla, build)
    expected = run_side('vanilla', vanilla, build, world)
    actual = run_side('sunrise', sunrise, build, world)
    (build / 'vanilla.txt').write_text('\n'.join(expected) + '\n')
    (build / 'sunrise.txt').write_text('\n'.join(actual) + '\n')
    wanted = 2 * len(MOBS) * len(SAVED_BASES)
    if len(expected) != wanted:
        raise AssertionError(f'vanilla gave {len(expected)} replies for {wanted} reads (see {build}/vanilla.txt)')
    if expected != actual:
        import difflib
        raise AssertionError('the replies differ:\n' + '\n'.join(
            difflib.unified_diff(expected, actual, 'vanilla', 'sunrise', n=0, lineterm='')))
    print(f'mob summon attribute bases: {wanted} reads after the summons and after a restart the same')
    return 0


if __name__ == '__main__':
    sys.exit(main())
