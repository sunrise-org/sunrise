#!/usr/bin/env python3
"""A rabbit that waits on the ground turns to the point it last moved to; a new one to the origin of the world.

Six rabbits stand on stone, turned away from the origin. A stroll now and then takes one elsewhere, so the harness asks whether
at least four of the six face the origin (yaw 135 at x = z) after a second, and that the ones in the air do not."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import test_command_exec_parity as driver


def quiet(*commands):
    return [{'op': 'cmd', 'cmd': c, 'record': False} for c in commands]


def shown(*commands):
    return [{'op': 'cmd', 'cmd': c} for c in commands]


def tick(n=1):
    return [{'op': 'tick', 'n': n}]


SETUP = quiet(
    '/forceload add 0 0', '/gamerule spawn_mobs false', '/gamerule random_tick_speed 0', '/gamerule advance_time false',
    '/gamerule advance_weather false', '/time set 6000', '/weather clear', '/difficulty normal', '/gamemode creative',
    '/scoreboard objectives add n dummy',
) + [{'op': 'settle', 'required_chunks': [[0, 0]]}] + quiet(
    '/fill 0 199 0 15 199 15 stone', '/fill 0 200 0 15 208 15 air', '/tp @s 14.5 200 14.5 0 0', '/kill @e[type=!player]') + tick(2)


def program():
    ops = []
    for y, nbt in ((200, ''), (204, 'NoGravity:1b,')):
        ops += quiet(*[f'/summon rabbit {3.5 + 1.5 * i} {y} {3.5 + 1.5 * i} {{{nbt}Silent:1b,PersistenceRequired:1b,Age:0,Rotation:[-45f,0f]}}'
                       for i in range(6)])
        ops += tick(20) + quiet('/execute store result score origin n if entity @e[type=rabbit,y_rotation=130..140]')
        ops += shown('/execute if score origin n matches 4..') + quiet('/kill @e[type=!player]') + tick(22)
        ops += quiet('/kill @e[type=!player]') + tick()
    return ops


if __name__ == '__main__':
    driver.corpus_module.groups = lambda: [('rabbit facing', SETUP + program())]
    driver.main()
