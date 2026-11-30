"""Verify durable anonymous volume metadata across API versions and restart."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


ANONYMOUS = 'com.docker.volume.anonymous'
VERSION = '1.57'
VOLUMES = f'/v{VERSION}/volumes'


class CompatibilityTests(unittest.TestCase):
    def test_anonymous_volumes(self):
        session = self.compatibility
        suffix = uuid4().hex[:12]
        named = 'conjet-anonymous-control-' + suffix
        volumes = set()

        def request(method, path, status, body=None):
            actual, raw = session.request(method, path, body)
            self.assertEqual(actual, status, (method, path, raw))
            return json.loads(raw) if raw else None

        def track(volume):
            name = volume['Name']
            self.assertRegex(name, r'^[a-f0-9]{64}$')
            self.assertNotIn(name, volumes)
            volumes.add(name)
            self.assertEqual(volume['Labels'][ANONYMOUS], '')
            self.assertEqual(volume['Driver'], 'local')
            return name

        def inspect(name):
            return request('GET', VOLUMES + '/' + name, 200)

        try:
            first = track(request('POST', VOLUMES + '/create', 201, {}))
            labels = {'dev.conjet.fixture': suffix}
            second = track(request('POST', API + '/volumes/create', 201,
                                   {'Name': '', 'Labels': labels}))
            self.assertEqual(inspect(second)['Labels'], {**labels, ANONYMOUS: ''})
            request('POST', VOLUMES + '/create', 201, {'Name': named, 'Labels': labels})
            volumes.add(named)
            self.assertEqual(inspect(named)['Labels'], labels)

            with alpine(self, session) as image:
                config = {'Image': image, 'Cmd': ['/bin/sleep', '60'], 'HostConfig': {
                    'NetworkMode': 'none', 'Mounts': [{'Type': 'volume', 'Target': '/proof'}],
                }}
                with container(self, session, 'conjet-anonymous-writer-' + suffix, config) as (path, _):
                    mount, = request('GET', path + '/json', 200)['Mounts']
                    name = track(inspect(mount['Name']))
                    request('POST', path + '/start', 204)
                    self.assertEqual(exec_command(self, session, path, [
                        '/bin/sh', '-c', 'printf anonymous-persistence >/proof/evidence',
                    ]), (0, b'', b''))

                session.restart_engine()
                for anonymous in (first, second, name):
                    self.assertEqual(inspect(anonymous)['Labels'][ANONYMOUS], '')
                self.assertEqual(inspect(named)['Labels'], labels)
                query = urlencode({'filters': json.dumps({'label': [ANONYMOUS]})})
                listed = request('GET', VOLUMES + '?' + query, 200)['Volumes']
                self.assertEqual({v['Name'] for v in listed} & volumes, {first, second, name})

                config['HostConfig']['Mounts'][0]['Source'] = name
                with container(self, session, 'conjet-anonymous-reader-' + suffix, config) as (path, _):
                    request('POST', path + '/start', 204)
                    self.assertEqual(exec_command(self, session, path, [
                        '/bin/cat', '/proof/evidence',
                    ]), (0, b'anonymous-persistence', b''))
        finally:
            for name in volumes:
                status, raw = session.request('DELETE', API + '/volumes/' + name)
                self.assertIn(status, (204, 404), raw)

        session.record({
            'engine_api_version': VERSION, 'generated_names_are_unique': True,
            'anonymous_and_named_labels_distinguished': True,
            'container_allocated_volume_recognized': True,
            'volume_data_and_labels_persist_after_restart': True,
        })
