"""Exercise SDK probe overlap and cancellation without contacting an engine."""

import signal
import subprocess
import unittest
from contextlib import ExitStack, nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import run


class EcosystemProbeTests(unittest.TestCase):
    def setUp(self):
        tests = run.load_tests('test_ecosystem.py')
        self.fixture = tests['test_ecosystem.test_testcontainers']
        self.session = run.CaseSession(Mock())
        self.fixture.compatibility = self.session
        self.session.connection.root = Path(self.enterContext(TemporaryDirectory()))
        self.session.connection.endpoint = self.session.connection.root / 'engine.sock'
        self.events = []

        def clients(test, scratch):
            for language in ('java', 'node', 'python', 'go', 'dotnet'):
                yield language, 'pinned', [language], {}

        def launch(command, *, cwd, stdout, stderr, env, start_new_session):
            self.assertTrue(start_new_session)
            self.assertEqual(env['HOME'], str(cwd))
            self.events.append('launch')
            stdout.write('fixture-complete\n')
            process = Mock(pid=len(self.events), returncode=None)

            def wait(timeout):
                self.assertGreater(timeout, 0)
                self.events.append('wait')
                process.returncode = 0
                return 0

            process.wait.side_effect = wait
            process.poll.side_effect = lambda: process.returncode
            return process

        def request(method, path):
            self.events.append(method)
            return 404, b''

        self.session.request = request
        self.enterContext(patch('test_ecosystem.clients', clients))
        self.enterContext(patch('test_ecosystem.alpine', return_value=nullcontext('image')))
        self.launch = self.enterContext(patch('sdk_clients.subprocess.Popen', side_effect=launch))
        self.kill = self.enterContext(patch('sdk_clients.os.killpg'))

    def test_every_client_runs_before_join_and_proves_removal(self):
        self.fixture.test_testcontainers()
        self.assertEqual(self.events, ['launch'] * 5 + ['wait', 'GET', 'GET', 'GET'] * 5)
        self.assertTrue(self.session.observation['sdk_removal_verified'])
        self.kill.assert_not_called()

    def test_launch_interruption_reaps_pending_clients_before_engine_cleanup(self):
        launch = self.launch.side_effect

        def interrupted(*args, **kwargs):
            if len(self.events) == 2:
                raise TimeoutError()
            return launch(*args, **kwargs)

        self.launch.side_effect = interrupted
        with self.assertRaises(TimeoutError):
            self.fixture.test_testcontainers()
        self.assertEqual(self.events, ['launch'] * 2 + ['wait'] * 2 + ['DELETE'] * 9)
        self.assertEqual([call.args for call in self.kill.call_args_list],
                         [(2, signal.SIGKILL), (1, signal.SIGKILL)])
        self.assertIsNone(self.session.observation)


class ProbeDeadlineTests(unittest.TestCase):
    def test_timeout_reaps_groups_before_work_alarm(self):
        run.load_tests('test_ecosystem.py')
        from sdk_clients import start_probe

        processes = []
        launch = subprocess.Popen

        def track(*args, **kwargs):
            process = launch(*args, **kwargs)
            processes.append(process)
            return process

        def exercise():
            with TemporaryDirectory() as root, ExitStack() as stack:
                for role in ('one', 'two'):
                    home = Path(root) / role
                    home.mkdir()
                    finish = start_probe(stack, fixture.compatibility, ['/bin/sleep', '3'], home, {})
                finish()

        fixture = unittest.FunctionTestCase(exercise)
        try:
            with (patch.object(run.CaseSession, 'resources', return_value=()),
                  patch('sdk_clients.subprocess.Popen', side_effect=track)):
                row = run.execute_case(fixture, None, 1)
            self.assertFalse(row['passed'])
            self.assertTrue(row['cleanup'])
            self.assertIn('TimeoutExpired', str(row['details']['errors']))
            self.assertEqual([proc.returncode for proc in processes], [-signal.SIGKILL] * 2)
        finally:
            for proc in processes:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=1)
