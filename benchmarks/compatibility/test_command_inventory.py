"""Check command, flag, alias and gap accounting without an engine."""

import unittest

from command_inventory import coverage, parse_help


class CommandInventoryTests(unittest.TestCase):
    def test_help_parses_children_aliases_and_multiline_defaults(self):
        commands, aliases, options = parse_help('''Usage: docker container ls

Commands:
  nested    Example command
  buildx*   Docker Buildx

Aliases:
  docker container ls, docker ps

Options:
  -n, --last int   Show the last created containers
                   (default -1)
      --quiet      Only show IDs
''')
        self.assertEqual(commands, {'nested': False, 'buildx': True})
        self.assertEqual(aliases, ['container ls', 'ps'])
        self.assertEqual(options, {'--last': {'help': 'Show the last created containers (default -1)',
                                              'short': '-n', 'value_type': 'int'},
                                   '--quiet': {'help': 'Only show IDs'}})

    def test_unmapped_and_unavailable_contracts_remain_visible(self):
        rows = coverage({
            'exec': {'status': 'available', 'advertised_children': [], 'options': {'--tty': {}}},
            'optional': {'status': 'help unavailable', 'advertised_children': [], 'options': {}},
        }, {'exec': {'case': 'DC-089', 'owner': 'engine', 'prerequisite': 'PTY',
                     'assertion': 'verify foreground status'}}, {'DC-089'})
        self.assertEqual({name: row['status'] for name, row in rows.items()},
                         {'exec': 'untested', 'exec --tty': 'unmapped', 'optional': 'blocked'})

    def test_mapping_an_absent_option_fails(self):
        with self.assertRaisesRegex(ValueError, 'outside the frozen help'):
            coverage({}, {'exec --unknown': {}}, {'DC-089'})

    def test_runtime_results_apply_only_to_mapped_contracts(self):
        rows = coverage({
            'exec': {'status': 'available', 'advertised_children': [], 'options': {'--tty': {}}},
        }, {'exec': {'case': 'DC-089', 'owner': 'engine', 'prerequisite': 'PTY',
                     'assertion': 'verify foreground status'}}, {'DC-089'},
            {'DC-089': {'status': 'passed', 'latest_receipt': 'verified.json'}})
        self.assertEqual(rows['exec']['status'], 'passed')
        self.assertEqual(rows['exec']['latest_receipt'], 'verified.json')
        self.assertEqual(rows['exec --tty']['status'], 'unmapped')
