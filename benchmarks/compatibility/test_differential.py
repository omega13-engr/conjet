"""Verify the matrix gate independently of an installed engine."""

import copy
import signal
import subprocess
import sys
import time
import unittest
from unittest.mock import patch

import run


class DifferentialTests(unittest.TestCase):
    def setUp(self):
        self.case, = run.selection('DC-001')
        self.enterContext(patch.object(run, 'selection', return_value=[self.case]))
        engine = 'a' * 64
        kernel = 'b' * 64
        row = {'passed': True, 'cleanup': True, 'observation': {'status': 200},
               'fixture_sha256': run.case_hash(self.case),
               'wall_budget_seconds': 60, 'elapsed_seconds': 1}
        lane = {'profile': 'all', 'matrix_sha256': run.sha256(run.MATRIX),
                'harness_sha256': run.runner_hashes(), 'endpoint_verified_after': True,
                'cases': {self.case['id']: row}}
        self.candidate = {
            'identity': {'endpoint': {'path': '/private/conjet.sock', 'peer_sha256': engine},
                         'version': {'platform': 'Conjet Native OCI', 'Arch': 'arm64', 'Os': 'linux'}},
            'compatibility': lane, 'runtime_cleanup': True, 'production_unchanged': True, 'passed': True,
            'app_executable_sha256': engine,
            'sha256': {'Conjet Core': engine, 'conjet-launchd-linux-arm64': engine},
            'native_artifacts': {'NativeCore/Image': kernel},
        }
        self.reference = {
            'identity': {'endpoint': {'path': '/private/reference.sock', 'peer_sha256': 'c' * 64},
                         'version': {'platform': 'Docker Engine - Community', 'Arch': 'arm64',
                                     'Os': 'linux'}},
            'compatibility': copy.deepcopy(lane), 'kernel_sha256': kernel, 'engine_sha256': engine,
            'passed': True,
            'cleanup': {'vm_removed': True, 'children_reaped': True, 'production_unchanged': True},
        }

    def compare(self):
        return run.compare('all', self.candidate, self.reference)

    def row(self):
        return self.reference['compatibility']['cases'][self.case['id']]

    def test_matching_observations_pass(self):
        self.assertTrue(self.compare()['passed'])

    def test_mismatch_fails_even_when_both_lanes_pass(self):
        self.row()['observation']['status'] = 204
        self.assertFalse(self.compare()['passed'])

    def test_json_booleans_and_numbers_do_not_compare_as_equal(self):
        self.candidate['compatibility']['cases'][self.case['id']]['observation'] = {'value': True}
        self.row()['observation'] = {'value': 1}
        self.assertFalse(self.compare()['passed'])

    def test_missing_case_is_rejected(self):
        self.reference['compatibility']['cases'].clear()
        with self.assertRaisesRegex(ValueError, 'missing or mismatched'):
            self.compare()

    def test_changed_fixture_is_rejected(self):
        self.row()['fixture_sha256'] = 'a' * 64
        with self.assertRaisesRegex(ValueError, 'fixture identity changed'):
            self.compare()

    def test_wrong_endpoint_is_rejected(self):
        self.reference['identity']['endpoint'] = self.candidate['identity']['endpoint']
        with self.assertRaisesRegex(ValueError, 'distinct Conjet and full Docker Engine'):
            self.compare()

    def test_mismatched_candidate_artifact_is_rejected(self):
        self.candidate['sha256']['Conjet Core'] = 'e' * 64
        with self.assertRaisesRegex(ValueError, 'artifact identity'):
            self.compare()

    def test_missing_launcher_cleanup_is_rejected(self):
        self.reference['cleanup'].pop('children_reaped')
        with self.assertRaisesRegex(ValueError, 'cleanup evidence'):
            self.compare()

    def test_failed_launcher_cannot_become_a_pass(self):
        self.reference['passed'] = False
        self.assertFalse(self.compare()['passed'])

    def test_pass_requires_an_observation_and_per_case_cleanup(self):
        for data in ({'observation': None}, {'cleanup': False}):
            with self.subTest(data=data), patch.dict(self.row(), data):
                self.assertFalse(self.compare()['passed'])

    def test_over_budget_or_unmeasured_receipt_cannot_pass(self):
        for data in ({'elapsed_seconds': 61}, {'elapsed_seconds': None},
                     {'wall_budget_seconds': 301}, {'timed_out': True}):
            with self.subTest(data=data), patch.dict(self.row(), data):
                self.assertFalse(self.compare()['passed'])


