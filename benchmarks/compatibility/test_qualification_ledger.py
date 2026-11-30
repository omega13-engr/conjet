"""Check exact package case accounting and replay history."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import qualification_ledger as ledger


class QualificationLedgerTests(unittest.TestCase):
    def comparison(self, case, passed, engine='pinned-engine'):
        return {
            'artifacts': {'reference': {'engine': engine, 'kernel': 'pinned-kernel'}},
            'cases': {case: {'passed': passed,
                             'candidate': {'passed': passed, 'cleanup': True},
                             'reference': {'passed': True, 'cleanup': True}}},
        }

    def test_retains_failures_and_explicit_blockers_alongside_passes(self):
        files = [Path('first'), Path('replay'), Path('blocked')]
        results = [self.comparison('DC-001', False), self.comparison('DC-001', True),
                   self.comparison('DC-098', False)]
        with patch.object(ledger, 'verify_comparison', side_effect=results):
            result = ledger.record({}, files, {'DC-098': 'The client rejected the test CA'})
        self.assertEqual(result['baseline']['untested'], 87)
        self.assertEqual(result['baseline']['passed'], 1)
        self.assertEqual([attempt['status'] for attempt in result['cases']['DC-001']['attempts']],
                         ['failed', 'passed'])
        self.assertEqual(result['expanded']['blocked'], 1)
        self.assertEqual(result['cases']['DC-098']['attempts'][0]['status'], 'failed')
        self.assertFalse(result['complete'])

    def test_rejects_mismatched_engine_and_unreadable_receipts(self):
        files = [Path('paired'), Path('missing'), Path('different')]
        results = [self.comparison('DC-001', True), OSError('receipt unavailable'),
                   self.comparison('DC-002', True, 'different-engine')]
        with patch.object(ledger, 'verify_comparison', side_effect=results):
            result = ledger.record({}, files, {})
        self.assertEqual(result['cases']['DC-002']['status'], 'untested')
        self.assertEqual([row['receipt'] for row in result['rejected_receipts']],
                         ['missing', 'different'])
        self.assertFalse(result['complete'])

    def test_blocked_annotation_cannot_override_verified_pass(self):
        with patch.object(ledger, 'verify_comparison',
                          return_value=self.comparison('DC-098', True)):
            with self.assertRaisesRegex(ValueError, 'already passed'):
                ledger.record({}, [Path('paired')], {'DC-098': 'obsolete blocker'})

    def test_keeps_historical_match_under_a_current_deferral(self):
        receipt = {'engine': 'Conjet', 'reason': 'setup and cleanup unbounded',
                   'cases': {'DC-001': {}}}
        with (patch.object(ledger, 'verify_comparison',
                           return_value=self.comparison('DC-001', True)),
              patch.object(ledger, 'read_deferral', return_value=receipt)):
            result = ledger.record({}, [Path('historical')], {}, [Path('deferral')])
        row = result['cases']['DC-001']
        self.assertEqual(row['status'], 'incomplete')
        self.assertEqual(row['attempts'][0]['status'], 'passed')
        self.assertEqual(row['deferrals'][0]['wall_budget_seconds'], 15)
        self.assertEqual(result['baseline']['incomplete'], 1)
        self.assertEqual(result['baseline']['total'], 88)
        self.assertFalse(result['complete'])

    def test_rejects_deferral_with_unknown_case_without_applying_other_rows(self):
        invalid = {'engine': 'Conjet', 'reason': 'fixture unstarted',
                   'cases': {'DC-001': {}, 'DC-999': {}}}
        with patch.object(ledger, 'read_deferral', return_value=invalid):
            result = ledger.record({}, [], {}, [Path('invalid')])
        self.assertEqual(result['cases']['DC-001']['status'], 'untested')
        self.assertEqual(len(result['rejected_receipts']), 1)

    def test_timeout_records_an_incomplete_attempt_for_the_same_reference(self):
        receipt = {
            'engine': 'Docker', 'profile': 'DC-109', 'passed': False, 'started': True,
            'timed_out': True, 'wall_budget_seconds': 15, 'elapsed_seconds': 14.3,
            'timeout_phase': 'test', 'engine_sha256': 'pinned-engine', 'kernel_sha256': 'pinned-kernel',
            'cleanup': {'vm_removed': True, 'children_reaped': True, 'production_unchanged': True},
        }
        with (TemporaryDirectory(dir=ledger.SCRATCH) as scratch,
              patch.object(ledger, 'verify_comparison',
                           return_value=self.comparison('DC-001', True))):
            file = Path(scratch) / 'timeout.json'
            file.write_text(json.dumps(receipt))
            result = ledger.record({}, [Path('paired')], {}, timeouts=[file])
            outcome = result['cases']['DC-109']
            self.assertEqual(outcome['status'], 'incomplete')
            self.assertEqual(outcome['attempts'][0]['status'], 'incomplete')
            self.assertEqual(outcome['attempts'][0]['elapsed_seconds'], 14.3)
            self.assertTrue(outcome['attempts'][0]['cleanup'])
            self.assertEqual(result['expanded']['incomplete'], 1)
            self.assertFalse(result['complete'])
            file.write_text(json.dumps({**receipt, 'kernel_sha256': 'different-kernel'}))
            rejected = ledger.record({}, [Path('paired')], {}, timeouts=[file])
            self.assertEqual(rejected['cases']['DC-109']['status'], 'untested')
            self.assertIn('different engine or package', rejected['rejected_receipts'][0]['error'])
