"""Fast tests for inventory integrity and fail-closed result accounting."""
import copy
import json
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
RUNNER = runpy.run_path(str(HERE / 'run.py'))
MATRIX = json.loads((HERE / 'matrix.json').read_text())


class InventoryTests(unittest.TestCase):
    def test_every_contract_maps_to_a_test(self):
        RUNNER['validate'](MATRIX)

    def test_unified_runner_accounts_for_every_contract(self):
        with patch.object(sys, 'path', [str(HERE.parent), *sys.path]):
            runner = runpy.run_path(str(HERE.parent / 'docker-compatibility.py'))
        native = runner['native_cold']
        contracts = {case['id'] for case in MATRIX['cases']}
        long_cases = runner['OBSERVATION_SECONDS']
        self.assertEqual(native.NATIVE_CASES, contracts)
        self.assertTrue(long_cases.keys() <= native.NATIVE_CASES)
        timeouts = {c['id']: c.get('timeout_seconds', 15) for c in MATRIX['cases']}
        self.assertEqual(len(runner['MATRIX_TIMEOUT_CASES']), 11)
        for case in contracts:
            budget = runner['case_budget'](case, timeouts)
            self.assertEqual(runner['case_budget'](case, {}), 15)
            self.assertEqual(budget, timeouts[case] if case in runner['MATRIX_TIMEOUT_CASES'] else 15)
            self.assertLessEqual(budget, 300)
        for case, duration in long_cases.items():
            self.assertGreater(duration, native.CASE_WALL_SECONDS)
            self.assertGreater(timeouts[case], duration)
            self.assertIsNone(runner['prerequisite'](case, None, timeouts[case]))
            self.assertIn('exceeds', runner['prerequisite'](case, None))
        self.assertEqual(native.RESTART_CASES, {
            case['id'] for case in MATRIX['cases'] if case.get('required_restarts')
        })
        for case in ('ubuntu-metadata', 'docker-build-metadata', 'compose-build-metadata', 'compose-shared-context'):
            self.assertIn(case, runner['cli_smoke'].CLI_CASES)
            self.assertIsNone(runner['prerequisite'](case, None))
            self.assertEqual(runner['case_budget'](case, timeouts), 15)
        cleanup = runner['cleanup_cli'].CASES
        self.assertTrue(set(cleanup).issubset(runner['cli_smoke'].CLI_CASES))
        self.assertEqual(len(set(cleanup)), len(cleanup))
        with self.assertRaisesRegex(ValueError, 'unregistered'):
            runner['prerequisite']('DC-999', None)

    def test_definition_times_keep_incomplete_and_interleaved_steps_distinct(self):
        with patch.object(sys, 'path', [str(HERE.parent), *sys.path]):
            from compatibility.cli_smoke import definition_times
        progress = (
            '#3 [api internal] load build definition from Dockerfile.worker\n'
            '#4 [web internal] load build definition from Dockerfile\n'
            '#30 DONE 2.1s\n'
            '#4 transferring dockerfile: 806B done\n'
            '#4 DONE 0.0s\n'
        )
        self.assertEqual(definition_times(progress), [('Dockerfile.worker', None), ('Dockerfile', 0.0)])
        self.assertEqual(definition_times(progress + '#3 DONE 5.0s'),
                         [('Dockerfile.worker', 5.0), ('Dockerfile', 0.0)])

    def test_metadata_timing_matches_exact_base_and_step(self):
        with patch.object(sys, 'path', [str(HERE.parent), *sys.path]):
            from compatibility.cli_smoke import metadata_seconds
        progress = (
            '#3 [probe internal] load metadata for docker.io/library/alpine:3.20\n'
            '#4 [internal] load metadata for docker.io/library/ubuntu:24.04@sha256:abc\n'
            '#4 DONE 0.0s\n'
            '#30 DONE 3.4s\n'
        )
        self.assertIsNone(metadata_seconds(progress, 'alpine:3.20'))
        self.assertEqual(metadata_seconds(progress, 'ubuntu:24.04@sha256:abc'), 0.0)
        self.assertIsNone(metadata_seconds(progress, 'ubuntu:24.04'))
        self.assertIsNone(metadata_seconds(progress + '#3 CACHED', 'alpine:3.20'))
        self.assertEqual(metadata_seconds(progress + '#3 DONE 1.2s', 'alpine:3.20'), 1.2)

    def test_shard_selects_only_requested_cases_in_matrix_order(self):
        selected = RUNNER['selection']('DC-034,DC-032')
        self.assertEqual([row['id'] for row in selected], ['DC-032', 'DC-034'])
        for invalid in ('DC-032,DC-032', 'DC-032,DC-999', 'all,DC-032', 'DC-032,'):
            with self.subTest(profile=invalid), self.assertRaisesRegex(ValueError, 'distinct case IDs'):
                RUNNER['selection'](invalid)

    def test_missing_method_rejected(self):
        matrix = copy.deepcopy(MATRIX)
        matrix['cases'][0]['test_name'] = 'test_missing'
        with self.assertRaisesRegex(ValueError, 'missing test method'):
            RUNNER['validate'](matrix)

    def test_duplicate_id_rejected(self):
        matrix = copy.deepcopy(MATRIX)
        matrix['cases'].append(matrix['cases'][0])
        with self.assertRaisesRegex(ValueError, 'duplicate case ID'):
            RUNNER['validate'](matrix)

    def test_path_escape_rejected(self):
        matrix = copy.deepcopy(MATRIX)
        matrix['cases'][0]['test_file'] = '../native-compatibility-gate.py'
        with self.assertRaisesRegex(ValueError, 'escaping'):
            RUNNER['validate'](matrix)

    def test_support_file_escape_rejected(self):
        matrix = copy.deepcopy(MATRIX)
        matrix['cases'][0]['support_files'] = ['../native-compatibility-gate.py']
        with self.assertRaisesRegex(ValueError, 'escaping support file'):
            RUNNER['validate'](matrix)

    def test_explicit_case_timeout_is_bounded(self):
        matrix = copy.deepcopy(MATRIX)
        case = matrix['cases'][0]
        for value in (0, True, 301):
            with self.subTest(timeout=value), self.assertRaisesRegex(ValueError, 'case timeout'):
                case['timeout_seconds'] = value
                RUNNER['validate'](matrix)
        case['timeout_seconds'] = 300
        RUNNER['validate'](matrix)

    def test_skips_and_expected_failures_block_qualification(self):
        result = unittest.TestResult()
        result.testsRun = 1
        self.assertTrue(RUNNER['qualified'](result, 1))
        for field in ('skipped', 'expectedFailures', 'unexpectedSuccesses'):
            setattr(result, field, [('case', 'reason')])
            self.assertFalse(RUNNER['qualified'](result, 1))
            setattr(result, field, [])
        self.assertFalse(RUNNER['qualified'](result, 2))
        self.assertFalse(RUNNER['qualified'](result, 0))


if __name__ == '__main__':
    unittest.main()
