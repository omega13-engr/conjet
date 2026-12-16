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

    def test_streaming_is_not_reported_as_zero_decode_time(self):
        def span(stage):
            return {
                "clock": "host_monotonic",
                "stage": stage,
                "start_ns": 0,
                "elapsed_ns": 500_000_000,
                "container_id": "id",
            }

        data = {
            "passed": True,
            "production_unchanged": True,
            "runtime_cleanup": True,
            "startup_comparison": {
                "image_load_seconds": 1,
                "samples": [
                    {
                        "scenario": "first-use",
                        "compose_seconds": 1,
                        "create_seconds": 1,
                        "events": [{"id": "id", "Action": "create"}],
                    }
                ],
            },
            "startup_timings": [
                span("create_total"),
                span("layer_receipt_publication"),
                span("layer_stream_validation"),
            ],
        }
        streamed = m.analyze(data)
        self.assertEqual(
            streamed["import_stream_validation_inside_receipt_seconds"], 0.5
        )
        self.assertIsNone(streamed["import_decode_inside_receipt_seconds"])
        data["startup_timings"][-1] = span("layer_decompression_diffid")
        legacy = m.analyze(data)
        self.assertEqual(legacy["import_decode_inside_receipt_seconds"], 0.5)
        self.assertIsNone(legacy["import_stream_validation_inside_receipt_seconds"])
        self.assertIsNone(m.complete_median([None, 0.5]))
        self.assertEqual(m.complete_median([0.5, 0.7]), 0.6)

    def test_invalid_receipt_rejected(self):
        with self.assertRaises(ValueError):
            m.analyze({"passed": False})


if __name__ == "__main__":
    unittest.main()
