"""Check command, flag, alias and gap accounting without an engine."""

import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import command_inventory
from cli_options import STOP, checks
from command_inventory import coverage, help_gaps, missing_frozen_options, optional_plugins, parse_help


class CommandInventoryTests(unittest.TestCase):
    def test_optional_plugins_are_explicit_and_cannot_replace_existing_clients(self):
        self.assertEqual(optional_plugins(None), {})
        with TemporaryDirectory() as directory:
            root = Path(directory)
            plugin = root / 'docker-scout'
            plugin.touch(mode=0o600)
            with self.assertRaisesRegex(ValueError, 'executable'):
                optional_plugins([plugin])
            plugin.chmod(0o700)
            self.assertEqual(optional_plugins([plugin]), {'scout': plugin.resolve()})
            with self.assertRaisesRegex(ValueError, 'duplicate'):
                optional_plugins([plugin, plugin])
            for name in ('docker-compose', 'docker-buildx', 'docker-run', 'scout', 'docker-unknown'):
                with self.assertRaisesRegex(ValueError, 'top-level'):
                    optional_plugins([root / name])

    def test_private_plugin_is_measured_and_parent_help_still_fails(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            plugin = root / 'docker-scout'
            plugin.write_bytes(b'fixture')
            plugin.chmod(0o700)
            plugins = optional_plugins([plugin])

            def run(args, *, env, **kwargs):
                link = Path(env['DOCKER_CONFIG']) / 'cli-plugins' / 'docker-scout'
                self.assertEqual(link.resolve(), plugin.resolve())
                self.assertIn('--host', args)
                help_text = 'Usage: docker scout' if args[3:4] == ['scout'] else 'Usage: docker'
                return subprocess.CompletedProcess(args, 0, help_text, '')

            clients = {'docker': (str(plugin), ('--version',), '', '')}
            with patch.object(command_inventory, 'CLIENTS', clients), patch.object(
                    command_inventory.CaseSession, 'run_host', side_effect=run):
                result = command_inventory.collect(root, extra_plugins=plugins)
            self.assertEqual(result['optional_plugins'], {'scout': command_inventory.sha256(plugin)})
            self.assertEqual(result['commands']['scout']['status'], 'available')
            self.assertEqual(result['commands']['scout cves']['status'], 'help unavailable')

    def test_help_gaps_distinguish_parent_help_from_cli_errors(self):
        def unavailable(usage, code=0):
            return {'status': 'help unavailable', 'canonical_usage': usage, 'help_exit': code}

        gaps = help_gaps({
            'run': {'status': 'available'},
            'mcp': unavailable(''),
            'compose alpha watch': unavailable('compose alpha'),
            'compose convert': unavailable('compose', 1),
            'debug': unavailable(None),
            'model': unavailable('other'),
        })
        self.assertEqual(gaps['by_family'], {'compose': 2, 'mcp': 1, 'debug': 1, 'model': 1})
        self.assertEqual(gaps['by_reason'], {'root help': 1, 'parent help': 1, 'nonzero exit': 1,
                                             'missing usage': 1, 'unexpected usage': 1})

    def test_missing_frozen_options_include_removed_and_reassigned_spellings(self):
        frozen = {
            '': {'options': {'--debug': {'short': '-D'}}},
            'run': {'options': {'--tty': {'short': '-t'}, '--rm': {}}},
            'exec': {'options': {'--tty': {'short': '-t'}}},
        }
        current = {
            '': {'options': {}},
            'run': {'options': {'--tty': {}, '--tag': {'short': '-t'}, '--rm': {}}},
            'exec': frozen['exec'],
        }
        self.assertEqual(missing_frozen_options(frozen, frozen), [])
        self.assertEqual(missing_frozen_options(frozen, current), [
            'docker --debug', 'docker -D (--debug)', 'run -t (--tty)',
        ])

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
