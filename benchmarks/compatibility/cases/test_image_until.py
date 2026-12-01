"""Compare the until cutoff against image record and tag creation times."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API, alpine


class CompatibilityTests(unittest.TestCase):
    def test_until_uses_image_record_times(self):
        session = self.compatibility
        repo = 'conjet-image-until-' + uuid4().hex[:12]
        first, later, replacement = (repo + ':' + tag for tag in ('first', 'later', 'replacement'))
        label = 'io.conjet.compatibility.scope'

        def list_tags(cutoffs, expected_status=200, **filters):
            filters.update(until=cutoffs, label=[f'{label}={repo}'])
            path = API + '/images/json?' + urlencode({'filters': json.dumps(filters)})
            status, raw = session.request('GET', path)
            self.assertEqual(status, expected_status, raw)
            if status == 200:
                return {row['Id']: set(row['RepoTags'] or ()) for row in json.loads(raw)}

        def daemon_time():
            status, raw = session.request('GET', API + '/info')
            self.assertEqual(status, 200, raw)
            return json.loads(raw)['SystemTime']

        def tag(source, name):
            path = image_archives.image_path(source) + '/tag?' + urlencode({'repo': repo, 'tag': name})
            self.assertEqual(session.request('POST', path)[0], 201)

        with alpine(self, session) as image:
            (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, image))
            configs = {}
            for name in (first, replacement):
                variant = json.loads(image_archives.variant(config, name))
                variant['created'] = '1999-12-30T05:00:00Z'
                variant['config']['Labels'] = {label: repo} if name == first else {}
                configs[name] = json.dumps(variant, sort_keys=True, separators=(',', ':')).encode()
            archive_ids = []
            try:
                image_archives.load(self, session, image_archives.build_archive(configs, layers))
                identities = {}
                for name in configs:
                    detail = image_archives.inspect(self, session, name)
                    identities[name] = detail['Id']
                    archive_ids.append(next((digest for digest in detail.get('RepoDigests') or ()
                                             if digest.startswith('conjet.local/archive@')), detail['Id']))
                identity = identities[first]
                self.assertNotEqual(identity, identities[replacement])

                self.assertEqual(list_tags(['2000-01-01']), {})
                self.assertEqual(list_tags(['24h']), {})
                between = daemon_time()

                # The first record already exists at the cutoff. The later
                # alias is created after it. Reapplying the first tag is a no-op.
                tag(first, 'later')
                tag(first, 'first')
                self.assertEqual(list_tags([between]), {identity: {first}})
                self.assertEqual(list_tags(['-1h']), {identity: {first, later}})
                self.assertEqual(list_tags(['-1h', between]), {identity: {first}})
                self.assertEqual(list_tags([between], reference=[later]), {})
                list_tags(['no-such-time'], expected_status=400)

                status, raw = session.request('DELETE', image_archives.image_path(later))
                self.assertEqual(status, 200, raw)
                before_retarget = daemon_time()
                tag(replacement, 'first')
                self.assertEqual(list_tags([before_retarget], dangling=['true']), {})
                self.assertEqual(list_tags(['-1h'], dangling=['true']), {identity: set()})
            finally:
                for name in [later, first, replacement, *archive_ids]:
                    status, raw = session.request('DELETE', image_archives.image_path(name))
                    self.assertIn(status, (200, 404), raw)
        session.record({'record_clock_not_oci': True, 'alias_cutoff': True, 'same_tag_preserves_cutoff': True,
                        'duration_and_absolute_cutoffs': True, 'intersected_cutoffs': True, 'bad_cutoff_400': True,
                        'dangling_record_clock': True})
