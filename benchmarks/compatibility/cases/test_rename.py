"""Exercise both stock Docker rename entry points through the owned socket."""

import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_container_rename(self):
        session = self.compatibility
        docker, expected = CLIENTS['docker']
        with Path(docker).open('rb') as executable:
            self.assertEqual(hashlib.file_digest(executable, 'sha256').hexdigest(), expected)
        prefix = 'conjet-rename-' + uuid4().hex[:12]
        initial, running, canonical, stopped, sibling = (prefix + '-' + suffix for suffix in (
            'initial', 'running', 'canonical', 'stopped', 'sibling'))
        containers = API + '/containers/'
        with alpine(self, session) as image, TemporaryDirectory(dir=session.connection.root) as scratch:
            root = Path(scratch)
            config = root / 'config'
            config.mkdir(mode=0o700)
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin',
                   'DOCKER_CONFIG': str(config), 'TMPDIR': str(root)}
            command = [docker, '--host', f'unix://{session.connection.endpoint}']
            owned = []

            def cli(*args, code=0):
                result = session.run_host([*command, *args], env=env, cwd=root, timeout=12)
                self.assertEqual(result.returncode, code, (args, result.stdout, result.stderr))
                return result.stdout

            def create(name):
                status, raw = session.request(
                    'POST', containers + 'create?' + urlencode({'name': name}), {
                        'Image': image, 'Cmd': ['/bin/sleep', '90'],
                        'HostConfig': {'NetworkMode': 'none'},
                    })
                self.assertEqual(status, 201, raw)
                owned.append(json.loads(raw)['Id'])
                return owned[-1]

            def inspect(name, identifier):
                status, raw = session.request('GET', containers + name + '/json')
                self.assertEqual(status, 200, raw)
                info = json.loads(raw)
                self.assertEqual((info['Name'], info['Id']), ('/' + name, identifier))
                return info['State']

            def process_start(name):
                stat = cli('exec', name, '/bin/cat', '/proc/1/stat')
                process, tail = stat.rsplit(b') ', 1)
                self.assertEqual(process, b'1 (sleep')
                start_ticks = tail.split()[19]  # Field 22, counting PID and comm.
                self.assertRegex(start_ticks, rb'^[1-9][0-9]*$')
                return start_ticks

            try:
                subject = create(initial)
                other = create(sibling)
                self.assertEqual(session.request('POST', containers + subject + '/start')[0], 204)
                process_started = process_start(initial)
                before = inspect(initial, subject)
                self.assertTrue(before['Running'])

                same = urlencode({'name': initial})
                self.assertEqual(session.request(
                    'POST', containers + initial + '/rename?' + same)[0], 400)
                self.assertEqual(inspect(initial, subject)['StartedAt'], before['StartedAt'])

                conflict = urlencode({'name': sibling})
                self.assertEqual(session.request(
                    'POST', containers + initial + '/rename?' + conflict)[0], 409)
                self.assertEqual(inspect(initial, subject)['StartedAt'], before['StartedAt'])
                self.assertFalse(inspect(sibling, other)['Running'])

                self.assertEqual(cli('rename', initial, running), b'')
                after = inspect(running, subject)
                self.assertTrue(after['Running'])
                self.assertEqual(after['StartedAt'], before['StartedAt'])
                self.assertEqual(process_start(running), process_started)
                self.assertEqual(session.request('GET', containers + initial + '/json')[0], 404)
                self.assertEqual(cli('exec', running, '/bin/echo', 'still-running'), b'still-running\n')
                self.assertNotEqual(create(initial), subject)

                self.assertEqual(session.request('POST', containers + subject + '/stop?t=0')[0], 204)
                spelling = urlencode({'name': f' /{canonical} '})
                self.assertEqual(session.request(
                    'POST', containers + running + '/rename?' + spelling)[0], 204)
                self.assertFalse(inspect(canonical, subject)['Running'])
                self.assertEqual(session.request('GET', containers + running + '/json')[0], 404)
                self.assertEqual(cli('container', 'rename', canonical, stopped), b'')
                self.assertFalse(inspect(stopped, subject)['Running'])
                self.assertEqual(session.request('GET', containers + canonical + '/json')[0], 404)
            finally:
                for identifier in owned:
                    status, raw = session.request('DELETE', containers + identifier + '?force=true')
                    self.assertIn(status, (204, 404), raw)

        session.record({'running_identity_preserved': True, 'occupied_name_status': 409,
                        'old_name_reusable': True, 'stopped_rename_alias': True,
                        'same_name_status': 400, 'canonicalized_destination': True})
