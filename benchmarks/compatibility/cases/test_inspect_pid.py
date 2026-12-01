"""Compare Docker inspect's engine PID with the owned container's process list."""

import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import alpine, container
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_container_pid(self):
        session = self.compatibility
        docker, expected = CLIENTS['docker']
        with Path(docker).open('rb') as executable:
            self.assertEqual(hashlib.file_digest(executable, 'sha256').hexdigest(), expected)

        name = 'conjet-state-pid-' + uuid4().hex
        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sleep', '85'],
                'HostConfig': {'NetworkMode': 'none'},
        }) as (path, identifier), TemporaryDirectory(dir=session.connection.root) as scratch:
            root = Path(scratch)
            env = {'HOME': scratch, 'DOCKER_CONFIG': scratch, 'TMPDIR': scratch, 'PATH': '/usr/bin:/bin'}
            docker_host = [docker, '--host', f'unix://{session.connection.endpoint}']

            def inspect(status):
                code, raw = session.request('GET', path + '/json')
                self.assertEqual(code, 200, raw)
                result = json.loads(raw)
                self.assertEqual(result['Id'], identifier)
                state = result['State']
                self.assertEqual(state['Status'], status)
                self.assertIs(type(state.get('Pid')), int, state)
                return state['Pid']

            def running_pid():
                pid = inspect('running')
                self.assertGreater(pid, 1)
                query = urlencode({'ps_args': '-eo pid'})
                code, raw = session.request('GET', path + '/top?' + query)
                self.assertEqual(code, 200, raw)
                self.assertEqual(json.loads(raw)['Processes'], [[str(pid)]])
                for command in (('container', 'inspect'), ('inspect', '--type', 'container')):
                    cli = session.run_host(
                        [*docker_host, *command, '--format', '{{.State.Pid}}', identifier],
                        env=env, cwd=root, timeout=10)
                    self.assertEqual((cli.returncode, cli.stdout), (0, f'{pid}\n'.encode()),
                                     (command, cli.stderr))
                return pid

            self.assertEqual(inspect('created'), 0)
            self.assertEqual(session.request('POST', path + '/start')[0], 204)
            first = running_pid()
            self.assertEqual(session.request('POST', path + '/pause')[0], 204)
            try:
                self.assertEqual(inspect('paused'), first)
            finally:
                self.assertEqual(session.request('POST', path + '/unpause')[0], 204)
            self.assertEqual(inspect('running'), first)
            self.assertEqual(session.request('POST', path + '/stop?t=0')[0], 204)
            self.assertEqual(inspect('exited'), 0)
            self.assertEqual(session.request('POST', path + '/start')[0], 204)
            self.assertNotEqual(running_pid(), first)

        session.record({'created_pid': 0, 'running_pid_matches_top_and_cli': True,
                        'paused_pid_preserved': True, 'stopped_pid': 0, 'new_pid_on_restart': True})
