"""The wire-stream harness's verdicts, required-pack validation, option preflight and manifest-backed capture
validator (tools/wire_manifest.py, tools/test_wire_stream_parity.py)."""
import json
from pathlib import Path
import sys
import tempfile
import time
import types
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import test_wire_stream_parity as harness, wire_manifest, wire_replay  # noqa: E402

UUID = 'aa' * 16
PUSH = ('s2c', 'resource_pack_push', UUID, None)


def answer(action, uuid=UUID):
    return ('c2s', 'resource_pack', uuid, action)


def varint(value):
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        out.append(byte | (0x80 if value else 0))
        if not value:
            return bytes(out)


def row(conn, direction, state, name, data=b'', t=0.0):
    return {'conn': conn, 't': t, 'dir': direction, 'state': state, 'name': name, 'data': data.hex(),
            'size': len(data)}


def push(uuid=UUID):
    return row(1, 's2c', 'configuration', 'resource_pack_push', bytes.fromhex(uuid) + b'rest')


def pop(uuid=None):
    return row(1, 's2c', 'configuration', 'resource_pack_pop', b'\0' if uuid is None else b'\1' + bytes.fromhex(uuid))


def pack_answer(action, uuid=UUID):
    return row(1, 'c2s', 'configuration', 'resource_pack', bytes.fromhex(uuid) + varint(action))


LOGIN = row(1, 's2c', 'play', 'login', b'\x00\x00\x00\x2a')
TICK_END = row(1, 'c2s', 'play', 'client_tick_end')


def mark(ident='walk'):
    text = f'wire-mark {ident}'.encode()
    return row(1, 'c2s', 'play', 'chat_command', varint(len(text)) + text)


def write_capture(path, rows, trailing_newline=True):
    path.write_text(''.join(json.dumps(r) + '\n' for r in rows), encoding='utf-8')
    if not trailing_newline:
        data = path.read_bytes()
        path.write_bytes(data.rstrip(b'\n'))


def manifest(mode='live', scenarios=('walk',), ticks=(0,), clients=('vanilla', 'sunrise'), **flags):
    base = {'resource_pack': False, 'transfer': False, 'transfer_ticks': 0, 'phase': None, 'grim': False,
            'server_tps': None, 'options': {}}
    base.update(flags)
    return {'version': wire_manifest.VERSION, 'mode': mode, 'clients': list(clients), 'scenarios': list(scenarios),
            'ticks': dict(zip(scenarios, ticks)), 'flags': base}


class VerdictTest(unittest.TestCase):
    def test_no_problem_is_a_diagnostic_match(self):
        self.assertEqual(harness.verdict([], 'replay'), 'match (replay)')

    def test_a_short_capture_fails_even_with_timing_doubt(self):
        problems = [f'{harness.INCOMPLETE} Sunrise ended early', f'{harness.INCONCLUSIVE} late delivery']
        self.assertEqual(harness.verdict(problems, 'replay'), 'FAIL')

    def test_a_packet_difference_beside_a_network_diagnostic_fails(self):
        problems = ['  tick 3: differs', f'{harness.UNVERIFIED} tick 9: the answers sit elsewhere']
        self.assertEqual(harness.verdict(problems, 'replay'), 'FAIL')

    def test_a_network_diagnostic_alone_is_inconclusive(self):
        self.assertEqual(harness.verdict([f'{harness.UNVERIFIED} tick 9'], 'replay'), 'INCONCLUSIVE')

    def test_delivery_doubt_leaves_a_difference_inconclusive(self):
        problems = ['  tick 3: differs', f'{harness.INCONCLUSIVE} late delivery']
        self.assertEqual(harness.verdict(problems, 'replay'), 'INCONCLUSIVE')


