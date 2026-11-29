"""Advanced platform and Docker extension conformance fixtures."""
import io
import json
import tarfile
import unittest
from urllib.parse import urlencode
import uuid

import image_archives
from support import API, alpine, container, demultiplex, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_amd64(self):
        'DC-085: Foreign-platform pull, build and execution use emulation correctly or fail explicitly before execution.'
        session = self.compatibility
        short = 'conjet-foreign-' + uuid.uuid4().hex[:12]
        image_name = 'docker.io/library/alpine'
        digest = 'sha256:4d889c14e7d5a73929ab00be2ef8ff22437e7cbc545931e52554a7b00e123d8b'
        config = 'sha256:3cb067eab609612d81b4d82ff8ad71d73482bb3059a87b642d7e14f0ed659cde'
        reference = image_name + '@' + digest
        tagged = short + ':local'
        marker = b'neutral-foreign-architecture'
        platform = 'linux/amd64'

        def refused(raw):
            detail = raw.decode(errors='replace').lower()
            self.assertRegex(detail, r'exec format error|no matching manifest|does not match the specified platform'
                                      r'|only (?:the )?linux arm64|unsupported.*(?:platform|architecture)'
                                      r'|(?:platform|architecture).*unsupported')

        def output_has_error(raw):
            rows = [json.loads(line) for line in raw.splitlines() if line.strip()]
            self.assertTrue(rows, raw)
            return any(row.get('error') or row.get('errorDetail') for row in rows)

        def run_foreign(image, expected_available):
            alias = short + ('-built' if image == tagged else '-pulled')
            target = API + '/containers/' + alias
            route = API + '/containers/create?' + urlencode({'name': alias, 'platform': platform})
            try:
                status, raw = session.request('POST', route, {
                    'Image': image, 'Cmd': ['/bin/sh', '-c', 'printf "%s\n" "$1"; uname -m',
                                            'fixture', marker.decode()],
                    'HostConfig': {'NetworkMode': 'none'},
                })
                if status != 201:
                    refused(raw)
                    self.assertEqual(session.request('GET', target + '/json')[0], 404)
                    return
                self.assertTrue(expected_available)
                status, raw = session.request('POST', target + '/start')
                if status != 204:
                    refused(raw)
                    status, detail = session.request('GET', target + '/json')
                    self.assertEqual(status, 200, detail)
                    self.assertIs(json.loads(detail)['State']['Running'], False)
                    code, output = session.request('GET', target + '/logs?stdout=true&stderr=true')
                    self.assertIn(code, (200, 404), output)
                    self.assertNotIn(marker, output)
                    return
                status, raw = session.request('POST', target + '/wait?condition=not-running')
                self.assertEqual(status, 200, raw)
                exit_code = json.loads(raw)['StatusCode']
                status, raw = session.request('GET', target + '/logs?stdout=true&stderr=true')
                self.assertEqual(status, 200, raw)
                stdout, stderr = demultiplex(self, raw)
                if exit_code == 0:
                    self.assertEqual((stdout, stderr), (marker + b'\nx86_64\n', b''))
                else:
                    # Some daemon versions acknowledge Start after the OCI
                    # shim starts, then report the kernel exec failure via logs.
                    status, raw = session.request('GET', target + '/json')
                    self.assertEqual(status, 200, raw)
                    state = json.loads(raw)['State']
                    self.assertIs(state['Running'], False)
                    self.assertEqual(state['ExitCode'], exit_code)
                    self.assertNotIn(marker, stdout + stderr)
                    refused(stderr + state.get('Error', '').encode())
            finally:
                status, raw = session.request('DELETE', target + '?force=true')
                self.assertIn(status, (204, 404), raw)

        original, _ = session.request('GET', image_archives.image_path(reference) + '/json')
        self.assertIn(original, (200, 404))
        try:
            query = {'fromImage': image_name, 'tag': digest, 'platform': platform}
            pull = type(session)(session.connection.peer(timeout=80))
            status, raw = pull.request('POST', API + '/images/create?' + urlencode(query))
            available = status == 200 and not output_has_error(raw)
            if available:
                details = image_archives.inspect(self, session, reference)
                self.assertEqual((details['Os'], details['Architecture']), ('linux', 'amd64'))
                self.assertIn(details['Id'], (digest, config))
                self.assertTrue(any(ref.endswith('@' + digest) for ref in details['RepoDigests']))
            else:
                refused(raw)
                self.assertEqual(session.request('GET', image_archives.image_path(reference) + '/json')[0],
                                 404)
            run_foreign(reference, available)

            context = io.BytesIO()
            with tarfile.open(fileobj=context, mode='w', format=tarfile.USTAR_FORMAT) as tar:
                dockerfile = (f'FROM {reference}\n'
                              'RUN test "$(uname -m)" = x86_64 && echo verified-foreign-build\n').encode()
                entry = tarfile.TarInfo('Dockerfile')
                entry.mode, entry.size = 0o644, len(dockerfile)
                tar.addfile(entry, io.BytesIO(dockerfile))
            query = {'t': tagged, 'platform': platform, 'version': '1',
                     'networkmode': 'none', 'rm': '1', 'forcerm': '1', 'nocache': '1'}
            status, raw = image_archives.transfer(self, session, 'POST',
                API + '/build?' + urlencode(query), context.getvalue())
            built = status == 200 and not output_has_error(raw)
            if built:
                self.assertIn(b'verified-foreign-build', raw)
                details = image_archives.inspect(self, session, tagged)
                self.assertEqual((details['Os'], details['Architecture']), ('linux', 'amd64'))
                run_foreign(tagged, True)
            else:
                refused(raw)
                self.assertEqual(session.request('GET', image_archives.image_path(tagged) + '/json')[0],
                                 404)
        finally:
            image_archives.clean(self, session, tagged)
            if original == 404:
                status, raw = session.request('DELETE', image_archives.image_path(reference))
                self.assertIn(status, (200, 404), raw)
        session.record({'requested_platform': platform, 'pinned_foreign_manifest': digest,
                        'foreign_pull_identity_or_explicit_refusal': True,
                        'foreign_execution_or_explicit_refusal': True,
                        'foreign_build_or_explicit_refusal': True})

    def test_plugins(self):
        'DC-086: Verify the selected engines only activate advertised drivers and clean up real workloads.'
        session = self.compatibility
        prefix = 'conjet-drivers-' + uuid.uuid4().hex[:12]
        uninstalled = prefix + '-uninstalled'
        net_name = prefix + '-network'
        net = API + '/networks/' + net_name
        vol_name = prefix + '-volume'
        vol = API + '/volumes/' + vol_name
        marker = b'driver-lifecycle-proof\n'
        candidate = session.connection.server_version['platform'] == 'Conjet Native OCI'

        # Docker's legacy plugin discovery retries an absent driver before
        # returning its failure. Keep this longer deadline on negative probes.
        discovery = type(session)(session.connection.peer(timeout=32))

        def request(method, route, statuses, body=None, *, slow=False):
            client = discovery if slow else session
            status, data = client.request(method, route, body)
            self.assertIn(status, statuses, data)
            return data

        def absent_plugin(detail):
            self.assertRegex(json.loads(detail)['message'].lower(),
                             r'driver|plugin')
            self.assertRegex(json.loads(detail)['message'].lower(),
                             r'(not (?:found|supported)|unsupported|requires|no such|only)')

        list_path = API + '/plugins'
        self.assertEqual(json.loads(request('GET', list_path, (200,))), [])
        for kind in ('volumedriver', 'networkdriver', 'logdriver'):
            filters = urlencode({'filters': json.dumps({'capability': [kind]})})
            observed = json.loads(request('GET', list_path + '?' + filters, (200,)))
            self.assertEqual(observed, [], kind)
        absent_plugin(request('GET', list_path + '/' + uninstalled + '/json', (404,)))
        info = json.loads(request('GET', API + '/info', (200,)))
        advertised = info['Plugins']
        self.assertIn('local', advertised['Volume'])
        self.assertIn('bridge', advertised['Network'])
        self.assertIsInstance(advertised['Log'], list)
        if candidate:
            self.assertEqual(set(advertised['Volume']), {'local'})
            self.assertEqual(set(advertised['Network']), {'bridge'})
            self.assertEqual(advertised['Log'], [])
            self.assertIs(info['ConjetCapabilities']['ManagedPlugins'], False)
            self.assertEqual(info['LoggingDriver'], 'conjet')
        else:
            self.assertIn(info['LoggingDriver'], advertised['Log'])
        absent_plugin(request('POST', API + '/volumes/create', (400, 404, 500, 501),
                              {'Name': prefix + '-missing', 'Driver': uninstalled}, slow=True))
        request('GET', API + '/volumes/' + prefix + '-missing', (404,))
        absent_plugin(request('POST', API + '/networks/create', (400, 404, 500, 501),
                              {'Name': prefix + '-missing', 'Driver': uninstalled}, slow=True))
        request('GET', API + '/networks/' + prefix + '-missing', (404,))

        with alpine(self, session) as image:
            target = API + '/containers/' + prefix + '-missing'
            create = API + '/containers/create?name=' + prefix + '-missing'
            try:
                status, data = discovery.request('POST', create, {
                    'Image': image, 'Cmd': ['/bin/echo', 'must-not-run'],
                    'HostConfig': {'NetworkMode': 'none', 'LogConfig': {'Type': uninstalled}},
                })
                self.assertIn(status, (201, 400, 404, 500, 501), data)
                if status == 201:
                    data = request('POST', target + '/start', (400, 404, 500, 501), slow=True)
                    state = json.loads(request('GET', target + '/json', (200,)))['State']
                    self.assertFalse(state['Running'])
                    self.assertTrue(state['StartedAt'].startswith('0001-01-01'))
                else:
                    request('GET', target + '/json', (404,))
                absent_plugin(data)
            finally:
                request('DELETE', target + '?force=true', (204, 404))

            try:
                created_volume = json.loads(request('POST', API + '/volumes/create', (201,),
                                                     {'Name': vol_name, 'Driver': 'local'}))
                self.assertEqual((created_volume['Name'], created_volume['Driver']), (vol_name, 'local'))
                request('POST', API + '/networks/create', (201,), {'Name': net_name, 'Driver': 'bridge'})
                def workload(name, shell):
                    return container(self, session, prefix + '-' + name, {
                        'Image': image, 'Cmd': ['/bin/sh', '-ec', shell],
                        'HostConfig': {'NetworkMode': net_name,
                                       'Mounts': [{'Type': 'volume', 'Source': vol_name, 'Target': '/data'}]},
                    })
                with workload('writer',
                              'printf "driver-lifecycle-proof\n" >/data/proof; exec /bin/sleep 120'
                              ) as (writer, identity):
                    request('POST', writer + '/start', (204,))
                    profile = json.loads(request('GET', net, (200,)))
                    self.assertEqual(profile['Driver'], 'bridge')
                    self.assertIn(identity, profile['Containers'])
                    code, raw, error = exec_command(self, session, writer, ['/bin/cat', '/data/proof'])
                    self.assertEqual((code, raw, error), (0, marker, b''))
                    request('DELETE', vol, (409,))
                with workload('reader', 'cat /data/proof') as (reader, _):
                    request('POST', reader + '/start', (204,))
                    result = json.loads(request('POST', reader + '/wait?condition=not-running', (200,)))
                    self.assertEqual(result['StatusCode'], 0, result)
                    logging = request('GET', reader + '/logs?stdout=true&stderr=true', (200,))
                    self.assertEqual(demultiplex(self, logging), (marker, b''))
            finally:
                request('DELETE', net, (204, 404))
                request('DELETE', vol, (204, 404))
        self.assertEqual(json.loads(request('GET', list_path, (200,))), [])
        session.record({'installed_managed_plugins': [], 'unknown_volume_network_log_drivers_rejected': True,
                        'local_volume_use_remove_reopen': True, 'bridge_driver_real_attachment': True,
                        'default_log_driver_captured_persisted_volume_bytes': True})

    def test_gpu_cdi(self):
        'DC-087: Advertised GPU or CDI devices perform a real workload; unavailable hardware is not reported as supported.'
        session = self.compatibility
        name = 'conjet-accelerator-' + uuid.uuid4().hex[:16]
        marker = b'neutral-device-workload'
        status, raw = session.request('GET', API + '/info')
        self.assertEqual(status, 200, raw)
        info = json.loads(raw)
        runtime_names = {key.lower() for key in (info.get('Runtimes') or {})}
        self.assertTrue(runtime_names.isdisjoint({'nvidia', 'rocm'}), runtime_names)
        self.assertFalse(info.get('GPUDevices') or info.get('Accelerators'), info.keys())

        with alpine(self, session) as image:
            command = ['/bin/echo', marker.decode()]
            for kind, request in (
                    ('gpu', {'Driver': 'nvidia', 'Count': 1, 'Capabilities': [['gpu']]}),
                    ('cdi', {'Driver': 'cdi', 'DeviceIDs': [f'fixture.example/gpu={name}']})):
                alias = f'{name}-{kind}'
                base = API + '/containers/' + alias
                try:
                    status, raw = session.request('POST', API + '/containers/create?name=' + alias, {
                        'Image': image, 'Cmd': command, 'HostConfig': {
                            'NetworkMode': 'none', 'DeviceRequests': [request],
                        },
                    })
                    self.assertIn(status, (201, 400, 403, 500, 501), raw)
                    if status == 201:
                        status, raw = session.request('POST', base + '/start')
                        self.assertIn(status, (400, 403, 500, 501), raw)
                        detail = json.loads(raw)['message'].lower()
                        status, raw = session.request('GET', base + '/json')
                        self.assertEqual(status, 200, raw)
                        state = json.loads(raw)['State']
                        self.assertIs(state['Running'], False)
                        self.assertTrue(state['StartedAt'].startswith('0001-01-01'))
                        status, raw = session.request('GET', base + '/logs?stdout=true&stderr=true')
                        self.assertIn(status, (200, 404), raw)
                        self.assertNotIn(marker, raw)
                    else:
                        detail = json.loads(raw)['message'].lower()
                        self.assertEqual(session.request('GET', base + '/json')[0], 404)
                    self.assertRegex(detail, r'device|nvidia|cdi')
                    self.assertRegex(detail, r'unsupported|not supported|could not select|unresolv|not found')
                finally:
                    status, raw = session.request('DELETE', base + '?force=true')
                    self.assertIn(status, (204, 404), raw)

            with container(self, session, name + '-cpu', {
                    'Image': image, 'Cmd': ['/bin/sleep', '120'],
                    'HostConfig': {'NetworkMode': 'none'},
            }) as (path, _):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)
                self.assertEqual(exec_command(self, session, path, command), (0, marker + b'\n', b''))
        session.record({'accelerators_advertised': False, 'missing_gpu_refused_before_start': True,
                        'missing_cdi_device_refused_before_start': True, 'cpu_control': marker.decode()})

    def test_rootless_checkpoint(self):
        'DC-088: Independently verify rootless declaration and checkpoint refusal with a live control.'
        session = self.compatibility
        candidate = session.connection.server_version['platform'] == 'Conjet Native OCI'
        status, raw = session.request('GET', API + '/info')
        self.assertEqual(status, 200, raw)
        info = json.loads(raw)
        verified = set()
        with self.subTest(capability='rootless'):
            self.assertIsInstance(info['SecurityOptions'], list)
            options = {option.split(',', 1)[0] for option in info['SecurityOptions']}
            self.assertNotIn('name=rootless', options)
            if candidate:
                self.assertIs(info['ConjetCapabilities']['RootlessEngine'], False)
                self.assertIs(info['ConjetCapabilities']['MappedWorkloadUsers'], True)
            verified.add('rootless')

        with self.subTest(capability='checkpoint'):
            marker = 'checkpoint-control-' + uuid.uuid4().hex[:12]
            checkpoint = marker + '-state'
            with alpine(self, session) as image, container(self, session, marker, {
                    'Image': image, 'Cmd': ['/bin/sleep', '120'],
                    'HostConfig': {'NetworkMode': 'none'},
            }) as (target, identity):
                def state():
                    status, raw = session.request('GET', target + '/json')
                    self.assertEqual(status, 200, raw)
                    data = json.loads(raw)
                    self.assertEqual(data['Id'], identity)
                    return data['State']

                def unsupported(status, raw):
                    if candidate:
                        self.assertEqual(status, 501, raw)
                        self.assertIn('checkpoint', json.loads(raw)['message'].lower())
                    else:
                        self.assertIn(status, (400, 403, 404, 500, 501), raw)
                        self.assertRegex(json.loads(raw)['message'].lower(),
                                         r'checkpoint|experimental|page not found')

                before = state()
                self.assertIs(before['Running'], False)
                self.assertTrue(before['StartedAt'].startswith('0001-01-01'))
                unsupported(*session.request('POST', target + '/start?checkpoint=' + checkpoint))
                self.assertEqual(state(), before)
                status, raw = session.request('POST', target + '/start')
                self.assertEqual(status, 204, raw)
                self.assertEqual(exec_command(self, session, target, ['/bin/echo', marker]),
                                 (0, (marker + '\n').encode(), b''))
                active = state()
                self.assertIs(active['Running'], True)
                code, output, error = exec_command(self, session, target,
                                                     ['/bin/cat', '/proc/self/uid_map'])
                self.assertEqual((code, error), (0, b''), output)
                (container_uid, mapped_uid, width), = [list(map(int, row.split()))
                                                       for row in output.splitlines()]
                self.assertEqual(container_uid, 0)
                if candidate:
                    self.assertGreater(mapped_uid, 0)
                    self.assertGreaterEqual(width, 65536)
                else:
                    self.assertEqual((mapped_uid, width), (0, 4294967295))
                for method, route, body in (
                    ('POST', '/checkpoints', {'CheckpointID': checkpoint, 'Exit': True}),
                    ('GET', '/checkpoints', None),
                    ('DELETE', '/checkpoints/' + checkpoint, None),
                ):
                    unsupported(*session.request(method, target + route, body))
                self.assertEqual(state(), active)
                self.assertEqual(exec_command(self, session, target, ['/bin/echo', marker]),
                                 (0, (marker + '\n').encode(), b''))
            self.assertIs(info['ExperimentalBuild'], False)
            if candidate:
                self.assertIs(info['ConjetCapabilities']['CheckpointRestore'], False)
            verified.add('checkpoint')
        if verified == {'rootless', 'checkpoint'}:
            session.record({'selected_engine_rootless': False, 'selected_engine_checkpoint': False,
                            'checkpoint_restore_refused_before_start': True,
                            'checkpoint_snapshot_left_process_unchanged': True})
