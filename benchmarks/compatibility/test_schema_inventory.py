"""Schema inventory coverage and mapping contract tests."""

import unittest

from schema_inventory import coverage, engine_runtime_results, inventory, runtime_coverage


class SchemaInventoryTests(unittest.TestCase):
    def test_enumerates_operations_parameters_and_nested_fields(self):
        document = {
            'paths': {
                '/fixture': {
                    'post': {
                        'parameters': [{'name': 'force'}],
                        'requestBody': {'content': {}},
                    },
                },
            },
            'properties': {
                'a/b~c': {'items': {'patternProperties': {'^x-': {'additionalProperties': True}}}},
                'default': {'properties': {'mode': {}}},
            },
            'example': {'properties': {'fictional': {'type': 'string'}}},
        }
        rows = inventory(document, {'/paths/~1fixture/post': ['DC-001']}, {'DC-001'})
        self.assertEqual(rows, {
            '/paths/~1fixture/post': {'kind': 'operation', 'planned_cases': ['DC-001']},
            '/paths/~1fixture/post/parameters/0': {'kind': 'parameter', 'planned_cases': []},
            '/paths/~1fixture/post/requestBody': {'kind': 'request_body', 'planned_cases': []},
            '/properties/a~1b~0c': {'kind': 'properties', 'planned_cases': []},
            '/properties/a~1b~0c/items/patternProperties/^x-': {
                'kind': 'patternProperties', 'planned_cases': [],
            },
            '/properties/a~1b~0c/items/patternProperties/^x-/additionalProperties': {
                'kind': 'map_values', 'planned_cases': [],
            },
            '/properties/default': {'kind': 'properties', 'planned_cases': []},
            '/properties/default/properties/mode': {'kind': 'properties', 'planned_cases': []},
        })

    def test_stale_pointer_and_unknown_contract_are_rejected(self):
        schema = {'properties': {'known': {}}}
        with self.assertRaisesRegex(ValueError, 'outside the schema'):
            inventory(schema, {'/properties/old': ['DC-001']}, {'DC-001'})
        with self.assertRaisesRegex(ValueError, 'unknown case IDs'):
            inventory(schema, {'/properties/known': ['DC-002']}, {'DC-001'})

    def test_platform_exclusions_keep_the_row_and_require_a_reason(self):
        schema = {'properties': {'platform_only': {}}}
        path = '/properties/platform_only'
        rows = inventory(schema, {}, {'DC-001'}, {path: 'Windows only'})
        self.assertEqual(rows[path]['platform_exclusion'], 'Windows only')
        with self.assertRaisesRegex(ValueError, 'requires a reason'):
            inventory(schema, {}, {'DC-001'}, {path: ''})
        with self.assertRaisesRegex(ValueError, 'requires a reason'):
            inventory(schema, {}, {'DC-001'}, {path: ['DC-001']})
        with self.assertRaisesRegex(ValueError, 'must not overlap'):
            inventory(schema, {path: ['DC-001']}, {'DC-001'}, {path: 'Windows only'})

    def test_response_headers_and_transitive_shared_fields_keep_their_operations(self):
        document = {
            'paths': {'/fixtures/{id}': {
                'parameters': [{'name': 'id'}],
                'get': {'responses': {'200': {
                    'headers': {'X-Version': {'type': 'string'}},
                    'schema': {'$ref': '#/definitions/A~1B'},
                }}},
                'delete': {'responses': {'204': {}}},
            }},
            'definitions': {'A/B': {'properties': {
                'default': {'$ref': '#/definitions/Child'},
            }}, 'Child': {'properties': {
                'name': {'type': 'string', 'example': {'$ref': 'not-a-schema'}},
                'parent': {'$ref': '#/definitions/A~1B'},
            }}},
        }
        rows = inventory(document, {}, set())
        self.assertEqual(coverage(document, rows), {'unmapped': 9, 'unmapped_with_operation': 9})
        prefix = '/paths/~1fixtures~1{id}'
        self.assertEqual(rows[f'{prefix}/get/responses/200/headers/X-Version']['kind'],
                         'response_header')
        self.assertEqual(rows['/definitions/Child/properties/name']['related_operations'], [prefix + '/get'])
        self.assertEqual(rows[prefix + '/parameters/0']['related_operations'],
                         [prefix + '/delete', prefix + '/get'])


    def test_operation_retains_parameter_contracts_and_request_media_types(self):
        document = {'paths': {'/probe/{id}': {
            'parameters': [{'name': 'id', 'in': 'path', 'required': True, 'type': 'string'}],
            'put': {
                'parameters': [{'name': 'force', 'in': 'query', 'schema': {'type': 'boolean', 'default': False}}],
                'requestBody': {'required': True, 'content': {'application/json': {}}},
            },
        }}}
        rows = inventory(document, {}, set())
        coverage(document, rows)
        prefix = '/paths/~1probe~1{id}'
        shared = rows[prefix + '/parameters/0']
        self.assertEqual((shared['name'], shared['in'], shared['required'], shared['schema']['type']),
                         ('id', 'path', True, 'string'))
        query = rows[prefix + '/put/parameters/0']
        self.assertEqual((query['name'], query['in'], query['schema']['default']), ('force', 'query', False))
        body = rows[prefix + '/put/requestBody']
        self.assertEqual((body['required'], body['content_types']), (True, ['application/json']))


    def test_explicit_api_runtime_requires_the_paired_version_witness(self):
        cases = {'legacy': '1.44', 'new': '1.57', 'untagged': '1.57',
                 'mismatched': '1.57', 'failed': '1.57'}
        results = {
            'legacy': {'status': 'passed'},
            'new': {'status': 'passed', 'engine_api_version': '1.57'},
            'untagged': {'status': 'passed'},
            'mismatched': {'status': 'passed', 'engine_api_version': '1.44'},
            'failed': {'status': 'failed'},
        }
        self.assertEqual(set(engine_runtime_results('1.57', cases, results)), {'new', 'failed'})
        self.assertEqual(set(engine_runtime_results('1.44', cases, results)), {'legacy'})

    def test_runtime_coverage_keeps_receipts_and_unfinished_rows(self):
        rows = {
            'pass': {'planned_cases': ['one']},
            'partial': {'planned_cases': ['one', 'three']},
            'fail': {'planned_cases': ['one', 'two']},
            'untested': {'planned_cases': ['three']},
            'unmapped': {'planned_cases': []},
            'exclusion': {'planned_cases': [], 'platform_exclusion': 'Windows only'},
        }
        results = {'one': {'status': 'passed', 'latest_receipt': 'pass.json'},
                   'two': {'status': 'failed', 'latest_receipt': 'fail.json'}}
        counts = runtime_coverage(rows, results)
        self.assertEqual(counts, dict.fromkeys(
            ('passed', 'failed', 'partial', 'untested', 'unmapped', 'out_of_scope'), 1))
        self.assertEqual(rows['fail']['case_results']['two']['latest_receipt'], 'fail.json')
        self.assertEqual(rows['partial']['case_results']['three']['status'], 'untested')


if __name__ == '__main__':
    unittest.main()