class ResourcePackTest(unittest.TestCase):
    names = ('vanilla', 'Sunrise')

    def check(self, first, second):
        harness.check_resource_pack({'vanilla': first, 'sunrise': second}, self.names)

    def test_both_loading_the_offered_pack_passes(self):
        loaded = [PUSH, answer(3), answer(4), answer(0)]
        self.check(loaded, list(loaded))

    def test_a_differing_action_between_the_same_names_fails(self):
        with self.assertRaises(harness.Failed):
            self.check([PUSH, answer(3), answer(0)], [PUSH, answer(4), answer(0)])

    def test_an_exchange_that_stops_before_loaded_fails(self):
        with self.assertRaises(harness.Failed):
            self.check([PUSH, answer(3)], [PUSH, answer(3)])

    def test_an_answer_for_a_pack_not_offered_fails(self):
        with self.assertRaises(harness.Failed):
            self.check([PUSH, answer(0, 'bb' * 16)], [PUSH, answer(0, 'bb' * 16)])

    def test_captured_rows_require_the_ordered_accepted_downloaded_loaded_sequence(self):
        rows = [push(), pack_answer(3), pack_answer(4), pack_answer(0)]
        exchange = wire_manifest.resource_pack_exchange(rows)
        self.assertEqual(exchange, [('s2c', 'resource_pack_push', UUID, None),
                                    ('c2s', 'resource_pack', UUID, 3),
                                    ('c2s', 'resource_pack', UUID, 4),
                                    ('c2s', 'resource_pack', UUID, 0)])
        wire_manifest.check_resource_pack_exchange(exchange, 'vanilla')
        # Push, then only loaded: an impossible jump over Accepted and Downloaded.
        bad = [push(), pack_answer(0)]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # Loaded, then Accepted/Downloaded out of order.
        bad = [push(), pack_answer(3), pack_answer(0), pack_answer(4)]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # An answer before any push.
        bad = [pack_answer(3), push(), pack_answer(4), pack_answer(0)]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # An answer for another UUID.
        bad = [push(), pack_answer(3), pack_answer(4), pack_answer(0, 'bb' * 16)]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # Loaded, then a pop naming that pack is allowed; a pop before loaded is not.
        good = [push(), pack_answer(3), pack_answer(4), pack_answer(0), pop(UUID)]
        wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(good), 'vanilla')
        bad = [push(), pack_answer(3), pop(UUID), pack_answer(4), pack_answer(0)]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # A completed pack popped, then re-offered without loading again is incomplete.
        bad = [push(), pack_answer(3), pack_answer(4), pack_answer(0), pop(UUID), push()]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.check_resource_pack_exchange(wire_manifest.resource_pack_exchange(bad), 'vanilla')
        # A removal with an invalid optional UUID is rejected while reading the rows.
        bad = [push(), pack_answer(3), pack_answer(4), pack_answer(0),
               row(1, 's2c', 'configuration', 'resource_pack_pop', b'\x01')]
        with self.assertRaises(wire_manifest.ManifestError):
            wire_manifest.resource_pack_exchange(bad)


class CaptureValidatorTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def capture(self, name, rows, trailing_newline=True):
        path = self.dir / f'{name}.jsonl'
        write_capture(path, rows, trailing_newline)
        return path

    def test_a_clean_pair_matches_through_the_manifest(self):
        rows = [LOGIN, mark(), TICK_END]
        captures = {'vanilla': self.capture('vanilla', rows), 'sunrise': self.capture('sunrise', rows)}
        result = harness.compare(captures, ['walk'], False, None, manifest())
        self.assertEqual(result, [('walk', [])])

    def test_an_error_event_is_rejected(self):
        rows = [LOGIN, mark(), TICK_END, {'conn': 1, 'event': 'error', 'dir': 'c2s', 'error': 'reset'}]
        captures = {'vanilla': self.capture('vanilla', rows), 'sunrise': self.capture('sunrise', rows)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest())

    def test_a_truncated_capture_is_rejected(self):
        whole = [LOGIN, mark(), TICK_END]
        short = [LOGIN, mark()]  # ended inside the measured window
        captures = {'vanilla': self.capture('vanilla', whole), 'sunrise': self.capture('sunrise', short)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest())
        missing_newline = self.capture('vanilla2', whole, trailing_newline=False)
        captures = {'vanilla': missing_newline, 'sunrise': self.capture('sunrise2', whole)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest())

    def test_a_missing_or_wrong_mark_id_is_rejected(self):
        rows = [LOGIN, mark('idle'), TICK_END]
        captures = {'vanilla': self.capture('vanilla', rows), 'sunrise': self.capture('sunrise', rows)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest())

    def test_transfer_requires_a_complete_second_connection(self):
        rows = [LOGIN, mark(), TICK_END]
        captures = {'vanilla': self.capture('vanilla', rows), 'sunrise': self.capture('sunrise', rows)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest(transfer=True, transfer_ticks=2))
        # A second connection with fewer play ticks than required is truncated too.
        def handshake(intent):
            host = b'localhost'
            return row(2, 'c2s', 'handshake', 'intention',
                       varint(1) + varint(len(host)) + host + b'\x63\xdd' + varint(intent))

        transferred_tick = row(2, 'c2s', 'play', 'client_tick_end')
        short = rows + [handshake(3), transferred_tick]
        captures = {'vanilla': self.capture('vanilla2', short), 'sunrise': self.capture('sunrise2', short)}
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['walk'], False, None, manifest(transfer=True, transfer_ticks=2))
        full = short + [transferred_tick]
        options = manifest(transfer=True, transfer_ticks=2)
        captures = {'vanilla': self.capture('vanilla3', full), 'sunrise': self.capture('sunrise3', full)}
        self.assertEqual(harness.compare(captures, ['walk'], manifest=options), [('walk', [])])
        for bad in (rows + [handshake(2), transferred_tick, transferred_tick],
                    [LOGIN, mark(), handshake(3), transferred_tick, transferred_tick]):
            with self.subTest(rows=bad), self.assertRaises(harness.Failed):
                harness.compare({**captures, 'sunrise': self.capture('sunrise_bad', bad)},
                                ['walk'], manifest=options)

    def test_required_pack_manifest_validates_row_exchange_in_order(self):
        config = [push(), pack_answer(3), pack_answer(4), pack_answer(0)]
        rows = [LOGIN, mark(), TICK_END]
        v = self.capture('vanilla', rows)
        s = self.capture('sunrise', rows)
        # Prepending config rows before LOGIN still has conn 1 configuration state; compare reads play only.
        v_config = [*config, LOGIN, mark(), TICK_END]
        v = self.capture('vanilla_config', v_config)
        s = self.capture('sunrise_config', v_config)
        m = manifest(resource_pack=True)
        self.assertEqual(harness.compare({'vanilla': v, 'sunrise': s}, ['walk'], False, None, m), [('walk', [])])
        bad = [push(), pack_answer(0), LOGIN, mark(), TICK_END]
        # One client's exchange out of order fails even when the other is valid.
        v2 = self.capture('vanilla_bad', bad)
        s2 = self.capture('sunrise_good', v_config)
        with self.assertRaises(harness.Failed):
            harness.compare({'vanilla': v2, 'sunrise': s2}, ['walk'], False, None, m)

    def test_required_options_are_a_manifest_precondition(self):
        rows = [LOGIN, mark('toggle_keys'), TICK_END]
        captures = {'vanilla': self.capture('vanilla', rows), 'sunrise': self.capture('sunrise', rows)}
        self.assertIn(('toggle_keys', {'toggleSprint': 'true', 'toggleCrouch': 'true'}),
                      harness.option_mismatches(['toggle_keys'], {}))
        self.assertEqual(harness.option_mismatches(['toggle_keys'], {'toggleSprint': 'true', 'toggleCrouch': 'true'}),
                         [])
        with self.assertRaises(harness.Failed):
            harness.compare(captures, ['toggle_keys'], False, None,
                           manifest(scenarios=('toggle_keys',), ticks=(0,)))
        self.assertEqual(harness.compare(captures, ['toggle_keys'], False, None,
                                         manifest(scenarios=('toggle_keys',), ticks=(0,), options={
                                             'toggleSprint': 'true', 'toggleCrouch': 'true'})), [('toggle_keys', [])])

    def test_script_carries_its_scenario_name_as_the_wire_id(self):
        spec = harness.script('walk', harness.SCENARIOS['walk'])
        self.assertEqual((spec['name'], spec['id']), ('walk', 'walk'))

    def test_an_expected_event_must_arrive_inside_its_window(self):
        name = 'tnt_minecart'
        prefix = [LOGIN, mark(name)]
        explosion = row(1, 's2c', 'play', 'explode')
        m = manifest(scenarios=(name,))
        for expected, actions in ((True, [explosion, TICK_END]), (False, [TICK_END, explosion])):
            with self.subTest(inside_window=expected):
                rows = prefix + actions
                captures = {who: self.capture(who, rows) for who in ('vanilla', 'sunrise')}
                [(scenario, problems)] = harness.compare(captures, [name], manifest=m)
                self.assertEqual(scenario, name)
                if expected:
                    self.assertEqual(problems, [])
                else:
                    self.assertEqual(len(problems), 2)
                    self.assertTrue(all('never sent/received s2c explode' in p for p in problems))


class ReplayLifecycleTest(unittest.TestCase):
    def test_closing_a_replay_before_the_client_connects_cancels_and_closes_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            capture = Path(tmp) / 'sunrise.jsonl'
            replay = wire_replay.Replay(types.SimpleNamespace(steps=[]), str(capture))
            replay.start()
            started = time.time()
            replay.close(timeout=5)
            self.assertFalse(replay.is_alive())
            self.assertLess(time.time() - started, 5)
            self.assertFalse(capture.exists())


if __name__ == '__main__':
    unittest.main()
