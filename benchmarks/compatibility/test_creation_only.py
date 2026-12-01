import json
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

from compatibility import first_use_startup as m


class CreationOnlyTests(unittest.TestCase):
    def exercise(self, running=False):
        calls = []
        identifiers = [str(i) * 64 for i in range(1, 5)]
        removed = False

        def popen(args, **kwargs):
            nonlocal removed
            args = args[5:]
            calls.append(args)
            if 'up' in args or 'start' in args or 'exec' in args or 'run' in args:
                self.fail('creation-only attempted container execution')
            output = ''
            if args[:2] == ['image', 'inspect']:
                output = json.dumps([{'Id': i, 'Architecture': 'arm64'} for i in identifiers])
            elif args[0] == 'inspect':
                output = json.dumps([{'Id': i, 'Image': i, 'State': {'Status': 'created', 'Running': running}} for i in identifiers])
            elif 'down' in args:
                removed = True
            elif 'ps' in args:
                output = '' if removed else '\n'.join(identifiers)
            elif args[0] == 'events':
                output = '\n'.join(json.dumps({'Type': 'container', 'Action': 'create', 'id': i}) for i in identifiers)
            proc = MagicMock()
            proc.__enter__.return_value = proc
            proc.communicate.return_value = (output, '')
            proc.returncode = 0
            return proc

        result = {}
        with patch.object(m, 'verify_owned'), patch.object(m, 'Sampler') as sampler, \
                patch.object(m, 'remaining_case_timeout', return_value=1), \
                patch.object(m.subprocess, 'Popen', side_effect=popen), \
                patch('compatibility.create_observer.Observer') as observer:
            observer.return_value.__enter__.return_value.checked_requests.return_value = []
            engine = {'name': 'native', 'config': Path('/unused'), 'endpoint': Path('/unused/socket'), 'peer_pid': 1}
            if running:
                with self.assertRaisesRegex(AssertionError, 'stopped/created'):
                    m.measure(engine, Path('/unused'), Path('/unused/archive'), 0, result, create_only=True)
            else:
                m.measure(engine, Path('/unused'), Path('/unused/archive'), 0, result, create_only=True)
                self.assertTrue(result['passed'])
                self.assertNotIn('readiness_ns', result['samples'][0])
            sampler.return_value.close.assert_called_once()
        self.assertTrue(removed)
        self.assertTrue(any('create' in args for args in calls))
        self.assertTrue(any('--volumes' in args for args in calls))
        return result

    def test_only_creates_and_cleans(self):
        self.exercise()

    def test_running_container_fails_and_cleans(self):
        self.assertFalse(self.exercise(running=True)['passed'])
