"""Exercise Docker rename identity, names, DNS, and events through the owned socket."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import time
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command
from test_exec_cli import CLIENTS

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout


class CompatibilityTests(unittest.TestCase):
    def verify_rename_event(self, session, identifier, old_name, new_name):
        filters = json.dumps({'container': [identifier], 'event': ['rename']})
        endpoint = API + '/events?'
        with closing(session.connection.peer(timeout=remaining_case_timeout(3))) as peer:
            peer.request('GET', endpoint + urlencode({'since': '1', 'filters': filters}))
            with peer.getresponse() as response:
                self.assertEqual(response.status, 200)
                event = json.loads(response.readline(8193))

        self.assertEqual(event['Actor']['ID'], identifier)
        self.assertEqual(event['Action'], 'rename')
        self.assertEqual(event['Actor']['Attributes']['name'], new_name)
        with self.subTest('previous name'):
            self.assertEqual(event['Actor']['Attributes'].get('oldName'), '/' + old_name)

        def timestamp(nanoseconds):
            seconds, nanos = divmod(nanoseconds, 1_000_000_000)
            return f'{seconds}.{nanos:09}'

        start = timestamp(event['timeNano'] - 1_000_000)
        end = timestamp(event['timeNano'] + 1_000_000)
        time.sleep(0.01)
        with self.subTest('bounded past window'):
            status, body = session.request('GET', endpoint + urlencode({
                'since': start, 'until': end, 'filters': filters,
            }))
            self.assertEqual(status, 200, body)
            self.assertEqual([json.loads(line) for line in body.splitlines()], [event])
        with self.subTest('reversed window'):
            status, body = session.request('GET', endpoint + urlencode({
                'since': end, 'until': start, 'filters': filters,
            }))
            self.assertEqual(status, 400, body)

    def verify_bridge_rename(self, session, image, prefix):
        network = prefix + '-bridge'
        before, after, peer = (prefix + '-' + part for part in ('bridge-before', 'bridge-after', 'peer'))
        status, body = session.request('POST', API + '/networks/create', {
            'Name': network, 'Driver': 'bridge', 'Internal': True,
        })
        self.assertEqual(status, 201, body)
        network_path = API + '/networks/' + json.loads(body)['Id']
        spec = {'Image': image, 'Cmd': ['/bin/sleep', '90'], 'HostConfig': {'NetworkMode': network}}
        target = None

        def snapshot(path):
            code, raw = session.request('GET', path + '/json')
            self.assertEqual(code, 200, raw)
            info = json.loads(raw)
            return info['Name'], info['State']['StartedAt'], info['NetworkSettings']['Networks'][network]['IPAddress']

        try:
            with (container(self, session, before, spec) as (_, identifier),
                  container(self, session, peer, spec) as (client, _)):
                target = API + '/containers/' + identifier
                for path in (target, client):
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)

                name, started_at, address = snapshot(target)
                self.assertEqual(name, '/' + before)
                self.assertTrue(address)

                def lookup(host):
                    return exec_command(self, session, client, ['/bin/busybox', 'nslookup', '-type=A', host])

                code, output, err = lookup(before)
                self.assertEqual(code, 0, output + err)
                self.assertIn(address.encode(), output.split())
                query = urlencode({'name': after})
                code, raw = session.request('POST', target + '/rename?' + query)
                self.assertEqual(code, 204, raw)
                self.assertEqual(snapshot(target), ('/' + after, started_at, address))
                self.assertEqual(session.request('GET', API + '/containers/' + before + '/json')[0], 404)
                code, output, err = lookup(after)
                self.assertEqual(code, 0, output + err)
                self.assertIn(address.encode(), output.split())
                code, output, err = lookup(before)
                self.assertNotEqual(code, 0, output + err)
                self.assertNotIn(address.encode(), output.split())
        finally:
            if target is not None:
                code, raw = session.request('DELETE', target + '?force=true')
                self.assertIn(code, (204, 404), raw)
            code, raw = session.request('DELETE', network_path)
            self.assertIn(code, (204, 404), raw)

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
                self.verify_rename_event(session, subject, initial, running)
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
            self.verify_bridge_rename(session, image, prefix)

        session.record({'running_identity_preserved': True, 'occupied_name_status': 409,
                        'old_name_reusable': True, 'stopped_rename_alias': True,
                        'same_name_status': 400, 'canonicalized_destination': True,
                        'live_bridge_renamed_without_new_address': True,
                        'rename_event_names_and_past_window': True})
