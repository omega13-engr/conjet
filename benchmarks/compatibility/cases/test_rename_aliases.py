"""Match Docker's live container rename with configured bridge aliases."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_rename_preserves_explicit_aliases(self):
        session = self.compatibility
        prefix = 'rename-' + uuid4().hex[:12]
        network, original, service, intermediate, final, peer = (
            prefix + '-' + part for part in ('net', 'original', 'service', 'first', 'final', 'peer')
        )
        target = None
        with alpine(self, session) as image:
            status, raw = session.request('POST', API + '/networks/create', {
                'Name': network, 'Driver': 'bridge', 'Internal': True,
            })
            self.assertEqual(status, 201, raw)
            network_path = API + '/networks/' + json.loads(raw)['Id']
            spec = {'Image': image, 'Cmd': ['/bin/sleep', '60'], 'HostConfig': {'NetworkMode': network}}
            endpoint = {'EndpointsConfig': {network: {'Aliases': [original, service]}}}
            try:
                with (container(self, session, original, {**spec, 'NetworkingConfig': endpoint}) as (_, identifier),
                      container(self, session, peer, spec) as (client, _)):
                    target = API + '/containers/' + identifier
                    for path in (target, client):
                        self.assertEqual(session.request('POST', path + '/start')[0], 204)

                    def inspect(name):
                        code, body = session.request('GET', target + '/json')
                        self.assertEqual(code, 200, body)
                        data = json.loads(body)
                        self.assertEqual((data['Name'], data['Id']), ('/' + name, identifier))
                        self.assertTrue(data['State']['Running'])
                        attachment = data['NetworkSettings']['Networks'][network]
                        self.assertTrue({original, service}.issubset(attachment['Aliases']))
                        return data['State']['StartedAt'], attachment['IPAddress']

                    def lookup(name):
                        return exec_command(self, session, client, [
                            '/bin/busybox', 'nslookup', '-type=A', name,
                        ])

                    started, address = inspect(original)
                    self.assertTrue(address)
                    for name in (intermediate, final):
                        status, raw = session.request('POST', target + '/rename?' + urlencode({'name': name}))
                        self.assertEqual(status, 204, raw)
                        self.assertEqual(inspect(name), (started, address))
                        code, out, err = lookup(name)
                        self.assertEqual(code, 0, out + err)
                        self.assertIn(address.encode(), out.split())
                    for name in (original, service):
                        code, out, err = lookup(name)
                        self.assertEqual(code, 0, out + err)
                        self.assertIn(address.encode(), out.split())
                    code, out, err = lookup(intermediate)
                    self.assertNotEqual(code, 0, out + err)
                    self.assertNotIn(address.encode(), out.split())
            finally:
                try:
                    if target is not None:
                        status, raw = session.request('DELETE', target + '?force=true')
                        self.assertIn(status, (204, 404), raw)
                finally:
                    status, raw = session.request('DELETE', network_path)
                    self.assertIn(status, (204, 404), raw)
        session.record({'explicit_aliases_retained': True, 'generated_name_replaced': True,
                        'identity_and_address_preserved': True})
