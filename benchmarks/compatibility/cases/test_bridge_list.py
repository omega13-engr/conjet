"""Verify the label query used by the official Compose Bridge client."""

import json
from pathlib import Path
import tempfile
import unittest
from urllib.parse import urlencode
import uuid

import image_archives
from support import API, alpine
from test_compose import compose_command


class CompatibilityTests(unittest.TestCase):
    def test_transformation_filters(self):
        session = self.compatibility
        project = 'conjet-bridge-' + uuid.uuid4().hex[:10]
        labelled, ordinary = project + '-transformer:local', project + '-ordinary:local'
        label = 'com.docker.compose.bridge'
        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            compose = compose_command(self, session.connection, root, project, ())
            commands = ('bridge', 'transformations')

            def cli(*args):
                result = compose(*commands, *args)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout.splitlines()

            def query(**filters):
                query = urlencode({'filters': json.dumps(filters)})
                code, raw = session.request('GET', API + '/images/json?' + query)
                self.assertEqual(code, 200, raw)
                return json.loads(raw)

            self.assertEqual(cli('list', '--quiet'), [])
            (_, new_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, image))
            variants = {}
            for tag, value in ((labelled, 'transformation'), (ordinary, 'something-else')):
                conf = json.loads(image_archives.variant(new_config, value))
                conf['config']['Labels'] = {label: value}
                variants[tag] = json.dumps(conf, sort_keys=True).encode()
            try:
                image_archives.load(self, session, image_archives.build_archive(variants, layers))
                self.assertEqual(cli('list', '--quiet'), [labelled])
                self.assertEqual(cli('ls', '--quiet'), [labelled])
                rows = query(reference=[project + '*:local'])
                self.assertEqual(sorted(tag for row in rows for tag in row['RepoTags']),
                                 sorted([labelled, ordinary]))
                row, = query(label=[label + '=transformation'], reference=[project + '*:local'])
                self.assertEqual(row['RepoTags'], [labelled])
                self.assertEqual(row['Labels'][label], 'transformation')
                self.assertEqual(query(label=[label + '=transformation'], reference=[ordinary]), [])
            finally:
                image_archives.clean(self, session, labelled)
                image_archives.clean(self, session, ordinary)
        session.record({'empty_list': True, 'list_and_alias': True,
                        'tag_glob_and_label_intersection': True, 'excluded_non_transformer': True})
