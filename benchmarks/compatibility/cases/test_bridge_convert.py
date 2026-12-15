"""Run the official Kubernetes transformation through owned bind directories."""

import hashlib
import json
import tempfile
import unittest
import uuid
from contextlib import closing, nullcontext
from pathlib import Path
from urllib.parse import quote

from support import API, alpine, container, exec_command
from test_bridge_create import ARM64
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_kubernetes_model(self):
        session = self.compatibility
        project = 'conjet-bridge-model'
        # Pull the exact architecture-specific manifest on both cold runs.
        transformer = 'docker/compose-bridge-kubernetes@' + ARM64
        image_path = API + '/images/' + quote(transformer, safe='')
        platform = session.connection.server_version['platform']
        if platform == 'Docker Engine - Community':
            shared = session.connection.root / 'bridge-binds'
            self.assertTrue((shared / '.mount-witness').is_file())
        else:
            shared = session.bind_fixture_root()
        with tempfile.TemporaryDirectory(dir=shared) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            conf = root / 'docker'
            plugins = conf / 'cli-plugins'
            plugins.mkdir(parents=True, mode=0o700)
            for name in ('docker', 'compose'):
                program, expected = CLIENTS[name]
                with Path(program).open('rb') as stream:
                    self.assertEqual(hashlib.file_digest(stream, 'sha256').hexdigest(), expected)
                if name == 'compose':
                    (plugins / 'docker-compose').symlink_to(program)
            fixture = root / 'compose.json'
            fixture.write_text(json.dumps({'services': {'web': {
                'image': image, 'ports': ['8080:80'], 'volumes': ['storage:/srv/data'],
                'command': ['/bin/sleep', '90'],
            }}, 'volumes': {'storage': {}}}))
            env = {'HOME': str(root), 'DOCKER_CONFIG': str(conf), 'TMPDIR': str(root),
                   'PATH': '/usr/bin:/bin'}

            def assert_cold():
                status, raw = session.request('GET', image_path + '/json')
                self.assertEqual(status, 404, raw)

            def remove_transformer():
                status, raw = session.request('DELETE', image_path)
                self.assertIn(status, (200, 404), raw)

            def parse(output):
                documents = []
                for manifest in sorted(output.rglob('*.yaml')):
                    result = session.run_host(['/opt/homebrew/bin/yq', '-o=json', '.', manifest],
                                              cwd=root, env=env, timeout=8)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    decoder = json.JSONDecoder()
                    data = result.stdout.decode().strip()
                    while data:
                        value, end = decoder.raw_decode(data)
                        self.assertIsInstance(value, dict)
                        documents.append(value)
                        data = data[end:].strip()
                return documents

            expectations = []
            assert_cold()
            try:
                for busy in (False, True):
                    if busy:
                        # Force Bridge's own pull path again while the sibling
                        # uses its original Alpine root.
                        remove_transformer()
                        assert_cold()
                    holder = (container(self, session, 'conjet-bridge-sibling-' + uuid.uuid4().hex[:8], {
                        'Image': image, 'Cmd': ['/bin/sleep', '90'],
                        'HostConfig': {'NetworkMode': 'none'},
                    }) if busy else nullcontext())
                    with holder as active:
                        if active:
                            status, raw = session.request('POST', active[0] + '/start')
                            self.assertEqual(status, 204, raw)
                        output = root / ('busy' if busy else 'idle')
                        output.mkdir(mode=0o755)
                        args = [CLIENTS['docker'][0], '--host', f'unix://{session.connection.endpoint}',
                                'compose', '--project-name', project, '--file', fixture, 'bridge', 'convert',
                                '--transformation', transformer, '--output', output, '--yes']
                        with closing(session.connection.peer()) as peer:
                            peer.connect()
                        result = session.run_host(args, cwd=root, env=env, timeout=65)
                        self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
                        docs = parse(output)
                        deployment, = [doc for doc in docs if doc['kind'] == 'Deployment']
                        volumes = deployment['spec']['template']['spec']['volumes']
                        claim, = [dict_['persistentVolumeClaim']['claimName'] for dict_ in volumes
                                  if 'persistentVolumeClaim' in dict_]
                        claims = [doc for doc in docs if doc['kind'] == 'PersistentVolumeClaim'
                                  and doc['metadata']['name'] == claim
                                  and doc['metadata'].get('labels', {}).get('com.docker.compose.volume') == 'storage'
                                  and doc['spec'].get('accessModes')]
                        self.assertEqual(len(claims), 1, [(doc['kind'], doc.get('metadata')) for doc in docs])
                        workload, = deployment['spec']['template']['spec']['containers']
                        self.assertEqual(workload['image'].removeprefix('docker.io/'), image.removeprefix('docker.io/'))
                        self.assertTrue(any(mount['mountPath'] == '/srv/data' for mount in workload['volumeMounts']))
                        services = [doc for doc in docs if doc['kind'] == 'Service']
                        labels = deployment['spec']['template']['metadata']['labels']
                        container_ports = {port.get('name'): port['containerPort'] for port in workload['ports']}
                        links = set()
                        for service in services:
                            selector = service['spec'].get('selector', {})
                            if selector and all(labels.get(key) == value for key, value in selector.items()):
                                for port in service['spec']['ports']:
                                    target = port['targetPort']
                                    links.add((port['port'], container_ports.get(target, target)))
                        self.assertEqual(links, {(80, 80), (8080, 80)})
                        if active:
                            self.assertEqual(exec_command(self, session, active[0],
                                                         ['/bin/busybox', 'echo', 'sibling-live']),
                                             (0, b'sibling-live\n', b''))
                        expectations.append({'service_port_links': sorted(links), 'mount_path': '/srv/data',
                                             'claim_linked': True, 'image': workload['image'].removeprefix('docker.io/')})
            finally:
                remove_transformer()
        self.assertEqual(expectations[0], expectations[1])
        session.record({'manifests': expectations[0], 'sibling_preserved': True, 'cold_pulls': 2})
