#!/usr/bin/env python3
"""What a piston carries or holds keeps its support while the piston moves, or loses it, as in vanilla.

`PistonMovingBlockEntity.getCollisionShape` gives the moving head's cell and the retracting base's cell a shape, and
rails, corals, plates, lichen and the like ask it through `isFaceSturdy`. Normal and sticky pistons in the six directions
have one block at a time on each of their six faces. They extend, retract, and extend again. After every tick both sides
tell whether the block is still there and whether it moved along with the head. Vanilla's pistons must be out or in as
the power says, or the harness stops: a piston that does not move proves nothing.
"""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import test_command_exec_parity as driver

SIDES = {'down': (0, -1, 0), 'up': (0, 1, 0), 'north': (0, 0, -1), 'south': (0, 0, 1), 'west': (-1, 0, 0),
         'east': (1, 0, 0)}
OPPOSITE = {'down': 'up', 'up': 'down', 'north': 'south', 'south': 'north', 'west': 'east', 'east': 'west'}
ON_TOP = [
    'rail', 'powered_rail', 'detector_rail', 'activator_rail', 'dead_tube_coral[waterlogged=false]',
    'dead_brain_coral[waterlogged=true]', 'dead_fire_coral_fan[waterlogged=false]', 'white_carpet', 'moss_carpet',
    'pale_moss_carpet', 'snow[layers=2]', 'stone_pressure_plate', 'light_weighted_pressure_plate', 'redstone_wire',
    'repeater', 'comparator', 'torch', 'lever[face=floor]', 'oak_button[face=floor]', 'flower_pot', 'cake', 'candle',
    'sea_pickle[waterlogged=false]', 'lantern', 'bell[attachment=floor]', 'oak_sign', 'white_banner',
    'glow_lichen[down=true]', 'amethyst_cluster[facing=up]', 'pointed_dripstone[vertical_direction=up]',
    'tripwire', 'leaf_litter', 'oak_door[half=lower]', 'twisting_vines', 'scaffolding[distance=0,bottom=false]', 'turtle_egg',
]
UNDER = [
    'lantern[hanging=true]', 'glow_lichen[up=true]', 'hanging_roots', 'spore_blossom', 'lever[face=ceiling]',
    'oak_button[face=ceiling]', 'amethyst_cluster[facing=down]', 'bell[attachment=ceiling]', 'vine[up=true]',
    'pointed_dripstone[vertical_direction=down]', 'pale_hanging_moss', 'weeping_vines', 'oak_hanging_sign[attached=true]',
    'oak_hanging_sign[rotation=4]',
]
BESIDE = [
    'ladder[facing={face}]', 'wall_torch[facing={face}]', 'lever[face=wall,facing={face}]',
    'oak_button[face=wall,facing={face}]', 'dead_tube_coral_wall_fan[facing={face},waterlogged=false]',
    'glow_lichen[{back}=true]', 'vine[{back}=true]', 'sculk_vein[{back}=true]', 'oak_wall_sign[facing={face}]',
    'tripwire_hook[facing={face}]', 'amethyst_cluster[facing={face}]', 'bell[attachment=single_wall,facing={back}]',
    'white_wall_banner[facing={face}]',
]
# One layer high in the air, so that no drop falls on another scene's plate.
STEP, ROW, HEIGHT = 5, 14, 100
# Each direction has its own cleared square of this side.
SIDE = 80


def cells(facing):
    for kind in ('piston', 'sticky_piston'):
        for face in SIDES:
            for block in ON_TOP if face == 'up' else UNDER if face == 'down' else BESIDE:
                # A piston cannot push a sign or a banner.
                if face != facing or not ('sign' in block or 'banner' in block):
                    yield kind, face, block.format(face=face, back=OPPOSITE[face])


def program(facing):
    ops = []
    left = SIDE * list(SIDES).index(facing)

    def cmd(text, label, **expect):
        ops.append({'op': 'cmd', 'cmd': '/' + text, 'label': label, **expect})

    cmd('gamerule spawn_mobs false', 'no spawns')
    cmd('gamerule random_tick_speed 0', 'no random ticks')
    cmd('forceload remove all', 'force')
    cmd(f'forceload add {left} 0 {left + SIDE - 1} {SIDE - 1}', 'force')
    ops.append({'op': 'settle', 'required_chunks': [[left // 16 + x, z] for x in range(5) for z in range(5)]})
    cmd(f'fill {left} {HEIGHT - 2} 0 {left + SIDE - 1} {HEIGHT + 2} {SIDE - 1} air strict', 'clear')
    scenes = []
    for i, (kind, face, block) in enumerate(cells(facing)):
        at = (left + 2 + STEP * (i % ROW), HEIGHT, 2 + STEP * (i // ROW))
        # The power goes on a face that is neither the front nor the block's.
        power = next(s for s in SIDES if s not in (facing, face))
        scenes.append((f'{kind} {facing}, {block} on its {face}', kind, face, block, at, power))

    def beside(at, side, n=1):
        return ' '.join(str(a + n * b) for a, b in zip(at, SIDES[side]))

    for what, kind, face, block, at, _ in scenes:
        cmd(f'setblock {at[0]} {at[1]} {at[2]} {kind}[facing={facing}]', what)
        cmd(f'setblock {beside(at, face)} {block}', what)
    ops.append({'op': 'tick', 'n': 5})
    for power, ticks in ((True, 5), (False, 5), (True, 5), (False, 1), (True, 4)):
        for what, *_, at, side in scenes:
            cmd(f'setblock {beside(at, side)} {"redstone_block" if power else "air"}', f'{what}, power {power}')
        for n in range(ticks):
            ops.append({'op': 'tick', 'n': 1})
            for what, _, face, block, at, _ in scenes:
                name = block.partition('[')[0]
                when = f'{what}, power {power}, tick {n}'
                cmd(f'execute if block {beside(at, face)} {name}', f'{when}, there')
                if face == facing:
                    cmd(f'execute if block {beside(at, face, 2)} {name}', f'{when}, moved')
        if ticks == 5:
            for what, kind, _, _, at, _ in scenes:
                cmd(f'execute if block {beside(at, facing, 0)} {kind}[extended={str(power).lower()}]',
                    f'{what}, power {power}, the piston', expect_result=1)
    return ops


def main():
    if '--work-dir' not in sys.argv:
        sys.argv += ['--work-dir', str(driver.lab.LOCAL / 'piston-support')]
    driver.corpus_module.groups = lambda: [(f'piston support, {facing}', program(facing)) for facing in SIDES]
    return driver.main()


if __name__ == '__main__':
    raise SystemExit(main())