class LaneCaseTests(unittest.TestCase):
    def execute_fixture(self, run_test, *, timeout=1, before=(), after=()):
        fixture = unittest.FunctionTestCase(run_test)
        with patch.object(run.CaseSession, 'resources', side_effect=[before, after]):
            return run.execute_case(fixture, None, timeout)

    def test_restart_cleanup_only_allows_default_bridge_id_to_change(self):
        bridge = {'Name': 'bridge', 'Driver': 'bridge', 'Scope': 'local', 'Internal': False}
        custom = {**bridge, 'Name': 'fixture-net'}
        first = {'networks': [('before', bridge), ('custom', custom)]}
        second = {'networks': [('after', bridge), ('custom', custom)]}
        self.assertEqual(run.ignore_engine_bridge_recreation(first), run.ignore_engine_bridge_recreation(second))
        for changed in ({'networks': [('after', {**bridge, 'Internal': True}), ('custom', custom)]},
                        {'networks': [('after', bridge), ('other', custom)]}):
            self.assertNotEqual(run.ignore_engine_bridge_recreation(first),
                                run.ignore_engine_bridge_recreation(changed))

    def test_timeout_records_failure_and_checks_cleanup(self):
        row = self.execute_fixture(lambda: time.sleep(1), timeout=0.15)
        self.assertFalse(row['passed'])
        self.assertTrue(row['cleanup'])
        self.assertIn('deadline exceeded', row['details']['errors'][0])

    def test_setup_timeout_aborts_owned_lane(self):
        def stuck():
            time.sleep(1)

        calls = []
        with patch.object(run.CaseSession, 'resources', side_effect=stuck):
            row = run.execute_case(unittest.FunctionTestCase(lambda: self.fail('case unexpectedly ran')),
                                   None, 0.1, abort_lane=lambda: calls.append('reaped'))
        self.assertTrue(row['timed_out'])
        self.assertEqual(row['timeout_phase'], 'setup')
        self.assertEqual(calls, ['reaped'])
        self.assertFalse(row['passed'])

    def test_inventory_has_a_deadline_and_reserves_owned_teardown(self):
        calls = []

        def inventory():
            if calls:
                time.sleep(1)
            calls.append('baseline')
            return ()

        with patch.object(run.CaseSession, 'resources', side_effect=inventory):
            row = run.execute_case(unittest.FunctionTestCase(lambda: None), None, 0.1,
                                   abort_lane=lambda: {'reaped': True})
        self.assertEqual(row['timeout_phase'], 'inventory cleanup')
        self.assertFalse(row['cleanup'])
        self.assertEqual(row['owned_teardown'], {'reaped': True})
        self.assertLess(row['elapsed_seconds'], 0.25)

    def test_owned_teardown_cannot_run_past_the_wall_budget(self):
        with patch.object(run.CaseSession, 'resources', side_effect=[(), ('leak',)]):
            row = run.execute_case(unittest.FunctionTestCase(lambda: None), None, 0.1,
                                   abort_lane=lambda: time.sleep(1))
        self.assertEqual(row['timeout_phase'], 'owned lane teardown')
        self.assertTrue(row['timed_out'])
        self.assertFalse(row['passed'])
        self.assertIn('deadline exceeded', row['owned_teardown_error'])
        self.assertLess(row['elapsed_seconds'], 0.25)

    def test_case_cannot_raise_its_wall_budget(self):
        with self.assertRaisesRegex(ValueError, 'at most 300 seconds'):
            self.execute_fixture(lambda: None, timeout=301)

    def test_operation_budget_preserves_a_new_case_cleanup_deadline(self):
        original = run._case_deadline.set(time.monotonic() + 0.5)
        session = run.CaseSession(None)
        try:
            with session.operation_budget(0.3):
                self.assertLessEqual(run.remaining_case_timeout(1), 0.3)
                run._case_deadline.set(time.monotonic() + 5)
            self.assertEqual(run.remaining_case_timeout(1), 1)
        finally:
            run._case_deadline.reset(original)

    def test_host_progress_observes_both_streams_and_preserves_termination(self):
        snapshots = []
        result = run.CaseSession(None).run_host(
            [sys.executable, '-B', '-c', 'import os, sys; os.write(1, b"one"); os.write(2, b"two"); sys.exit(7)'],
            timeout=2, text=True, progress=lambda data: snapshots.append(bytes(data)))
        self.assertEqual(result.returncode, 7)
        self.assertEqual(result.stdout, 'onetwo')
        self.assertEqual(snapshots[-1], b'onetwo')

    def test_host_progress_timeout_reaps_the_owned_process(self):
        with (patch.object(run.subprocess, 'Popen') as spawn,
              patch.object(run.os, 'killpg') as kill_group,
              patch.object(run.select, 'select', return_value=([], [], []))):
            child = spawn.return_value
            child.pid = 75
            with self.assertRaisesRegex(TimeoutError, 'progress deadline'):
                run.CaseSession(None).run_host(['owned'], timeout=1, text=True, progress=bytes)
            kill_group.assert_called_once_with(75, signal.SIGKILL)
            child.wait.assert_called_once()

    def test_canceling_host_command_signals_only_its_process_group(self):
        session = run.CaseSession(None)
        with (patch.object(run.subprocess, 'Popen') as spawn,
              patch.object(run.os, 'killpg') as kill_group):
            child = spawn.return_value
            child.pid = 75
            child.communicate.side_effect = subprocess.TimeoutExpired(['owned'], 1)
            with self.assertRaises(subprocess.TimeoutExpired):
                session.run_host(['owned'], timeout=1)
            self.assertTrue(spawn.call_args.kwargs['start_new_session'])
            kill_group.assert_called_once_with(75, signal.SIGKILL)
            child.wait.assert_called_once()

    def test_deadline_delivered_after_host_spawn_reaps_the_owned_process(self):
        session = run.CaseSession(None)
        with (patch.object(run.signal, 'pthread_sigmask',
                           side_effect=[set(), TimeoutError('case deadline')]),
              patch.object(run.subprocess, 'Popen') as spawn,
              patch.object(run.os, 'killpg') as kill_group):
            child = spawn.return_value
            child.pid = 75
            with self.assertRaisesRegex(TimeoutError, 'case deadline'):
                session.run_host(['owned'], timeout=1)
            child.communicate.assert_not_called()
            kill_group.assert_called_once_with(75, signal.SIGKILL)
            child.wait.assert_called_once()

    def test_preparation_timeout_reserves_time_for_owned_cleanup(self):
        cleanup = []
        with self.assertRaisesRegex(TimeoutError, 'preparation deadline'):
            with run.preparation_deadline(0.2, cleanup_reserve=0.09):
                try:
                    time.sleep(1)
                finally:
                    cleanup.append(run.remaining_case_timeout(1))
        self.assertGreater(cleanup[0], 0)

    def test_entering_cleanup_replaces_the_work_alarm(self):
        with run.preparation_deadline(0.5, cleanup_reserve=0.4) as enter_cleanup:
            enter_cleanup()
            time.sleep(0.15)
            self.assertGreater(run.remaining_case_timeout(1), 0)

    def test_case_restores_the_cold_launcher_alarm(self):
        with run.preparation_deadline(8, cleanup_reserve=3):
            before, _ = signal.getitimer(signal.ITIMER_REAL)
            self.execute_fixture(lambda: None)
            after, _ = signal.getitimer(signal.ITIMER_REAL)
            self.assertGreater(after, 0)
            self.assertLessEqual(after, before)

    def test_preparation_is_charged_against_case_budget(self):
        with patch.object(run.CaseSession, 'resources', side_effect=[(), ()]):
            row = run.execute_case(unittest.FunctionTestCase(lambda: time.sleep(1)),
                                   None, 0.21, setup_seconds=0.13)
        self.assertTrue(row['timed_out'])
        self.assertEqual(row['preparation_seconds'], 0.13)
        self.assertLess(row['elapsed_seconds'], 0.28)
        self.assertFalse(row['passed'])

    def test_interruption_records_failure_and_checks_cleanup(self):
        def interrupt():
            raise KeyboardInterrupt('fixture')

        row = self.execute_fixture(interrupt)
        self.assertFalse(row['passed'])
        self.assertTrue(row['interrupted'])
        self.assertTrue(row['cleanup'])

    def test_skip_and_missing_observation_fail(self):
        def skip():
            raise unittest.SkipTest('fixture')

        self.assertFalse(self.execute_fixture(skip)['passed'])
        self.assertFalse(self.execute_fixture(lambda: None)['passed'])

    def test_unsettled_resources_fail_cleanup(self):
        row = self.execute_fixture(lambda: None, before=('original',), after=('original', 'leaked'))
        self.assertFalse(row['cleanup'])
        self.assertIn('leaked', row['resources']['after'])


if __name__ == '__main__':
    unittest.main()
