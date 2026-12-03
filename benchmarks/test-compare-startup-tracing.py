import importlib.util
import json
import tempfile
import unittest
from pathlib import Path


def module(name, filename):
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).with_name(filename)
    )
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


m = module("controls", "compare-startup-tracing.py")
f = module("fixtures", "test-analyze-startup-profile.py")


class ControlsTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.paths = []
        for i, mode in enumerate(["off", "detail", "detail", "off", "off", "detail"]):
            data = f.fixture()
            data.update(
                elapsed_seconds=10,
                sha256={"binary": "same"},
                configured_cpu_count=2,
                configured_memory_mib=4096,
                service_archive_sha256="archive",
                startup_trace_mode=mode,
            )
            if mode == "off":
                data.update(
                    startup_profiles=[], startup_trace_footers=[], startup_timings=[]
                )
            value = 2 if mode == "detail" else 1
            data["startup_comparison"] = {
                "samples": [
                    {
                        "scenario": "first-use",
                        "passed": True,
                        "cleanup": True,
                        "oom_killed": [False] * 4,
                        "create_seconds": value,
                        "compose_seconds": value,
                        "load_before": [1, 2, 3],
                        "memory": ["oom_kill 0"],
                    }
                ],
                "image_load_seconds": value,
                "load_to_ready_seconds": 2 * value,
                "host_resources": {"sampling_errors": 0, "cpu_seconds": value},
                "images": ["same"],
            }
            path = Path(self.temp.name) / f"{i}.json"
            path.write_text(json.dumps(data))
            self.paths.append(path)

    def mutate(self, index, field, value):
        data = json.loads(self.paths[index].read_text())
        data[field] = value
        self.paths[index].write_text(json.dumps(data))

    def test_matched_pairs(self):
        workload = m.compare(self.paths)["workloads"][0]
        self.assertEqual(workload["median_paired_delta_seconds"]["combined_seconds"], 2)
        self.assertEqual(
            workload["median_paired_delta_percent"]["combined_seconds"], 100
        )

    def test_binary_mismatch(self):
        self.mutate(2, "sha256", {"binary": "different"})
        with self.assertRaises(ValueError):
            m.compare(self.paths)

    def test_incomplete_pair(self):
        with self.assertRaises(ValueError):
            m.compare(self.paths[:-1])

    def test_bad_order(self):
        with self.assertRaises(ValueError):
            m.compare([self.paths[i] for i in [0, 3, 1, 2, 4, 5]])

    def test_failed_cleanup(self):
        self.mutate(1, "runtime_cleanup", False)
        with self.assertRaises(ValueError):
            m.compare(self.paths)


if __name__ == "__main__":
    unittest.main()
