#!/usr/bin/env python3
"""The order of a saved chunk's block entities, in vanilla and in Sunrise.

Both dedicated servers get the same console commands over one flat world: each chunk's block entities are put, replaced and
taken out in another order and number. Every chunk's `block_entities` is read back from the region files after a save, and
again after a restart, more changes and another save.
"""
import os
import random
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import anvil_dump, test_dedicated_server_parity as dedicated, test_locator_bar_parity as join_harness  # noqa: E402

NAME = 'server-block-entity-order-parity'
ROW = 2  # The chunks of the scenes are at z 2, away from the spawn.
KINDS = ['barrel', 'chest', 'furnace', 'hopper', 'oak_sign', 'jukebox', 'player_head', 'white_banner', 'bell', 'lectern', 'campfire',
         'ender_chest', 'enchanting_table', 'daylight_detector', 'beehive', 'sculk_sensor', 'conduit',
         'chiseled_bookshelf', 'oak_shelf', 'spawner', 'brewing_stand', 'beacon', 'command_block', 'copper_golem_statue']
# No comparator or decorated pot: Sunrise lists one only once it has data.
# HashSet doubles past 12, 24, 48 and 96 keys; the chunk's own map past 24, 48 and 96.
SIZES = [2, 5, 8, 12, 13, 18, 24, 25, 40, 48, 49, 96, 97, 140]


def places(rng, count, low=0, high=40):
    """`count` places of a chunk, without two side by side: neighbours would tell each other things."""
    every = [(x, y, z) for x in range(0, 16, 2) for y in range(low, high, 2) for z in range(0, 16, 2)]
    return rng.sample(every, count)


def scenes():
    """The commands of each chunk before the first save, and after the restart."""
    out = []

    def scene(name, first, then=()):
        x = 16 * (2 + len(out))
        z = 16 * ROW

        def line(op):
            (a, b, c), block = op
            return f'setblock {x + a} {b} {z + c} {block}'
        out.append((name, [line(op) for op in first], [line(op) for op in then]))

    def put(cells, block='barrel'):
        return [(cell, block) for cell in cells]

    scene('report', put([(x, 200 - 160, 0) for x in (4, 5, 6, 8, 12, 14)]))
    for size in SIZES:
        cells = places(random.Random(size), size)
        scene(f'{size} put', put(cells), put(cells[:3], 'air') + put(cells[:3][::-1]))
    # A table that grew and shrank again, and one emptied.
    for size, left in ((60, 9), (140, 20), (60, 30), (140, 40), (30, 0)):
        rng = random.Random(1000 + size + left)
        cells = places(rng, size)
        gone = rng.sample(cells, size - left)
        scene(f'{size} put, {left} left', put(cells) + put(gone, 'air') + put(gone[:5]), put(gone[5:12]) + put(cells[:4], 'chest'))
    # Another block over each, of the same type and of others.
    for seed in range(3):
        rng = random.Random(2000 + seed)
        cells = places(rng, 40)
        scene(f'replaced {seed}', put(cells) + [(cell, rng.choice(KINDS)) for cell in rng.sample(cells, 25)] + put(cells[:6], 'barrel[facing=up]'),
              [(cell, rng.choice(KINDS)) for cell in rng.sample(cells, 10)])
    for seed in range(6):
        rng = random.Random(3000 + seed)
        cells = places(rng, 10 + 9 * seed)
        scene(f'kinds {seed}', [(cell, rng.choice(KINDS)) for cell in cells], [(cell, rng.choice(KINDS)) for cell in places(rng, 8)])
    # Half of them for another block with the same type of block entity: vanilla takes the old one out first.
    # In these chunks that changes the order.
    pairs = [('oak_sign', 'birch_sign'), ('white_banner', 'red_banner'), ('shulker_box', 'red_shulker_box'), ('campfire', 'soul_campfire'),
             ('bee_nest', 'beehive'), ('skeleton_skull', 'player_head'), ('brewing_stand', 'brewing_stand[has_bottle_0=true]'), ('oak_shelf', 'birch_shelf')]
    for seed, (block, other) in zip((4000, 4001, 4003, 4005, 4006, 4007, 4008, 4010), pairs):
        rng = random.Random(seed)
        cells = places(rng, 24)
        scene(f'{block} for {other}', put(cells, block) + put(rng.sample(cells, 12), other), put(cells[:4], block))
    return out


SCENES = scenes()
KEEP = [f'forceload add {16 * (2 + i)} {16 * ROW}' for i in range(len(SCENES))]


def saved(world):
    """Each scene's block entities as its chunk lists them."""
    regions = {}
    out = {}
    for i, (name, _, _) in enumerate(SCENES):
        cx = 2 + i
        path = next(p for p in (world / 'dimensions/minecraft/overworld/region', world / 'region') if p.is_dir()) / f'r.{cx >> 5}.{ROW >> 5}.mca'
        chunk = regions.setdefault(path, None) or anvil_dump.region_chunks(path)
        regions[path] = chunk
        out[name] = [(tag['x'] & 15, tag['y'], tag['z'] & 15, tag['id'], anvil_dump.plain(tag, True, True)) for tag in chunk[(cx & 31, ROW & 31)]['block_entities']]
    return out


def play(label, command, build, world):
    directory = build / label
    join_harness.server_dir(directory, world)
    out = []
    for turn in (1, 2):
        server = dedicated.Server(command, directory, f'{label}-{turn}')
        try:
            server.wait_for(r'Done \(', timeout=180)
            if turn == 1:
                for line in ['gamerule random_tick_speed 0', 'gamerule spawn_mobs false', *KEEP]:
                    server.console(line)
                dedicated.wait_ticks(server, 40)
            for scene in SCENES:
                for line in scene[turn]:
                    server.console(line)
            dedicated.wait_ticks(server, 10)
            server.console('save-all flush')
            server.wait_for(r'Saved the game', timeout=120)
        finally:
            server.stop()
        out.append(saved(directory / 'world'))
    return out


def main():
    _, build, vanilla_server, sunrise_server, _ = join_harness.sides(NAME, os.environ.get('PARITY_BINARY'))
    world = join_harness.generate_world(vanilla_server, build)
    java, ours = play('vanilla', vanilla_server, build, world), play('sunrise', sunrise_server, build, world)
    total = wrong = 0
    for turn, (left, right) in enumerate(zip(java, ours), 1):
        for name, entities in left.items():
            total += 1
            a, b = [e[:4] for e in entities], [e[:4] for e in right[name]]
            data = sorted(map(repr, entities)) != sorted(map(repr, right[name]))
            if a != b or data:
                wrong += 1
                what = 'another set' if sorted(a) != sorted(b) else f'{sum(x != y for x, y in zip(a, b))} of {len(a)} out of place' if a != b else ''
                print(f'save {turn}, {name}: {what}{" other data" if data else ""}\n  java {[e[:3] for e in a][:8]}\n  ours {[e[:3] for e in b][:8]}')
                if data and sorted(a) == sorted(b):
                    for x, y in list(zip(sorted(map(repr, entities)), sorted(map(repr, right[name]))))[:400]:
                        if x != y:
                            print('   ', x[:300], '\n   ', y[:300])
                            break
    print(f'total: {total - wrong} of {total} chunks')
    print(subprocess.check_output(['java', '--version'], text=True).splitlines()[0])
    return int(bool(wrong))


if __name__ == '__main__':
    raise SystemExit(main())
