#!/usr/bin/env python3
"""Check the orb pickup passes against vanilla 26.3: the orb a player touches, Mending and the rest.

Java (`VanillaOrbPickupOracle`) runs each case of `tests/fixtures/orb_pickup.jsonl` tick by tick on
the pinned server jar: `Player.tick`'s `takeXpDelay` countdown, `Player.aiStep`'s
`touch(Util.getRandom(orbs, this.random))` and the real `ExperienceOrb.playerTouch` with
`repairPlayerItems` (Mending on a real enchantment registry), with the player's own random
seeded per case. Its lines must equal the committed `tests/fixtures/orb_pickup_expected.txt`
exactly. The Rust daily
`native_item_entity_refs_server::tests::the_orb_passes_take_orbs_and_mend_as_vanilla_does` runs
the same cases through the host's own pass (with and without a `pickup_xp` listener) and the
guests' pass and asserts the same lines: per tick the delay, the takes and removals in order,
every orb's value and count, the points, the Mending items' damage, and the player random's next
long at the end. `--java-only` checks the committed lines against vanilla without the cargo run.
"""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tools import lab, oracle_harness as harness, test_rust_parity as base

TEST = 'game::server_side::native_item_entity_refs_server::tests::the_orb_passes_take_orbs_and_mend_as_vanilla_does'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--java-only', action='store_true',
                        help='check the committed expected lines against vanilla only')
    args = parser.parse_args()
    lock, jars, libraries = base.verify_artifacts()
    build = lab.LOCAL / 'orb-pickup-parity'
    build.mkdir(parents=True, exist_ok=True)
    report = build / 'report.json'
    report.unlink(missing_ok=True)
    fixture = lab.ROOT / 'tests/fixtures/orb_pickup.jsonl'
    golden = lab.ROOT / 'tests/fixtures/orb_pickup_expected.txt'
    oracle = lab.ROOT / 'mods/sunrise/src/test/java/dev/sunriselab/parity/VanillaOrbPickupOracle.java'
    sources = [fixture, golden, oracle, Path(__file__).resolve(), lab.ROOT / 'tools/oracle_harness.py',
               lab.ROOT / 'tools/test_rust_parity.py', lab.ROOT / 'tools/lab.py',
               lab.ROOT / 'mods/sunrise/src/test/java/dev/sunriselab/parity/ParityData.java',
               lab.ROOT / 'mods/sunrise/src/test/java/dev/sunriselab/parity/VanillaBlockUpdateOracle.java']
    hashes = base.source_hashes(sources)
    classes, _, _ = harness.compile_oracle(build, 'VanillaOrbPickupOracle', jars, libraries,
                                           lock['minecraft']['java_major'])
    output = build / 'vanilla.txt'
    dependencies = os.pathsep.join(map(str, [jars['server'], *libraries]))
    harness.java_run(build, classes, dependencies, 'VanillaOrbPickupOracle', [fixture, output], 'server')
    # Line by line: a Windows checkout may end the committed lines with CRLF.
    if output.read_text().splitlines() != golden.read_text().splitlines():
        raise AssertionError(f'{golden} differs from vanilla ({output})')
    lines = len(golden.read_text().splitlines())
    ran = 'vanilla only'
    if not args.java_only:
        with (build / 'rust.log').open('w') as log:
            subprocess.run(['cargo', 'test', '--locked', '-p', 'sunrise-gameplay', '--lib', '--',
                            '--include-ignored', '--exact', TEST, '--test-threads=1'],
                           cwd=lab.ROOT, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=7200)
        text = (build / 'rust.log').read_text(errors='replace')
        if not re.search(r'^test result: ok\. 1 passed;', text, re.MULTILINE):
            raise AssertionError(text[-4000:])
        ran = 'vanilla and the Rust daily'
    base.ensure_sources_unchanged(sources, hashes)
    lab.write_json(report, dict(schema=1, minecraft=lock['minecraft']['version'], sources_sha256=hashes,
        lines=lines, ran=ran, input_sha256=lab.digest(fixture, 'sha256'),
        expected_sha256=lab.digest(golden, 'sha256'),
        server_jar_sha256=lab.digest(jars['server'], 'sha256'),
        scope='Player.aiStep orb choice with the player random, ExperienceOrb.playerTouch (takeXpDelay, '
              'take, repairPlayerItems with Mending, giveExperiencePoints, count, discard) over seeded '
              'cases; the Rust daily compares the host pass (with and without a pickup_xp listener) and '
              'the guests\' pass. Orb movement, merging and the reach box are not exercised.'))
    print(f'{lines} orb pickup lines match vanilla ({ran}): {report}', flush=True)


if __name__ == '__main__':
    main()
