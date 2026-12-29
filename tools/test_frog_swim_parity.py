#!/usr/bin/env python3
"""Compare frog shore navigation, gaze, fallback and motion with vanilla 26.3.

Every tick's AI-visible state (position, motion, rotation, look and move
controls, navigation, brain activities and memories) is compared between the
vanilla oracle and Sunrise's probe. The fixtures are chosen to distinguish the
brain order and shared sinks from the old goal-selector approximation:

- a submerged frog crossing the pool and climbing onto the bank;
- open water with no land and no target (buoyancy only);
- a short bank so the shore walk ends before the 45-90 tick look sink;
- a dry standable wall top that `TryFindLand` selects but no path reaches, so
  `MoveToTargetSink` clears the short partial route while the gaze timer lasts;
- a sealed water chamber with a visible player and no random swim/land target,
  exercising the ordered `TRY_ALL` gate's look-target fallback;
- a dry scaffolding cell above the frog's feet over stone (contextual collision
  shape);
- a sealed dry powder snow cell below the frog's feet over stone, with and
  without leather boots (live subject).
"""
import argparse

try:
    from . import lab, test_mob_ai_parity as mob
except ImportError:
    import lab
    import test_mob_ai_parity as mob


def scenarios():
    floor = 'fill -10 55 -10 10 55 10 minecraft:stone'
    pool = ['fill -10 56 -10 6 63 10 minecraft:water']
    bank = ['fill 7 56 -10 10 63 10 minecraft:stone']
    frog = 'mob minecraft:frog 0.5 62 0.5 -90 179 persistent'
    return [
        ('frog_shore_path', 120, '', [floor, *pool, *bank, frog]),
        ('frog_swim_open', 30, '', [
            floor,
            'fill -10 56 -10 10 72 10 minecraft:water',
            'mob minecraft:frog 0.5 64 0.5 -90 179 persistent',
        ]),
        # Short swim: the route ends while the timed LookAtTargetSink still holds the shore in LOOK_TARGET.
        ('frog_shore_short_gaze', 100, '', [
            floor,
            'fill -10 56 -10 2 63 10 minecraft:water',
            'fill 3 56 -10 10 63 10 minecraft:stone',
            frog,
        ]),
        # Unreachable dry wall top: TryFindLand picks it, MoveToTargetSink clears the partial route, and the gaze timer runs out on its own.
        ('frog_shore_stuck', 120, '', [
            floor, *pool, *bank,
            'fill 1 63 0 3 63 0 minecraft:stone',
            'block 1 64 0 minecraft:stone',
            'block 3 64 0 minecraft:stone',
            'block 2 64 1 minecraft:stone',
            'block 2 64 -1 minecraft:stone',
            'block 2 65 0 minecraft:stone',
            frog,
        ]),
        # Sealed water chamber: no shore or random swim/land spot is valid, so a visible player in LOOK_TARGET drives the ordered fallback walk.
        ('frog_swim_fallback_look', 120, '', [
            'fill -12 55 -12 12 75 12 minecraft:stone',
            'fill -12 76 -12 12 76 12 minecraft:water',
            'fill -2 64 -2 2 68 2 minecraft:water',
            'player 2.5 67.0 2.5',
            'mob minecraft:frog 0.5 65 0.5 -90 179 persistent',
        ]),
        # Dry scaffolding on stone above the frog's feet has an empty collision shape in this context, so it is picked before the bank.
        ('frog_shore_scaffold', 100, '', [
            floor,
            'fill -10 56 -10 6 62 10 minecraft:water',
            *bank,
            'block 3 62 0 minecraft:stone',
            'block 3 63 0 minecraft:scaffolding[bottom=true,distance=0,waterlogged=false]',
            frog,
        ]),
        # Sealed dry powder snow below the frog's feet is nonempty with leather boots (picking the bank) and empty with bare feet.
        ('frog_shore_powder_boots', 100, '', [
            floor, *pool, *bank,
            'block 3 60 0 minecraft:stone',
            'block 3 61 0 minecraft:powder_snow',
            'block 2 61 0 minecraft:stone',
            'block 4 61 0 minecraft:stone',
            'block 3 61 1 minecraft:stone',
            'block 3 61 -1 minecraft:stone',
            'block 3 62 0 minecraft:stone',
            'mob minecraft:frog 0.5 62 0.5 -90 179 persistent feet=leather_boots*1',
        ]),
        ('frog_shore_powder_bare', 100, '', [
            floor, *pool, *bank,
            'block 3 60 0 minecraft:stone',
            'block 3 61 0 minecraft:powder_snow',
            'block 2 61 0 minecraft:stone',
            'block 4 61 0 minecraft:stone',
            'block 3 61 1 minecraft:stone',
            'block 3 61 -1 minecraft:stone',
            'block 3 62 0 minecraft:stone',
            frog,
        ]),
    ]


