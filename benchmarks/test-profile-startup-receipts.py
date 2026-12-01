import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "profiler", Path(__file__).with_name("profile-startup-receipts.py")
)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


class IntervalTests(unittest.TestCase):
    def test_nested_is_not_additive(self):
        self.assertEqual(m.duration([(0, 10), (2, 5)]), 10)

    def test_parallel_intervals(self):
        self.assertEqual(m.duration([(0, 5), (3, 9), (12, 14)]), 11)

    def test_clipped_coverage(self):
        self.assertEqual(m.overlap([(0, 10), (20, 30)], [(3, 25)]), 12)

    def test_empty(self):
        self.assertEqual(m.duration([]), 0)

    def test_negative_rejected(self):
        with self.assertRaises(ValueError):
            m.duration([(5, 4)])

    def test_invalid_receipt_rejected(self):
        with self.assertRaises(ValueError):
            m.analyze({"passed": False})


if __name__ == "__main__":
    unittest.main()
