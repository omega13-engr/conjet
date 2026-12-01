import copy
import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "detail", Path(__file__).with_name("analyze-startup-profile.py")
)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


def fixture():
    records = []
    for domain in ("host", "guest"):
        metadata = {
            "version": 1,
            "clock": "os_monotonic",
            "request": domain,
            "dropped": 0,
            "stack_errors": 0,
            "device_sample_errors": 0,
            "outcome": "ok",
            "emitted": 1,
        }
        row = {
            "id": 1,
            "parent": 0,
            "kind": "span",
            "stage": "work",
            "start_ns": 10,
            "end_ns": 20,
            "elapsed_ns": 10,
            "cpu_ns": 4,
            "count": 1,
            "bytes": 5,
            "items": 0,
            "failed": 0,
            "device_before": {"vda": [0] * 11} if domain == "guest" else None,
            "device_after": {"vda": [0] * 8 + [2, 0, 0]} if domain == "guest" else None,
        }
        records.append(
            {
                "domain": domain,
                "profile": {"metadata": metadata, "page": 0, "pages": 1, "rows": [row]},
            }
        )
    records.append(
        {
            "domain": "guest_link",
            "profile": {"summary": {"request": "guest", "lost": False, "pages": 1}},
        }
    )
    for record in records:
        record["host_parent"] = 1
    return {
        "passed": True,
        "runtime_cleanup": True,
        "production_unchanged": True,
        "startup_trace_mode": "detail",
        "startup_profiles": records,
        "startup_timings": [{"clock": "host_monotonic", "span_id": 1}],
        "startup_trace_footers": [
            {
                "process": 1,
                "attempted": 4,
                "emitted": 4,
                "dropped": 0,
                "write_errors": 0,
            }
        ],
    }


class ProfileTests(unittest.TestCase):
    def test_complete(self):
        result = m.analyze(fixture())
        self.assertEqual(result["requests"], 2)
        self.assertEqual(result["observed_outstanding_max"], {"vda": 2})

    def test_loss(self):
        for field in ("dropped", "write_errors"):
            data = fixture()
            data["startup_trace_footers"][0][field] = 1
            with self.assertRaises(ValueError):
                m.analyze(data)

    def test_page_or_parent_loss(self):
        for mutate in (
            lambda p: p.update(pages=2),
            lambda p: p["rows"][0].update(parent=9),
            lambda p: p["metadata"].update(dropped=1),
        ):
            data = fixture()
            mutate(data["startup_profiles"][1]["profile"])
            with self.assertRaises(ValueError):
                m.analyze(data)

    def test_missing_link(self):
        data = fixture()
        data["startup_profiles"][-1]["profile"]["summary"]["request"] = "absent"
        with self.assertRaises(ValueError):
            m.analyze(data)

    def test_aggregate_envelope_not_elapsed(self):
        data = fixture()
        row = data["startup_profiles"][1]["profile"]["rows"][0]
        row.update(kind="aggregate", end_ns=1000, elapsed_ns=10)
        result = m.analyze(data)
        self.assertEqual(result["stages"]["guest/aggregate/work"]["elapsed_ns"], 10)

    def test_duplicate_page(self):
        data = fixture()
        data["startup_profiles"].append(copy.deepcopy(data["startup_profiles"][1]))
        data["startup_trace_footers"][0].update(attempted=5, emitted=5)
        with self.assertRaises(ValueError):
            m.analyze(data)


if __name__ == "__main__":
    unittest.main()
