"""Compare label-scoped volume pruning against the pinned Docker Engine."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


VERSION = '1.57'
VOLUMES = f'/v{VERSION}/volumes'


class CompatibilityTests(unittest.TestCase):
    def test_volume_prune(self):
        session = self.compatibility
        suffix = uuid4().hex[:12]
        label = {'dev.conjet.prune': suffix}
        selector = [f'dev.conjet.prune={suffix}']
        names = set()

        def call(method, path, status, body=None):
            code, raw = session.request(method, path, body)
            self.assertEqual(code, status, (method, path, raw))
            return json.loads(raw) if raw else None

        def create(name='', labels=label):
            volume = call('POST', VOLUMES + '/create', 201, {'Name': name, 'Labels': labels})['Name']
            names.add(volume)
            return volume

        def prune(api, filters, expected=None, size=None):
            query = urlencode({'filters': json.dumps(filters)})
            data = call('POST', api + '/volumes/prune?' + query, 400 if expected is None else 200)
            if expected is None:
                self.assertTrue(data['message'])
            else:
                self.assertCountEqual(data['VolumesDeleted'], expected)
                self.assertEqual(data['SpaceReclaimed'], size)

        def spec(image, volume):
            return {'Image': image, 'Cmd': ['/bin/sleep', '60'], 'HostConfig': {
                'NetworkMode': 'none',
                'Mounts': [{'Type': 'volume', 'Source': volume, 'Target': '/proof'}],
            }}

        try:
            orphan = create()
            protected = create()
            named = create('conjet-prune-named-' + suffix)
            excluded = create(labels={**label, 'dev.conjet.keep': 'true'})
            outside = create('conjet-prune-outside-' + suffix, {})
            with alpine(self, session) as image:
                with container(self, session, 'conjet-prune-writer-' + suffix,
                               spec(image, orphan)) as (path, _):
                    call('POST', path + '/start', 204)
                    self.assertEqual(exec_command(self, session, path, ['/bin/sh', '-c',
                        'cd /proof && printf data >chunk && ln chunk hard && ln -s chunk symbolic',
                    ]), (0, b'', b''))
                with container(self, session, 'conjet-prune-protected-' + suffix,
                               spec(image, protected)) as (path, _):
                    prune('/v' + VERSION, {'unexpected': ['true']})
                    prune('/v' + VERSION, {'label': selector, 'label!': ['dev.conjet.keep']}, [orphan], 9)
                    call('GET', VOLUMES + '/' + orphan, 404)
                    for volume in (named, protected, excluded, outside):
                        call('GET', VOLUMES + '/' + volume, 200)
                    prune('/v' + VERSION, {
                        'label': selector, 'label!': ['dev.conjet.keep'], 'all': [],
                    }, [], 0)
                    prune(API, {'label': selector, 'label!': [], 'all': ['true']}, [], 0)
                    prune(API, {'label': selector, 'all': ['true', 'false']})
                    prune(API, {'label': selector, 'all': ['true', 'true']}, [named, excluded], 0)
                    call('GET', VOLUMES + '/' + protected, 200)
                    call('GET', VOLUMES + '/' + outside, 200)
                    call('POST', path + '/start', 204)
                prune('/v' + VERSION, {'label': selector}, [protected], 0)
        finally:
            for volume in names:
                code, raw = session.request('DELETE', API + '/volumes/' + volume)
                self.assertIn(code, (204, 404), raw)

        session.record({
            'engine_api_version': VERSION, 'anonymous_default_and_named_all': True,
            'label_and_exclusion_filters': True, 'referenced_and_outside_volumes_survive': True,
            'space_reclaimed': 9, 'empty_prune_reports_zero': True,
        })
