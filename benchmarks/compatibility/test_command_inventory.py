"""Check command, flag, alias and gap accounting without an engine."""

import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock

from cli_options import STOP, checks
from command_inventory import coverage, parse_help


class CommandInventoryTests(unittest.TestCase):
    def test_parser_must_reach_stop_for_each_spelling(self):
        cli = Mock(side_effect=[
            subprocess.CompletedProcess([], 1, f'unknown flag: {STOP}\n'),
            subprocess.CompletedProcess([], 1, 'invalid argument'),
            subprocess.CompletedProcess([], 0, 'Usage: docker'),
            subprocess.TimeoutExpired('docker', 1),
        ])
        commands = {'compose up': {'options': {
            '--detach': {'short': '-d'}, '--wait': {}, '--timeout': {'value_type': 'int'},
        }}}
        with TemporaryDirectory() as directory:
            results = checks(commands, cli, Path(directory))
        self.assertEqual({k: v['status'] for k, v in results.items()}, {
            'compose up --detach': 'accepted', 'compose up -d': 'rejected',
            'compose up --wait': 'inconclusive', 'compose up --timeout': 'timeout',
        })
        cli.assert_called_with('compose', 'up', '--timeout=1', STOP, '--help', option=True)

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
