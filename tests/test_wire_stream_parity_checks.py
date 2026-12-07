"""The wire-stream harness's verdicts and its required-pack check (tools/test_wire_stream_parity.py)."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import test_wire_stream_parity as harness  # noqa: E402

UUID = 'aa' * 16
PUSH = ('s2c', 'resource_pack_push', UUID, None)


def answer(action, uuid=UUID):
    return ('c2s', 'resource_pack', uuid, action)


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


if __name__ == '__main__':
    unittest.main()