def first_route(ticks):
    """Destination and speed of the first route in the frog's move controller."""
    for fields in ticks:
        if fields['nav'] != 'none' and fields['move'].startswith('MOVE_TO '):
            return fields['nav'].split()[0], fields['move'].split()[-1]
    raise AssertionError('Frog never followed a path toward the bank')


def frog_ticks(trace, name):
    return [mobs[0] for _, mobs in sorted(trace[name]['ticks'].items())]


def first_memory_target(trace, name, key):
    """Block offset of the first LOOK_TARGET/WALK_TARGET from the frog's start."""
    ticks = frog_ticks(trace, name)
    sx, sy, sz = map(float, mob.decode(ticks[0]['p']).split(','))
    for fields in ticks:
        for token in fields['mem'].split():
            if not token.startswith(key + '='):
                continue
            target = token[len(key) + 1:].split('/', 1)[0]
            x, y, z = map(int, target.split(','))
            return x - int(sx // 1), y - int(sy // 1), z - int(sz // 1)
    raise AssertionError(f'{name} never set {key}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rust-only', action='store_true', help='reuse the last vanilla output')
    args = parser.parse_args()
    build = lab.LOCAL / 'frog-swim-parity'
    mob.record_scenarios(build, list(enumerate(scenarios())), rust_only=args.rust_only)
    vanilla = mob.parse(build / 'vanilla.txt')
    sunrise = mob.parse(build / 'sunrise.txt')

    def shore_route(trace, name):
        ticks = frog_ticks(trace, name)
        positions = [tuple(map(float, mob.decode(tick['p']).split(','))) for tick in ticks]
        start_x = positions[0][0]
        assert any(x > start_x and y < 63 for x, y, _ in positions), 'Frog did not swim east below the surface'
        # The bank is the only ground at y=64 in this pool.
        assert ticks[-1]['g'][0] == '1' and positions[-1][1] == 64, 'Frog did not stand on the bank'
        return first_route(ticks)

    expected = shore_route(vanilla, 'frog_shore_path')
    actual = shore_route(sunrise, 'frog_shore_path')
    assert actual == expected, (actual, expected)
    print(f'Frog swims toward the same shore block {actual[0]} at speed {mob.decode(actual[1])} and climbs out')

    # With no standable shore or viable swim target, only buoyancy affects motion; compare every sampled position and velocity.
    def motion(trace, name):
        return [(tick['p'], tick['v']) for tick in frog_ticks(trace, name)]

    assert motion(vanilla, 'frog_swim_open') == motion(sunrise, 'frog_swim_open'), 'Frog open-water motion differs'
    print('Frog open-water positions and velocities match')

    assert first_memory_target(vanilla, 'frog_shore_scaffold', 'walk_target') == (3, 1, 0), (
        'scaffold fixture did not select the scaffold cell'
    )
    bare = first_memory_target(vanilla, 'frog_shore_powder_bare', 'look_target')
    boots = first_memory_target(vanilla, 'frog_shore_powder_boots', 'look_target')
    assert (bare, boots) == ((3, -1, 0), (7, 2, 0)), ('powder fixtures did not discriminate', bare, boots)
    assert any('walk_target=player/' in f['mem'] for f in frog_ticks(vanilla, 'frog_swim_fallback_look')), (
        'sealed-water fixture never fell back to the look target'
    )
    print('Scaffold, powder-snow and sealed-water fixtures select their distinct targets')

    report, totals = mob.compare(vanilla, sunrise)
    print('\n'.join(report))
    print(
        f"{totals['clean']}/{totals['scenarios']} scenarios match entirely; "
        f"{totals['matched']}/{totals['mob_ticks']} mob-ticks match before each mob's first divergence"
    )
    assert totals['clean'] == totals['scenarios'], 'frog trace differs from vanilla'


if __name__ == '__main__':
    main()
