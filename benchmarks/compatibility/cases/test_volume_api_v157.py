"""Check the local named-volume lifecycle on explicit Engine API 1.57."""

from datetime import datetime
import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


VERSION = '1.57'
VOLUMES = f'/v{VERSION}/volumes'


class CompatibilityTests(unittest.TestCase):
    def test_local_volume_lifecycle_v157(self):
        session = self.compatibility
        suffix = uuid4().hex[:12]
        name = f'conjet-v157-volume-{suffix}'
        labels = {'dev.conjet.fixture.api-version': suffix}
        target = VOLUMES + '/' + name

        def request(method, path, status, body=None):
            actual, raw = session.request(method, path, body)
            self.assertEqual(actual, status, (method, path, raw))
            if status == 204:
                self.assertEqual(raw, b'')
                return None
            return json.loads(raw)

        def inspect(data):
            for key, expected in (('Name', name), ('Driver', 'local'),
                                  ('Scope', 'local'), ('Labels', labels), ('Options', None)):
                self.assertEqual(data[key], expected)
            self.assertTrue(data['Mountpoint'].startswith('/'))
            self.assertIsNotNone(datetime.fromisoformat(data['CreatedAt']).utcoffset())
            return data['CreatedAt']

        def list_volumes(api, filters, expected):
            query = urlencode({'filters': json.dumps({**label_filter, **filters})})
            endpoint = api + '/volumes?' + query
            if expected is None:
                self.assertTrue(request('GET', endpoint, 400)['message'])
            else:
                volumes = request('GET', endpoint, 200)['Volumes']
                self.assertCountEqual([volume['Name'] for volume in volumes], expected)

        label_filter = {'label': [f'{key}={value}' for key, value in labels.items()]}
        try:
            self.assertTrue(request('GET', target, 404)['message'])
            created = request('POST', VOLUMES + '/create', 201,
                              {'Name': name, 'Driver': 'local', 'Labels': labels})
            created_at = inspect(created)
            self.assertEqual(inspect(request('GET', target, 200)), created_at)
            self.assertEqual(inspect(request('GET', API + '/volumes/' + name, 200)), created_at)
            filters = urlencode({'filters': json.dumps(label_filter)})
            filtered = request('GET', VOLUMES + '?' + filters, 200)
            volume, = filtered['Volumes']
            self.assertEqual(inspect(volume), created_at)
            self.assertIsNone(filtered['Warnings'])
            for api in (API, '/v' + VERSION):
                list_volumes(api, {'name': [name], 'driver': ['local']}, [name])
                list_volumes(api, {'name': [f'volume-{suffix[:6]}[0-9a-f]{{6}}$', '['],
                                   'dangling': ['true']}, [name])
                list_volumes(api, {'name': ['[']}, [])
                list_volumes(api, {'driver': ['conjet-missing-' + suffix]}, [])
                list_volumes(api, {'dangling': ['false']}, [])
                list_volumes(api, {'dangling': ['true', 'false']}, None)

            commands = {'Image': None, 'Cmd': ['/bin/sleep', '45'],
                        'HostConfig': {'NetworkMode': 'none', 'Mounts': [
                            {'Type': 'volume', 'Source': name, 'Target': '/proof'},
                        ]}}
            with alpine(self, session) as image:
                commands['Image'] = image
                with container(self, session, 'conjet-v157-owner-' + suffix, commands) as (path, _):
                    request('POST', path + '/start', 204)
                    self.assertEqual(exec_command(self, session, path, [
                        '/bin/sh', '-c', 'printf shared-volume >/proof/evidence',
                    ]), (0, b'', b''))
                    self.assertTrue(request('DELETE', target + '?force=true', 409)['message'])
                    self.assertEqual(exec_command(self, session, path, [
                        '/bin/cat', '/proof/evidence',
                    ]), (0, b'shared-volume', b''))
                    request('POST', path + '/stop?t=0', 204)
                    self.assertEqual(request('GET', path + '/json', 200)['State']['Status'], 'exited')
                    for api in (API, '/v' + VERSION):
                        list_volumes(api, {'dangling': ['false']}, [name])
                        list_volumes(api, {'dangling': ['true']}, [])
            request('DELETE', target, 204)
            self.assertTrue(request('GET', target, 404)['message'])
            self.assertTrue(request('DELETE', target, 404)['message'])
            request('DELETE', target + '?force=true', 204)
        finally:
            status, raw = session.request('DELETE', API + '/volumes/' + name)
            self.assertIn(status, (204, 404), raw)

        session.record({
            'engine_api_version': VERSION, 'named_local_volume_created': True,
            'label_filter_and_inspect_match': True, 'visible_to_legacy_api': True,
            'volume_list_filters_checked_on_1_44_and_1_57': True,
            'force_protects_live_volume_data': True, 'delete_and_missing_statuses_match': True,
        })
