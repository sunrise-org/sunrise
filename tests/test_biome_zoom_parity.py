import unittest
from tools import test_biome_zoom_parity as zoom


class BiomeZoomCorpusTests(unittest.TestCase):
    def test_seed_coordinate_and_upscaled_chunk_coverage(self):
        fixtures = list(zoom.corpus())
        self.assertEqual(fixtures, list(zoom.corpus()))
        self.assertEqual({f[0] for f in fixtures}, {'s', 'b', 'u'})
        self.assertIn('s -9223372036854775808', fixtures)
        self.assertIn('s 9223372036854775807', fixtures)
        self.assertIn('b 0 -2147483648 0 2147483647', fixtures)
        self.assertIn('b 1 -1 0 1', fixtures)
        chunks = [list(map(int, f.split()[1:])) for f in fixtures if f.startswith('u ')]
        self.assertEqual({(bottom, sections) for _, _, _, bottom, sections, *_ in chunks}, {(-4, 24), (0, 8), (-1, 1)})
        self.assertEqual({count for *_, count, _ in chunks}, {1, 2, 3, 5, 17, 64, 512})
        self.assertEqual({shift for *_, shift in chunks}, {0, 1, 2})
        self.assertEqual(sum(f.startswith('s ') for f in fixtures), 4104)


if __name__ == '__main__':
    unittest.main()
