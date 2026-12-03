import subprocess
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from compatibility.layer_recovery import exercise, exercise_syscalls, observe_idle


class RecoveryFixtureTests(unittest.TestCase):
    def test_failed_import_does_not_mask_error_with_absent_volume_cleanup(self):
        calls, report = [], {}

        def docker(label, *args, **kwargs):
            calls.append(label)
            if label == 'syscall-load':
                raise RuntimeError('archive import failed')
            if label == 'syscall-remove-volume':
                self.fail('volume was never created')
            return SimpleNamespace(stdout='')

        with self.assertRaisesRegex(RuntimeError, 'archive import failed'):
            exercise_syscalls(docker, report, '/owned/qa.tar')
        self.assertEqual(calls, ['syscall-load', 'syscall-remove-container'])
        self.assertTrue(report['syscall_faults']['cleanup'])

    def test_running_sync_requires_actual_kernel_observation(self):
        report = {}
        with self.assertRaisesRegex(AssertionError, 'missing observation'):
            exercise_syscalls(lambda *args, **kwargs: SimpleNamespace(stdout='1 passed; 0 failed'),
                              report, '/owned/qa.tar', running_sync=True)
        self.assertFalse(report['syscall_faults']['passed'])
        self.assertTrue(report['syscall_faults']['cleanup'])

    def test_syscall_failure_retains_failure_and_cleans_owned_resources(self):
        calls, report = [], {}

        def docker(label, *args, **kwargs):
            calls.append(label)
            if label == 'syscall-faults':
                raise RuntimeError('ptrace rejected')
            return SimpleNamespace(stdout='')

        with self.assertRaisesRegex(RuntimeError, 'ptrace rejected'):
            exercise_syscalls(docker, report, '/owned/qa.tar')
        self.assertFalse(report['syscall_faults']['passed'])
        self.assertTrue(report['syscall_faults']['cleanup'])
        self.assertFalse(report['syscall_faults']['interrupted_inside_sync'])
        self.assertEqual(calls[-2:], ['syscall-remove-container', 'syscall-remove-volume'])

    def test_failed_storage_check_still_removes_owned_container_and_volume(self):
        calls, report = [], {}

        def docker(label, *args, **kwargs):
            calls.append(label)
            if label == 'recovery-real_enospc_rolls_back_and_recovers':
                raise RuntimeError('actual storage assertion failed')
            return SimpleNamespace(stdout='')

        with self.assertRaisesRegex(RuntimeError, 'storage assertion'):
            exercise(docker, lambda: self.fail('must not restart after failure'), report, '/owned/qa.tar')
        self.assertEqual(calls[-2:], ['recovery-remove-container', 'recovery-remove-volume'])
        self.assertFalse(report['layer_storage_recovery']['cases'][0]['passed'])
        self.assertTrue(report['layer_storage_recovery']['cleanup'])

    def test_empty_test_selection_cannot_qualify(self):
        report = {}
        with self.assertRaisesRegex(AssertionError, 'exactly one test'):
            exercise(lambda *args, **kwargs: SimpleNamespace(stdout='0 passed; 0 failed'),
                     lambda: self.fail('empty selection cannot restart'), report, '/owned/qa.tar')
        self.assertTrue(report['layer_storage_recovery']['cleanup'])

    def test_command_timeout_is_reported_even_before_wall_limit(self):
        report = {}
        def docker(label, *args, **kwargs):
            if label == 'recovery-real_enospc_rolls_back_and_recovers':
                raise subprocess.TimeoutExpired('owned-docker', 13)
            return SimpleNamespace(stdout='')
        with self.assertRaises(subprocess.TimeoutExpired):
            exercise(docker, lambda: self.fail('must not restart'), report, '/owned/qa.tar')
        self.assertTrue(report['layer_storage_recovery']['cases'][0]['timeout'])
        self.assertTrue(report['layer_storage_recovery']['cleanup'])

    def test_idle_requires_safe_ledger_and_hard_reclamation(self):
        result = {}
        metrics = {'target_mib': 448, 'configured_mib': 4096,
                   'target_pages': 100,
                   'memory_ledger': {'ok': True, 'discarded_hard_zero_bytes': 4096},
                   'balloon': {'reclaim_failures': 0, 'actual_pages': 100}}
        with (patch('compatibility.layer_recovery.native_memory', return_value=metrics),
              patch('compatibility.layer_recovery.time.sleep'),
              patch('compatibility.layer_recovery.process_usage', return_value={'physical_footprint_bytes': 8192})):
            observe_idle(('/Volumes/ExternalSSD/dev_workspace/tmp/owned', 42), result)
        self.assertTrue(result['idle_reclaim']['passed'])
        metrics['memory_ledger']['ok'] = False
        with (patch('compatibility.layer_recovery.native_memory', return_value=metrics),
              patch('compatibility.layer_recovery.process_usage', return_value={}),
              self.assertRaisesRegex(AssertionError, 'ownership accounting')):
            observe_idle(('/Volumes/ExternalSSD/dev_workspace/tmp/owned', 42), result)
        self.assertFalse(result['idle_reclaim']['passed'])

    def test_reduced_target_alone_does_not_qualify_reclamation(self):
        pending = {'target_mib': 448, 'configured_mib': 4096, 'target_pages': 100,
                   'memory_ledger': {'ok': True, 'discarded_hard_zero_bytes': 4096},
                   'balloon': {'reclaim_failures': 0, 'actual_pages': 25}}
        complete = {**pending, 'balloon': {'reclaim_failures': 0, 'actual_pages': 100}}
        result = {}
        with (patch('compatibility.layer_recovery.native_memory',
                    side_effect=[pending, pending, complete, complete, complete]),
              patch('compatibility.layer_recovery.process_usage', return_value={}),
              patch('compatibility.layer_recovery.time.sleep')):
            observe_idle(('/Volumes/ExternalSSD/dev_workspace/tmp/owned', 42), result)
        self.assertEqual(len(result['idle_reclaim']['samples']), 4)
        self.assertEqual(result['idle_reclaim']['converged_samples'], 3)

    def test_idle_observation_budget_is_bounded_before_sampling(self):
        for seconds in (0, 121):
            with self.assertRaisesRegex(ValueError, 'between 1 and 120'):
                observe_idle(('/owned', 42), {}, seconds=seconds)

    def test_idle_timeout_remains_failure_after_independent_reboot_check(self):
        report, calls = {}, []
        def docker(label, *args, **kwargs):
            calls.append(label)
            return SimpleNamespace(stdout='1 passed; 0 failed')
        with (patch('compatibility.layer_recovery.observe_idle', side_effect=TimeoutError('idle gate')),
              self.assertRaisesRegex(TimeoutError, 'idle gate')):
            exercise(docker, lambda: calls.append('restart'), report, '/owned/qa.tar', ('/owned', 42))
        self.assertIn('restart', calls)
        self.assertIn('recovery-published_content_survives_vm_restart', calls)
        self.assertTrue(report['layer_storage_recovery']['cleanup'])
        self.assertFalse(report['layer_storage_recovery'].get('passed', False))
