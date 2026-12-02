import copy
import runpy
import unittest
from pathlib import Path

validate = runpy.run_path(str(Path(__file__).with_name('report-stream-send.py')))['validate_cohort']


class CohortTests(unittest.TestCase):
    def setUp(self):
        self.index = [{'label': 'a', 'started_unix': 1, 'ended_unix': 2, 'workload': 'shared', 'group': 'baseline', 'tracing': 'detail'},
                      {'label': 'b', 'started_unix': 3, 'ended_unix': 4, 'workload': 'shared', 'group': 'baseline', 'tracing': 'off'}]
        receipt = {'passed': True, 'runtime_cleanup': True, 'production_unchanged': True, 'elapsed_seconds': 30,
                   'configured_cpu_count': 2, 'configured_memory_mib': 4096, 'service_archive_sha256': 'archive',
                   'sha256': {'host': 'host', 'guest': 'guest'}, 'startup_timings': [], 'startup_profiles': [],
                   'startup_comparison': {'measurement': 'creation-only', 'cache_state': 'cold', 'images': [{'id': 'image'}]}}
        self.receipts = [copy.deepcopy(receipt), copy.deepcopy(receipt)]

    def test_same_binary_control(self):
        validate(self.index, self.receipts)
        self.receipts[1]['sha256']['host'] = 'different'
        with self.assertRaisesRegex(ValueError, 'same-binary'):
            validate(self.index, self.receipts)

    def test_overlap_and_failed_cleanup_rejected(self):
        self.index[1]['started_unix'] = 1.5
        with self.assertRaisesRegex(ValueError, 'overlapped'):
            validate(self.index, self.receipts)
        self.index[1]['started_unix'] = 3
        self.receipts[1]['runtime_cleanup'] = False
        with self.assertRaisesRegex(ValueError, 'failed fixture'):
            validate(self.index, self.receipts)

    def test_image_change_rejected(self):
        self.receipts[1]['startup_comparison']['images'][0]['id'] = 'other'
        with self.assertRaisesRegex(ValueError, 'identity differs'):
            validate(self.index, self.receipts)

    def test_trace_off_really_off(self):
        self.receipts[1]['startup_profiles'] = [{}]
        with self.assertRaisesRegex(ValueError, 'emitted records'):
            validate(self.index, self.receipts)


if __name__ == '__main__':
    unittest.main()
