import json
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

from compatibility.startup_resources import (
    cpu_seconds,
    footprint_sum,
    memory_rows,
    native_memory,
    owned_rows,
)


class StartupResourceTests(unittest.TestCase):
    def test_cpu_clock_includes_days_and_subsecond_precision(self):
        self.assertAlmostEqual(cpu_seconds('2-03:04:05.25'), 183845.25)
        self.assertAlmostEqual(cpu_seconds('01:02.50'), 62.5)

    def test_process_tree_excludes_unrelated_and_tracks_nested_children(self):
        rows = owned_rows('10 1 100 00:01.00\n12 11 30 00:00.25\n'
                          '11 10 50 00:00.50\n99 1 9000 01:00.00\n', 10)
        self.assertEqual(set(rows), {10, 11, 12})
        self.assertEqual(sum(value[0] for value in rows.values()), 180 * 1024)
        self.assertEqual(sum(value[1] for value in rows.values()), 1.75)

    def test_separate_vm_root_does_not_include_other_launchd_services(self):
        rows = owned_rows('10 1 100 00:01.00\n11 10 50 00:00.50\n'
                          '20 1 1000 00:03.00\n99 1 9000 01:00.00\n', [10, 20])
        self.assertEqual(set(rows), {10, 11, 20})
        self.assertEqual(sum(value[0] for value in rows.values()), 1150 * 1024)


class MemoryAttributionTests(unittest.TestCase):
    def test_disappeared_process_is_unknown_not_zero(self):
        def usage(pid):
            if pid == 11:
                raise ProcessLookupError(3, 'gone')
            return {'physical_footprint_bytes': 120, 'rusage_resident_bytes': 100,
                    'process_start_abstime': 42}
        rows = memory_rows({10: (100, 1), 11: (30, 0.2)}, {10: 'runtime', 11: 'helper'}, usage)
        self.assertEqual(rows[0]['physical_footprint_bytes'], 120)
        self.assertIsNone(rows[1]['physical_footprint_bytes'])
        self.assertIsNone(footprint_sum(rows))
        self.assertEqual(sum(row['rss_bytes'] for row in rows), 130)

    def test_complete_snapshot_sums_only_observed_processes(self):
        rows = memory_rows({10: (100, 1), 12: (50, 0.2)}, {10: 'daemon', 12: 'core'},
                           lambda pid: {'physical_footprint_bytes': pid * 10,
                                        'rusage_resident_bytes': 0, 'process_start_abstime': pid})
        self.assertEqual(footprint_sum(rows), 220)
        self.assertIsNone(footprint_sum([]))
        self.assertEqual([row['command'] for row in rows], ['daemon', 'core'])


class NativeMemoryProbeTests(unittest.TestCase):
    def channel(self, pid, chunks):
        channel = MagicMock()
        channel.__enter__.return_value = channel
        channel.getsockopt.return_value = pid
        channel.recv.side_effect = chunks
        return channel

    def test_fragmented_metrics_from_owned_peer(self):
        payload = json.dumps({'ok': True, 'host_memory': {'compressed_bytes': 17},
                              'configured_mib': 4096, 'target_mib': 512}).encode() + b'\n'
        channel = self.channel(42, [payload[:10], payload[10:]])
        with patch('compatibility.startup_resources.socket.socket', return_value=channel):
            result = native_memory((Path('/owned/session'), 42))
        self.assertEqual(result['host_memory']['compressed_bytes'], 17)
        channel.sendall.assert_called_once_with(b'{"command":"metrics"}\n')

    def test_changed_peer_is_rejected_before_request(self):
        channel = self.channel(99, [])
        with (patch('compatibility.startup_resources.socket.socket', return_value=channel),
              self.assertRaisesRegex(RuntimeError, 'peer changed')):
            native_memory((Path('/owned/session'), 42))
        channel.sendall.assert_not_called()

    def test_truncated_response_is_unknown(self):
        channel = self.channel(42, [b'{', b''])
        with (patch('compatibility.startup_resources.socket.socket', return_value=channel),
              self.assertRaisesRegex(ValueError, 'incomplete')):
            native_memory((Path('/owned/session'), 42))
