"""FIX-002: rename a live endpoint on the existing owned overlay fabric."""

import json
import unittest
from contextlib import ExitStack
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_overlay_rename(self):
        session = self.compatibility
        prefix = 'overlay-rename-' + uuid4().hex[:10]
        old, new, alias = prefix + '-old', prefix + '-new', prefix + '-alias'
        members = [prefix + '-' + str(index) for index in range(3)]
        overlay = API + '/conjet/swarm/overlay/12345'
        status, raw = session.request('POST', overlay, {
            'subnet': '10.233.0.0/24',
            'members': [{'name': name, 'gateway': f'10.233.0.{index + 1}'}
                        for index, name in enumerate(members)],
        })
        self.assertEqual(status, 201, raw)
        try:
            with alpine(self, session) as image, ExitStack() as stack:
                paths = []
                server = ('while :; do printf "HTTP/1.0 200 OK\\r\\nContent-Length: 3'
                          '\\r\\n\\r\\nok\\n" | busybox nc -l -p 8080; done')
                for index, name in enumerate((old, prefix + '-client')):
                    path, identifier = stack.enter_context(container(self, session, name, {
                        'Image': image,
                        'Cmd': ['sh', '-c', server] if index == 0 else ['sleep', '30'],
                        'HostConfig': {'NetworkMode': members[index], 'AutoRemove': True},
                        'NetworkingConfig': {'EndpointsConfig': {members[index]: {
                            'Aliases': [alias] if index == 0 else [],
                            'IPAMConfig': {'IPv4Address': f'10.233.0.{10 + index}'},
                        }}},
                    }))
                    stack.callback(session.request, 'DELETE', API + '/containers/' + identifier + '?force=true')
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)
                    paths.append(path)

                def inspect(path):
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    return json.loads(raw)

                def fetch(name):
                    return exec_command(self, session, paths[1], [
                        'busybox', 'wget', '-q', '-T', '1', '-O', '-', f'http://{name}:8080/'])

                before = inspect(paths[0])
                self.assertEqual(fetch(old), (0, b'ok\n', b''))
                self.assertEqual(fetch(alias), (0, b'ok\n', b''))
                status, raw = session.request('POST', paths[0] + '/rename?' + urlencode({'name': new}))
                self.assertEqual(status, 204, raw)
                paths[0] = API + '/containers/' + new
                after = inspect(paths[0])
                self.assertEqual(after['State']['Pid'], before['State']['Pid'])
                self.assertEqual(after['NetworkSettings']['Networks'][members[0]]['Aliases'],
                                 before['NetworkSettings']['Networks'][members[0]]['Aliases'])
                self.assertEqual(after['NetworkSettings']['Networks'][members[0]]['IPAddress'],
                                 before['NetworkSettings']['Networks'][members[0]]['IPAddress'])
                self.assertEqual(fetch(new), (0, b'ok\n', b''))
                self.assertEqual(fetch(alias), (0, b'ok\n', b''))
                self.assertNotEqual(fetch(old)[0], 0)
                status, raw = session.request('POST', paths[0] + '/rename?' + urlencode({
                    'name': prefix + '-client'}))
                self.assertEqual(status, 409, raw)
                self.assertEqual(fetch(new), (0, b'ok\n', b''))
                # The context manager owns the old name; remove the renamed
                # endpoint explicitly before it verifies old-name absence.
                self.assertEqual(session.request('DELETE', paths[0] + '?force=true')[0], 204)
        finally:
            status, raw = session.request('DELETE', overlay)
            self.assertIn(status, (204, 404), raw)
        session.record({'overlay_rename': True, 'same_process': True,
                        'aliases_and_address_preserved': True, 'conflict_atomic': True})
