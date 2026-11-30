"""Verify protocol operation discovery independently of an engine."""

import unittest

from protocol_inventory import registry_operations, runtime_coverage, session_methods, session_transport


class ProtocolInventoryTests(unittest.TestCase):
    def test_registry_methods_and_statuses_are_separate(self):
        rows = registry_operations(
            '#### Endpoints\n'
            '| end-2 | `GET` / `HEAD` | `/v2/<name>/blobs/<digest>` | `200` | `404`/`401` |\n'
            '#### Error Codes\n'
        )
        self.assertEqual(set(rows), {'end-2 GET', 'end-2 HEAD'})
        self.assertEqual(rows['end-2 HEAD']['failure_statuses'], [404, 401])

    def test_session_streaming_is_directional(self):
        rows = session_methods(
            'package fixture.v1;\n'
            'service Probe {\n'
            '  rpc Transfer(stream Input) returns (Output);\n'
            '}\n'
        )
        self.assertEqual(rows['/fixture.v1.Probe/Transfer'], {
            'request': 'Input', 'response': 'Output', 'request_stream': True, 'response_stream': False,
        })
        with self.assertRaisesRegex(ValueError, 'unrecognized RPC'):
            session_methods('package fixture.v1;\nservice Probe {\nrpc Unsupported\n}\n')

    def test_transport_tracks_the_upgrade_and_metadata(self):
        rows = session_transport(
            'headerSessionFixture = "X-Docker-Expose-Session-Fixture"\n'
            'conn, err := dialer(ctx, "h2c", meta)\n'
        )
        self.assertEqual(rows, {
            'X-Docker-Expose-Session-Fixture': {'kind': 'metadata'},
            'h2c': {'kind': 'http_upgrade'},
        })

    def test_protocol_runtime_keeps_only_supported_evidence(self):
        def planned(owner, *cases):
            return {'owner': owner, 'planned_cases': [{'id': case} for case in cases]}

        rows = {
            'tested': planned('registry', 'DC-038'),
            'incomplete': planned('registry', 'DC-038', 'DC-097'),
            'rejected': planned('registry', 'DC-038', 'DC-096'),
            'unknown': planned('registry', 'DC-097'),
            'unmapped': planned('registry'),
            'rpc': planned('BuildKit', 'DC-062'),
        }
        results = {
            'DC-038': {'status': 'passed', 'latest_receipt': 'matched.json'},
            'DC-096': {'status': 'failed', 'latest_receipt': 'failed.json'},
            'DC-062': {'status': 'passed', 'latest_receipt': 'build.json'},
        }
        self.assertEqual(runtime_coverage(rows, results), {
            'passed': 1, 'failed': 1, 'partial': 1, 'untested': 2, 'unmapped': 1,
        })
        self.assertEqual(rows['tested']['case_results']['DC-038'], results['DC-038'])
        self.assertEqual(rows['incomplete']['case_results']['DC-097']['status'], 'untested')
        self.assertEqual(rows['rpc']['status'], 'untested')
        self.assertIn('operation trace', rows['rpc']['runtime_requirement'])
