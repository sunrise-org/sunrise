import copy
import json
from pathlib import Path
import struct
import tempfile
import zlib
import unittest

from tools import route_tapes as rt


FIXTURES = Path(__file__).resolve().parents[1] / 'tools/fixtures/route-tapes'


class TapeTest(unittest.TestCase):
    def setUp(self):
        self.path = FIXTURES / 'mixed-levels.jsonl'
        self.tape = rt.read_tape(self.path)

    def invalid(self, mutate, message):
        tape = copy.deepcopy(self.tape)
        mutate(tape)
        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory) / 'fixture.jsonl'
            fixture.write_text('\n'.join(map(json.dumps, [tape.header, *tape.rows])))
            with self.assertRaisesRegex(ValueError, message):
                rt.read_tape(fixture)

    def test_checked_in_tapes(self):
        self.assertEqual(len(self.tape.header['players']), 50)
        end = rt.read_tape(FIXTURES / 'end-arrival.jsonl')
        self.assertEqual(len(end.rows), 1)

    def test_invalid_rows(self):
        for key, value, message in [
            ('tick', self.tape.header['final'] + 1, 'out-of-window'),
            ('op', 'invalid', 'unknown operation'),
            ('label', self.tape.rows[0]['label'], 'duplicate'),
            ('actor', '@a', 'ambiguous target'),
            ('barrier', {}, 'expected fields'),
        ]:
            with self.subTest(key=key):
                self.invalid(lambda tape: tape.rows[1].update({key: value}), message)

    def test_reversed_rows(self):
        self.invalid(lambda tape: tape.rows.reverse(), 'reversed')

    def test_ambiguous_occurrence(self):
        self.invalid(lambda tape: tape.header['players'].append(tape.header['players'][0]), 'ambiguous')

    def test_controls_leave_positive_expectations(self):
        for control in ['zero', 'suppress', 'repeat-input', 'skip-transfer']:
            self.assertEqual(rt.variant(self.tape, control).header['expected'], self.tape.header['expected'])
        self.assertEqual(rt.variant(self.tape, 'frozen').header['final'], self.tape.header['final'] + 5)


class LedgerTest(unittest.TestCase):
    def setUp(self):
        self.row = {'op': 'switch', 'tick': 1, 'label': 'one', 'actor': 'Actor', 'occurrence': 1}
        self.expected = {'switch': dict(issued=1, admitted=1, completed=1, refused=0)}
        self.ledger = rt.Ledger(self.expected)

    def test_exact_and_repeated(self):
        self.ledger.issue(self.row)
        self.ledger.record('one', 'admitted', 1)
        self.ledger.record('one', 'completed', 2)
        self.ledger.finish()
        with self.assertRaisesRegex(ValueError, 'repeated'):
            self.ledger.issue(self.row)
        with self.assertRaisesRegex(ValueError, 'invalid completed'):
            self.ledger.record('one', 'completed', 2)

    def test_pending_zero_and_refused(self):
        with self.assertRaisesRegex(ValueError, 'wrong counts'):
            self.ledger.finish()
        self.ledger.issue(self.row)
        with self.assertRaisesRegex(ValueError, 'pending'):
            self.ledger.finish()
        with self.assertRaisesRegex(ValueError, 'invalid completed'):
            self.ledger.record('one', 'completed', 1)
        self.ledger.record('one', 'refused', 'fixture rejection')
        with self.assertRaisesRegex(ValueError, 'wrong counts'):
            self.ledger.finish()


class ComparisonTest(unittest.TestCase):
    def test_server_fields_belong_to_tick_not_emitter(self):
        a = {(1, 'nether'): {'server_thrown_eyes': '-'}, (1, 'end'): {'server_thrown_eyes': '0:hash'}}
        b = {(1, 'end'): {'server_thrown_eyes': '-'}, (1, 'nether'): {'server_thrown_eyes': '0:hash'}}
        self.assertEqual(rt.digest_fields(a), rt.digest_fields(b))

    def test_saved_records_and_framing_report_separately(self):
        a = {'r.0.0.mca': {'bytes': 'a', 'records': {'0,0': '1', '0,1': '2'}}}
        b = {'r.0.0.mca': {'bytes': 'b', 'records': {'0,0': '1', '0,1': '2'}}}
        self.assertEqual(rt.saved_differences(a, b)['r.0.0.mca']['change'], 'region_framing')
        b['r.0.0.mca']['records'] = {'0,0': '2', '1,1': '3'}
        self.assertEqual(rt.saved_differences(a, b)['r.0.0.mca']['records'],
                         {'0,0': 'payload', '0,1': 'only_left', '1,1': 'only_right'})

    def test_saved_index_decodes_absolute_region_records(self):
        with tempfile.TemporaryDirectory() as directory:
            world = Path(directory)
            region = world / 'region'
            region.mkdir()
            record = b'\x0a\0\0\0'
            compressed = zlib.compress(record)
            header = bytearray(8192)
            header[0:4] = b'\0\0\x02\x01'
            (region / 'r.-1.1.mca').write_bytes(header + struct.pack('>IB', len(compressed) + 1, 2) + compressed)
            index = rt.saved_files(world)
            self.assertEqual(rt.terrain_keys(index), {('region/r.-1.1.mca', '-32,32')})

    def test_advancement_metadata_keeps_every_other_byte(self):
        a = b'{"root":{"criteria":{"entered":"2026-11-30 23:00:00 +0000"},"done":true}}'
        b = a.replace(b'23:00:00', b'23:10:00')
        self.assertEqual(rt.advancement_content(a), rt.advancement_content(b))
        self.assertNotEqual(rt.advancement_content(a), rt.advancement_content(b.replace(b'true', b'false')))


if __name__ == '__main__':
    unittest.main()
