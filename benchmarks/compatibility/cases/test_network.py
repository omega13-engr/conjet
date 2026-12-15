"""Network conformance fixtures and pending contracts."""

from contextlib import ExitStack, contextmanager
import base64
import hashlib
import io
import ipaddress
import json
import os
from pathlib import Path
import select
import shutil
import tarfile
from tempfile import TemporaryDirectory
import time
import unittest
import uuid

import image_archives
from support import API, alpine, container, demultiplex, exec_command, pinned_image
from test_compose import compose_command


# Both differential lanes must report the same executable digest.
DNS_PROBE_DIGESTS = {
    '37f8aa653cd176147ce89cc8d353b557ca807fbec46a2b74bcd5490182a3736c',
    '627e646b0bd1362cab35897b3d7678349eb6d669b7b2a78dba29d17cdac4e037',  # Go 1.27.5
}


def dns_probe(session, source, root, cache, env):
    supplied = os.environ.get('CONJET_COMPAT_DNS_PROBE')
    if supplied:
        probe = Path(supplied)
        if probe.resolve(strict=True) != probe or not probe.is_relative_to(session.connection.root.parent):
            raise ValueError('DNS probe must be a canonical path inside ExternalSSD scratch')
    else:
        probe = root / 'probe'
        for name in ('go.mod', 'go.sum', 'main.go'):
            shutil.copyfile(source / name, root / name)
        result = session.run_host([
            '/opt/homebrew/bin/go', 'build', '-mod=readonly', '-trimpath', '-buildvcs=false',
            '-ldflags=-s -w -buildid=', '-o', probe, '.',
        ], cwd=root, env={
            **env, 'GOCACHE': str(cache), 'GOENV': 'off', 'GOTOOLCHAIN': 'local',
            'GOOS': 'linux', 'GOARCH': 'arm64', 'CGO_ENABLED': '0',
        }, timeout=15)
        if result.returncode:
            raise RuntimeError(f'DNS probe compilation failed: {result.stderr!r}')
    if not probe.is_file():
        raise ValueError('expected a regular DNS probe file')
    limit = 16 * 1024 * 1024
    with probe.open('rb') as stream:
        payload = stream.read(limit)
    digest = hashlib.sha256(payload).hexdigest()
    if len(payload) >= limit or digest not in DNS_PROBE_DIGESTS:
        raise ValueError(f'unrecognized DNS probe build: {digest}')
    return payload, digest


class CompatibilityTests(unittest.TestCase):
    def test_project_dns(self):
        'DC-051: Two Compose projects with the same service names resolve and connect only to their own peers.'
        session = self.compatibility
        prefix = 'conjet-dns-' + uuid.uuid4().hex[:10]

        @contextmanager
        def project(root, suffix, marker, image):
            name = f'{prefix}-{suffix}'
            paths = {service: API + f'/containers/{name}-{service}-1'
                     for service in ('web', 'client')}
            network = f'{name}_default'
            network_path = API + '/networks/' + network
            root.mkdir()
            handler = (
                '#!/bin/sh\n'
                'while IFS= read -r header && [ "$header" != "$(printf "\\r")" ]; do :; done\n'
                f'printf "HTTP/1.0 200 OK\\r\\nContent-Length: {len(marker)}\\r\\n\\r\\n{marker}"\n'
            )
            (root / 'compose.json').write_text(json.dumps({
                'services': {
                    'web': {
                        'image': image, 'pull_policy': 'never',
                        'command': ['/bin/sh', '-c',
                                    'printf %s "$$1" >/tmp/reply && chmod 755 /tmp/reply '
                                    '&& exec /bin/busybox nc -ll -p 8080 -e /tmp/reply',
                                    'fixture-web', handler.replace('$', '$$')],
                    },
                    'client': {'image': image, 'pull_policy': 'never', 'command': ['/bin/sleep', '120']},
                },
                'networks': {'default': {'internal': True}},
            }))
            call = compose_command(self, session.connection, root, name, ('-f', 'compose.json'))
            try:
                started = call('up', '--detach', '--wait', '--wait-timeout', '12')
                self.assertEqual(started.returncode, 0, started.stderr)
                status, raw = session.request('GET', network_path)
                self.assertEqual(status, 200, raw)
                net = json.loads(raw)
                self.assertIs(net['Internal'], True)
                addresses = {}
                for service, path in paths.items():
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    attachments = json.loads(raw)['NetworkSettings']['Networks']
                    self.assertEqual(list(attachments), [network])
                    self.assertEqual(attachments[network]['NetworkID'], net['Id'])
                    addresses[service] = attachments[network]['IPAddress']
                    self.assertEqual(ipaddress.ip_address(addresses[service]).version, 4)
                yield name, paths, net['Id'], addresses
            finally:
                try:
                    removed = call('down', '--timeout', '0')
                    self.assertEqual(removed.returncode, 0, removed.stderr)
                    for path in paths.values():
                        self.assertEqual(session.request('GET', path + '/json')[0], 404)
                    self.assertEqual(session.request('GET', network_path)[0], 404)
                finally:
                    for path in paths.values():
                        status, raw = session.request('DELETE', path + '?force=true')
                        self.assertIn(status, (204, 404), raw)
                    status, raw = session.request('DELETE', network_path)
                    self.assertIn(status, (204, 404), raw)

        def get(path, host):
            return exec_command(self, session, path, ['/bin/busybox', 'wget', '-q', '-T', '1',
                                                      '-O', '-', f'http://{host}:8080/'])

        def lookup(path, host):
            code, out, err = exec_command(self, session, path, [
                '/bin/busybox', 'nslookup', '-type=A', host,
            ])
            answers = [line.partition(b':')[2].strip().decode()
                       for line in out.partition(b'\n\n')[2].splitlines()
                       if line.startswith(b'Address:')]
            return code, answers, out + err

        with TemporaryDirectory(dir=session.connection.root) as temporary, alpine(self, session) as image:
            root = Path(temporary)
            markers = ('neutral-project-alpha', 'neutral-project-beta')
            with project(root / 'alpha', 'alpha', markers[0], image) as alpha:
                with project(root / 'beta', 'beta', markers[1], image) as beta:
                    self.assertNotEqual(alpha[2], beta[2])
                    self.assertNotEqual(alpha[3]['web'], beta[3]['web'])
                    for marker, local, other in ((markers[0], alpha, beta), (markers[1], beta, alpha)):
                        client = local[1]['client']
                        deadline = time.monotonic() + 5
                        result = get(client, 'web')
                        while result[0] and time.monotonic() < deadline:
                            time.sleep(0.1)
                            result = get(client, 'web')
                        self.assertEqual(result, (0, marker.encode(), b''))
                        for host in ('web', local[0] + '-web-1'):
                            code, answers, detail = lookup(client, host)
                            self.assertEqual(code, 0, detail)
                            self.assertIn(local[3]['web'], answers, detail)
                            self.assertNotIn(other[3]['web'], answers, detail)
                        code, answers, detail = lookup(client, other[0] + '-web-1')
                        self.assertNotEqual(code, 0, detail)
                        self.assertFalse(answers, detail)
                        self.assertRegex(detail, rb'NXDOMAIN|No answer|SERVFAIL')
                        code, out, _ = get(client, other[3]['web'])
                        self.assertNotEqual(code, 0)
                        self.assertEqual(out, b'')
                self.assertEqual(get(alpha[1]['client'], 'web'),
                                 (0, markers[0].encode(), b''))

        session.record({'service_alias_results': list(markers), 'container_aliases_match': True,
                        'peer_survives_other_network_removal': True,
                        'cross_project_dns_and_address_blocked': True})

    def test_application_dns(self):
        'DC-052: Go gRPC, Node and JVM resolvers reach a named service over sustained requests.'
        session = self.compatibility
        prefix = 'conjet-dns-clients-' + uuid.uuid4().hex[:12]
        network = prefix + '-net'
        network_path = API + '/networks/' + network
        server_name = 'fixture-dns-server'
        program = '/tmp/conjet-dns-fixture'
        source = Path(__file__).resolve().parents[1] / 'fixtures' / 'dns_clients'
        verified = {}

        def spec(image, argv, alias=None):
            endpoint = {'Aliases': [alias]} if alias is not None else {}
            return {'Image': image, 'Entrypoint': argv[:1], 'Cmd': argv[1:],
                    'HostConfig': {'NetworkMode': network},
                    'NetworkingConfig': {'EndpointsConfig': {network: endpoint}}}

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        with TemporaryDirectory(dir=session.connection.root) as temporary, ExitStack() as resources:
            root = Path(temporary)
            home, cache, tool_tmp = (root / name for name in ('home', 'cache', 'tmp'))
            for directory in (home, cache, tool_tmp):
                directory.mkdir()
            env = {'HOME': str(home), 'PATH': '/usr/bin:/bin', 'TMPDIR': str(tool_tmp)}
            payload, go_checksum = dns_probe(session, source, root, cache, env)
            prepared_java = os.environ.get('CONJET_COMPAT_DNS_CLASS')
            if prepared_java:
                compiled = Path(prepared_java)
                self.assertEqual(compiled.resolve(strict=True), compiled)
                self.assertTrue(compiled.is_relative_to(session.connection.root.parent))
                self.assertTrue(compiled.is_file())
                self.assertLess(compiled.stat().st_size, 65536)
                bytecode = compiled.read_bytes()
                self.assertEqual(hashlib.sha256(bytecode).hexdigest(),
                                 '093072a47248dcfc1fe30b7781fca67c6cda43d4be44e5b0af4c75c8b5e6e6d6')
            else:
                compile_java = session.run_host([
                    '/opt/homebrew/opt/openjdk@25/bin/javac', '--release', '21', '-g:none',
                    '-d', root, source / 'DnsProbe.java',
                ], cwd=root, env=env, timeout=15)
                self.assertEqual(compile_java.returncode, 0, compile_java.stderr)

                bytecode = (root / 'DnsProbe.class').read_bytes()

            base = resources.enter_context(alpine(self, session))
            node = resources.enter_context(pinned_image(
                self, session, 'node',
                'sha256:286344ef340c151df65af44a8c8cf2996c1783073d49b88fabcf90a56ea82023'))
            java = resources.enter_context(pinned_image(
                self, session, 'eclipse-temurin',
                'sha256:506274bb45eb6054637f51bd818337a358a04d7b41223810feef596a2d8e6f24'))
            # Publish an immutable executable before creating the listener; the
            # worker starts it as PID 1 and the CLI must stop it on removal.
            (_, config, layers), = image_archives.records(
                self, image_archives.saved(self, session, base))
            tag = prefix + ':probe'
            built = io.BytesIO()
            with tarfile.open(fileobj=built, mode='w', format=tarfile.USTAR_FORMAT) as archive:
                entry = tarfile.TarInfo(program.lstrip('/'))
                entry.mode, entry.size = 0o755, len(payload)
                archive.addfile(entry, io.BytesIO(payload))
            layer = built.getvalue()
            metadata = json.loads(config)
            metadata['rootfs']['diff_ids'].append('sha256:' + hashlib.sha256(layer).hexdigest())
            metadata['history'].append({'created_by': 'neutral gRPC and HTTP fixture'})
            resources.callback(image_archives.clean, self, session, tag)
            image_archives.load(self, session, image_archives.build_archive(
                {tag: json.dumps(metadata).encode()}, [*layers, layer]))
            try:
                status, raw = session.request('POST', API + '/networks/create',
                                              {'Name': network, 'Driver': 'bridge', 'Internal': True})
                self.assertEqual(status, 201, raw)
                with ExitStack() as workloads:
                    path, identity = workloads.enter_context(container(self, session, prefix + '-server',
                        spec(tag, [program, 'serve'], server_name)))
                    start(path)
                    deadline = time.monotonic() + 8
                    while True:
                        status, raw = session.request('GET', path + '/logs?stdout=true&stderr=true')
                        self.assertEqual(status, 200, raw)
                        out, err = demultiplex(self, raw)
                        if out == b'ready\n':
                            self.assertEqual(err, b'')
                            break
                        self.assertLess(time.monotonic(), deadline, out + err)
                        time.sleep(0.1)
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    server = json.loads(raw)
                    self.assertEqual(server['Id'], identity)
                    address = server['NetworkSettings']['Networks'][network]['IPAddress']
                    self.assertEqual(ipaddress.ip_address(address).version, 4)

                    bytecode = base64.b64encode(bytecode).decode()
                    midpoint = len(bytecode) // 2
                    java_entrypoint = [
                        '/bin/sh', '-ec',
                        'printf "%s%s" "$1" "$2" | /bin/busybox base64 -d >/tmp/DnsProbe.class; '
                        'shift 2; exec /opt/java/openjdk/bin/java -cp /tmp DnsProbe "$@"',
                        'fixture', bytecode[:midpoint], bytecode[midpoint:],
                    ]
                    clients = (
                        ('grpc', tag, [program, 'client']),
                        ('node', node, ['/usr/local/bin/node', '-e',
                                        (source / 'probe.js').read_text(), '--', 'fixture']),
                        ('java', java, java_entrypoint),
                    )
                    # Each resolver runs its complete 100-request workload against the
                    # same server. Start all three before waiting on any one client.
                    running = {}
                    for label, image, argv in clients:
                        client, _ = workloads.enter_context(container(
                            self, session, prefix + '-' + label,
                            spec(image, [*argv, server_name, address])))
                        start(client)
                        running[label] = client
                    waiting = type(session)(session.connection.peer(timeout=20))
                    for label, client in running.items():
                        with self.subTest(client=label):
                            status, raw = waiting.request('POST', client + '/wait?condition=not-running')
                            self.assertEqual(status, 200, raw)
                            exit_code = json.loads(raw)['StatusCode']
                            status, raw = session.request('GET', client + '/logs?stdout=true&stderr=true')
                            self.assertEqual(status, 200, raw)
                            out, err = demultiplex(self, raw)
                            self.assertEqual((exit_code, out, err), (0, f'{label}=100;dns=verified\n'.encode(), b''))
                            verified[label] = 100
            finally:
                status, raw = session.request('DELETE', network_path)
                self.assertIn(status, (204, 404), raw)
        if len(verified) == 3:
            session.record({'responses': verified,
                            'actual_ipv4_alias_verified_by_every_resolver': True,
                            'grpc_missing_service_status_checked': True,
                            'grpc_arm64_sha256': go_checksum})

    def test_network_mutation(self):
        'DC-053: Connect and disconnect first and secondary networks; update aliases and release DNS listeners.'
        session = self.compatibility
        prefix = 'conjet-net-move-' + uuid.uuid4().hex[:12]
        left, right = prefix + '-left', prefix + '-right'
        port = '8080'
        marker = b'owned-network-mutation'
        scoped_paths = [API + '/networks/' + name for name in (left, right)]

        def checked(method, path, expected, body=None):
            status, payload = session.request(method, path, body)
            self.assertEqual(status, expected, payload)
            return json.loads(payload) if payload else None

        def endpoints(path):
            full = checked('GET', path + '/json', 200)
            self.assertTrue(full['State']['Running'], full['State'])
            found = full['NetworkSettings']['Networks']
            for net, endpoint in found.items():
                self.assertIn(net, (left, right))
                self.assertEqual(ipaddress.ip_address(endpoint['IPAddress']).version, 4)
            return found

        def request(path, hostname, *, present=True):
            client = type(session)(session.connection.peer(timeout=12))
            result = exec_command(self, client, path, [
                '/bin/busybox', 'wget', '-q', '-T', '2', '-O', '-', f'http://{hostname}:{port}/',
            ])
            if present:
                self.assertEqual(result, (0, marker, b''))
            else:
                self.assertNotEqual(result[0], 0)
                self.assertEqual(result[1], b'')

        handler = (
            '#!/bin/sh\n'
            'while IFS= read -r header && [ "$header" != "$(printf "\\r")" ]; do :; done\n'
            f'printf "HTTP/1.0 200 OK\\r\\nContent-Length: {len(marker)}\\r\\n\\r\\n{marker.decode()}"\n'
        )
        with alpine(self, session) as image:
            try:
                for network in (left, right):
                    checked('POST', API + '/networks/create', 201, {
                        'Name': network, 'Driver': 'bridge', 'Internal': True,
                    })
                with ExitStack() as workloads:
                    def start(name, network, command, alias=None):
                        spec = {'Image': image, 'Cmd': command, 'HostConfig': {'NetworkMode': network}}
                        if alias:
                            spec['NetworkingConfig'] = {'EndpointsConfig': {network: {'Aliases': [alias]}}}
                        path, identity = workloads.enter_context(container(self, session, prefix + '-' + name, spec))
                        checked('POST', path + '/start', 204)
                        return path, identity

                    serve = ['/bin/sh', '-ec',
                        'printf %s "$1" >/tmp/reply && chmod 755 /tmp/reply '
                        '&& exec /bin/busybox nc -ll -p "$2" -e /tmp/reply',
                        'fixture', handler, port]
                    server, server_id = start('server', left, serve, 'original-alias')
                    readers = {net: start(label, net, serve, label)
                               for net, label in ((left, 'reader-a'), (right, 'reader-b'))}
                    request(server, 'reader-a')
                    request(server, 'reader-b', present=False)
                    request(readers[left][0], 'original-alias')
                    request(readers[right][0], 'original-alias', present=False)
                    initial = endpoints(server)
                    self.assertEqual(set(initial), {left})
                    self.assertIn('original-alias', initial[left]['Aliases'])

                    def change(action, net, alias=None):
                        body = {'Container': server_id}
                        if alias:
                            body['EndpointConfig'] = {'Aliases': [alias]}
                        checked('POST', API + f'/networks/{net}/{action}', 200, body)

                    change('disconnect', left)
                    self.assertEqual(endpoints(server), {})
                    request(readers[left][0], 'original-alias', present=False)
                    change('connect', left, 'first-live-alias')
                    request(readers[left][0], 'first-live-alias')
                    request(readers[left][0], 'original-alias', present=False)
                    change('connect', right, 'secondary-live-alias')
                    joined = endpoints(server)
                    self.assertEqual(set(joined), {left, right})
                    self.assertNotEqual(joined[left]['IPAddress'], joined[right]['IPAddress'])
                    self.assertIn('first-live-alias', joined[left]['Aliases'])
                    self.assertIn('secondary-live-alias', joined[right]['Aliases'])
                    request(readers[left][0], 'first-live-alias')
                    request(readers[right][0], 'secondary-live-alias')
                    request(readers[right][0], 'first-live-alias', present=False)
                    request(readers[left][0], 'secondary-live-alias', present=False)
                    request(server, 'reader-a')
                    request(server, 'reader-b')
                    checked('POST', server + '/restart?t=1', 204)
                    refreshed = endpoints(server)
                    self.assertEqual(set(refreshed), {left, right})
                    self.assertIn('first-live-alias', refreshed[left]['Aliases'])
                    self.assertIn('secondary-live-alias', refreshed[right]['Aliases'])
                    self.assertEqual(checked('GET', server + '/json', 200)['Id'], server_id)
                    request(server, 'reader-a')
                    request(server, 'reader-b')
                    request(readers[left][0], 'first-live-alias')
                    request(readers[right][0], 'secondary-live-alias')

                    change('disconnect', left)
                    self.assertEqual(set(endpoints(server)), {right})
                    request(server, 'reader-a', present=False)
                    request(server, 'reader-b')
                    request(readers[left][0], 'first-live-alias', present=False)
                    request(readers[right][0], 'secondary-live-alias')
                    change('connect', left, 'first-live-alias')
                    request(server, 'reader-a')
                    request(server, 'reader-b')
                    change('disconnect', right)
                    self.assertEqual(set(endpoints(server)), {left})
                    request(readers[right][0], 'secondary-live-alias', present=False)
                    request(readers[left][0], 'first-live-alias')
                    discarded = checked('GET', scoped_paths[1], 200)
                    self.assertEqual(set(discarded['Containers']), {readers[right][1]})
                    change('disconnect', left)
                    self.assertEqual(endpoints(server), {})
                    request(readers[left][0], 'first-live-alias', present=False)
                for path in scoped_paths:
                    self.assertFalse(checked('GET', path, 200)['Containers'])
            finally:
                for path in scoped_paths:
                    status, body = session.request('DELETE', path)
                    self.assertIn(status, (204, 404), body)
        session.record({'attach_first_to_live_container': True, 'attach_secondary_to_live_container': True,
                        'simultaneous_private_network_paths': True, 'aliases_scoped_and_removed': True,
                        'bidirectional_dns_after_primary_detach': True, 'two_attachments_restarted': True,
                        'both_networks_removed_after_empty': True})

    def test_internal_isolation(self):
        'DC-054: Internal network prevents egress while allowed peers communicate; configured bridge isolation is enforced.'
        session = self.compatibility
        prefix = 'conjet-isolation-' + uuid.uuid4().hex
        network_path = API + '/networks/' + prefix
        port = '8080'
        canary = 'private-network-canary'

        def running(path):
            status, body = session.request('POST', path + '/start')
            self.assertEqual(status, 204, body)

        def address(path, network):
            status, body = session.request('GET', path + '/json')
            self.assertEqual(status, 200, body)
            inspected = json.loads(body)
            if not inspected['State']['Running']:
                _, logs = session.request('GET', path + '/logs?stdout=true&stderr=true&follow=false')
                self.fail(f"network fixture stopped: {inspected['State']!r}, logs={logs!r}")
            ip = inspected['NetworkSettings']['Networks'][network]['IPAddress']
            self.assertEqual(ipaddress.ip_address(ip).version, 4)
            return ip

        def get(path, host):
            return exec_command(self, session, path, ['/bin/busybox', 'wget', '-q', '-T', '1',
                                '-O', '-', f'http://{host}:{port}/'])

        def server(image, network=None, alias=None):
            handler = (
                '#!/bin/sh\n'
                'while IFS= read -r header && [ "$header" != "$(printf "\\r")" ]; do :; done\n'
                f'printf "HTTP/1.0 200 OK\\r\\nContent-Length: {len(canary)}\\r\\n\\r\\n{canary}"\n'
            )
            spec = {
                'Image': image,
                'Cmd': ['/bin/sh', '-c',
                        'printf %s "$1" >/tmp/reply && chmod 755 /tmp/reply '
                        '&& exec /bin/busybox nc -ll -p "$2" -e /tmp/reply',
                        'conjet-server', handler, port],
                'HostConfig': {'NetworkMode': network or 'bridge'},
            }
            if network:
                spec['NetworkingConfig'] = {'EndpointsConfig': {network: {'Aliases': [alias]}}}
            return spec

        with alpine(self, session) as image:
            try:
                status, body = session.request('POST', API + '/networks/create', {
                    'Name': prefix, 'Driver': 'bridge', 'Internal': True,
                })
                self.assertEqual(status, 201, body)
                status, body = session.request('GET', network_path)
                self.assertEqual(status, 200, body)
                self.assertIs(json.loads(body)['Internal'], True)
                with container(self, session, prefix + '-outside', server(image)) as (outside, _), \
                     container(self, session, prefix + '-peer', server(image, prefix, 'private-peer')) as (peer, _), \
                     container(self, session, prefix + '-client', {
                         'Image': image, 'Cmd': ['/bin/sleep', '120'],
                         'HostConfig': {'NetworkMode': prefix},
                     }) as (client, _):
                    for path in (outside, peer, client):
                        running(path)
                    outside_ip = address(outside, 'bridge')
                    peer_ip = address(peer, prefix)
                    self.assertNotEqual(outside_ip, peer_ip)
                    self.assertEqual(get(outside, '127.0.0.1'), (0, canary.encode(), b''))
                    self.assertEqual(get(client, 'private-peer'), (0, canary.encode(), b''))
                    status, output, _ = get(client, outside_ip)
                    self.assertNotEqual(status, 0)
                    self.assertEqual(output, b'')
                    status, output, _ = get(outside, peer_ip)
                    self.assertNotEqual(status, 0)
                    self.assertEqual(output, b'')
            finally:
                status, body = session.request('DELETE', network_path)
                self.assertIn(status, (204, 404), body)
        session.record({'internal_peer': canary, 'outside_control': canary,
                        'internal_to_outside': 'blocked', 'outside_to_internal': 'blocked'})

    def test_ports(self):
        'DC-055: Transfer real TCP and UDP traffic over owned loopback and indexed LAN bindings.'
        session = self.compatibility
        name = 'conjet-port-formats-' + uuid.uuid4().hex[:12]
        tcp, udp = '18081/tcp', '18080/udp'
        publication = session.published_ports()
        lan = publication.lan_address
        self.assertTrue(ipaddress.IPv4Address(lan).is_private)
        self.assertFalse(ipaddress.IPv4Address(lan).is_loopback)
        encoded = publication.encoded_probe
        chunks = [encoded[index:index + 480] for index in range(0, len(encoded), 480)]
        startup = r'''
set -eu
printf '%s' "$@" | /bin/busybox base64 -d >/tmp/udp-probe
chmod 755 /tmp/udp-probe
/tmp/udp-probe &
exec /bin/busybox nc -ll -s 0.0.0.0 -p 18081 -e /bin/cat
'''
        def request(method, path, allowed, body=None):
            code, raw = session.request(method, path, body)
            self.assertIn(code, allowed, raw)
            return raw

        def config(image, host, ports, command=None):
            bindings = {}
            for protocol, public in ports.items():
                bindings[protocol] = [{'HostIp': host, 'HostPort': str(public)}]
            return {'Image': image, 'ExposedPorts': {key: {} for key in bindings},
                    'Cmd': command or ['/bin/sh', '-ec', startup, 'fixture', *chunks],
                    'HostConfig': {'NetworkMode': 'bridge', 'PortBindings': bindings}}

        def inspect_ports(path, host, wanted):
            model = json.loads(request('GET', path + '/json', (200,)))
            self.assertIs(model['State']['Running'], True)
            bindings = model['NetworkSettings']['Ports']
            self.assertEqual(set(bindings), set(wanted))
            ports = {}
            for key in wanted:
                (published,) = bindings[key]
                self.assertEqual(published['HostIp'], host)
                ports[key] = int(published['HostPort'])
                self.assertGreaterEqual(ports[key], 1024)
            return ports

        def tcp_echo(host, port, token):
            with publication.tcp(host, port) as stream:
                stream.settimeout(5)
                stream.sendall(token)
                buffer = bytearray()
                while len(buffer) < len(token):
                    try:
                        piece = stream.recv(len(token) - len(buffer))
                    except TimeoutError as error:
                        error.add_note(f'{token.decode()} echo from {host}:{port} timed out '
                                       f'after {len(buffer)}/{len(token)} bytes')
                        raise
                    self.assertTrue(piece, 'expected live TCP echo')
                    buffer.extend(piece)
                self.assertEqual(bytes(buffer), token)

        def udp_echo(host, port, prefix):
            canaries = (prefix + b'\0first', prefix + b'\x01second')
            received = publication.udp(host, port, canaries)
            self.assertEqual(received, tuple(b'=' + payload for payload in canaries))

        def wait_listeners(target):
            deadline = time.monotonic() + 8
            while True:
                status, out, error = exec_command(self, session, target,
                                                  ['/bin/cat', '/proc/net/tcp', '/proc/net/udp'])
                self.assertEqual((status, error), (0, b''), out)
                if b':46A0 ' in out and b':46A1 ' in out:
                    return
                self.assertLess(time.monotonic(), deadline, out)
                time.sleep(0.05)

        def collision(image, host, protocol, port):
            alias = name + '-collision-' + protocol.split('/')[1]
            target = API + '/containers/' + alias
            try:
                status, body = session.request(
                    'POST', API + '/containers/create?name=' + alias,
                    config(image, host, {protocol: port}, ['/bin/sleep', '90']),
                )
                self.assertIn(status, (201, 400, 409, 500), body)
                if status == 201:
                    body = request('POST', target + '/start', (400, 409, 500))
                    state = json.loads(request('GET', target + '/json', (200,)))['State']
                    self.assertIs(state['Running'], False)
                    self.assertTrue(state['StartedAt'].startswith('0001-01-01'))
                else:
                    request('GET', target + '/json', (404,))
                self.assertRegex(json.loads(body)['message'].lower(),
                                 r'already (?:in use|allocated)|address in use')
            finally:
                request('DELETE', target + '?force=true', (204, 404))

        with alpine(self, session) as image:
            for host, scope in (('127.0.0.1', 'loopback'), (lan, 'lan')):
                ports = {}
                with container(self, session, name + '-' + scope,
                               config(image, host, {tcp: '', udp: ''})) as (target, _):
                    request('POST', target + '/start', (204,))
                    wait_listeners(target)
                    ports = inspect_ports(target, host, (tcp, udp))
                    other = lan if scope == 'loopback' else '127.0.0.1'
                    for protocol, public in ports.items():
                        publication.released(other, public, protocol.split('/')[1])
                    tcp_echo(host, ports[tcp], scope.encode() + b'-tcp')
                    udp_echo(host, ports[udp], scope.encode() + b'-udp')
                    collision(image, host, tcp, ports[tcp])
                    collision(image, host, udp, ports[udp])
                    tcp_echo(host, ports[tcp], scope.encode() + b'-after-collision')
                    udp_echo(host, ports[udp], scope.encode() + b'-after-collision')
                for protocol, public in ports.items():
                    publication.released(host, public, protocol.split('/')[1])
        session.record({'tcp_udp_ephemeral_roundtrips': True, 'loopback_and_lan_addresses': True,
                        'collisions_preserved_owner': True, 'addresses_bound_individually': True,
                        'publication_ports_released': True})

    def test_idle_stream(self):
        'DC-056: A published TCP connection transfers on the same socket after 150 seconds of silence.'
        session = self.compatibility
        name = 'conjet-idle-stream-' + uuid.uuid4().hex[:12]
        idle_seconds = 150
        port = '8080/tcp'
        with alpine(self, session) as image, container(self, session, name, {
            'Image': image,
            'Cmd': ['/bin/busybox', 'nc', '-ll', '-p', '8080', '-e', '/bin/cat'],
            'ExposedPorts': {port: {}},
            'HostConfig': {'NetworkMode': 'bridge', 'PortBindings': {
                port: [{'HostIp': '127.0.0.1', 'HostPort': ''}],
            }},
        }) as (path, _):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            deadline = time.monotonic() + 8
            while True:
                code, out, err = exec_command(
                    self, session, path, ['/bin/cat', '/proc/net/tcp', '/proc/net/tcp6'])
                self.assertEqual(code, 0, err)
                rows = (row.split() for row in out.splitlines())
                if any(row[1].endswith(b':1F90') and row[3] == b'0A'
                       for row in rows if len(row) >= 4):
                    break
                self.assertLess(time.monotonic(), deadline, out)
                time.sleep(0.1)

            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            published, = json.loads(raw)['NetworkSettings']['Ports'][port]
            self.assertEqual(published['HostIp'], '127.0.0.1')

            def round_trip(stream, payload):
                stream.sendall(payload)
                received = bytearray()
                while len(received) < len(payload):
                    chunk = stream.recv(len(payload) - len(received))
                    self.assertTrue(chunk, 'published TCP stream closed before echo')
                    received.extend(chunk)
                self.assertEqual(bytes(received), payload)

            with session.published_tcp(int(published['HostPort'])) as stream:
                stream.settimeout(5)
                round_trip(stream, b'neutral-echo-before-idle\0')
                started = time.monotonic()
                deadline = started + idle_seconds
                while (remaining := deadline - time.monotonic()) > 0:
                    ready, _, failed = select.select([stream], [], [stream], min(5, remaining))
                    self.assertFalse(ready or failed,
                                     f'published TCP stream became readable during idle at {time.monotonic() - started:.2f}s')
                self.assertGreaterEqual(time.monotonic() - started, idle_seconds)
                round_trip(stream, b'neutral-echo-after-idle\0')

                status, raw = session.request('POST', path + '/stop?t=0')
                self.assertEqual(status, 204, raw)
                try:
                    self.assertEqual(stream.recv(1), b'')
                except ConnectionResetError:
                    pass

        session.record({'same_published_connection_idle_seconds': idle_seconds,
                        'bidirectional_payloads_verified': True, 'stop_closed_stream': True})

    def test_host_access(self):
        'DC-057: Verify documented gateway names reach actual Mac IPv4 and IPv6 loopback sockets only from the connected network.'
        session = self.compatibility
        label = 'conjet-mac-gateway-' + uuid.uuid4().hex[:12]

        with alpine(self, session) as base, session.mac_loopback_services() as gateways:
            self.assertEqual([item.family for item in gateways], [4, 6])
            self.assertEqual(len({item.name for item in gateways}), 2)
            self.assertTrue(all(not item.delivered.is_set() for item in gateways))

            def launch(suffix, network, extra):
                return container(self, session, label + suffix, {
                    'Image': base, 'Cmd': ['/bin/sleep', '50'],
                    'HostConfig': {'NetworkMode': network, **extra},
                })

            def start(path):
                status, data = session.request('POST', path + '/start')
                self.assertEqual(status, 204, data)

            def get(path, gateway):
                # Let the workload reach its own network deadline before the
                # execution plane's deadline can mask the network result.
                return exec_command(self, session, path, [
                    '/bin/busybox', 'timeout', '-s', 'KILL', '1',
                    '/bin/busybox', 'wget', '-q', '-O', '-', '-T', '1',
                    f'http://{gateway.name}:{gateway.port}{gateway.path}',
                ])

            # Try isolation first so cached request evidence cannot satisfy it.
            with launch('-isolated', 'none', gateways[0].isolated_options) as (path, _):
                start(path)
                for gateway in gateways:
                    code, stdout, _ = get(path, gateway)
                    self.assertNotEqual(code, 0)
                    self.assertEqual(stdout, b'')
                    self.assertFalse(gateway.delivered.is_set())

            with launch('-connected', 'bridge', gateways[0].connected_options) as (path, _):
                start(path)
                for gateway in gateways:
                    code, stdout, stderr = get(path, gateway)
                    self.assertEqual((code, stdout, stderr), (0, gateway.body, b''))
                    self.assertTrue(gateway.delivered.wait(2))

        session.record({'mac_ipv4_loopback_exact_bytes': True, 'mac_ipv6_loopback_exact_bytes': True,
                        'isolated_workload_had_no_gateway': True})

    def test_dual_stack(self):
        'DC-058: IPv4 and IPv6 static endpoints, IPAM and inspection agree with actual connectivity.'
        session = self.compatibility
        name = 'conjet-dual-stack-' + uuid.uuid4().hex[:12]
        networks = API + '/networks/' + name
        subnet4, subnet6 = '198.19.57.0/28', 'fd42:434a:1000:58::/64'
        gateway4, gateway6 = '198.19.57.1', 'fd42:434a:1000:58::1'
        server4, server6 = '198.19.57.3', 'fd42:434a:1000:58::3'
        client4, client6 = '198.19.57.4', 'fd42:434a:1000:58::4'
        marker4, marker6 = b'owned-dual-ipv4', b'owned-dual-ipv6'

        def expected(method, path, status, body=None):
            actual, raw = session.request(method, path, body)
            self.assertEqual(actual, status, raw)
            return json.loads(raw) if raw else None

        def endpoint(path, address4, address6):
            full = expected('GET', path + '/json', 200)
            self.assertTrue(full['State']['Running'], full['State'])
            self.assertEqual(set(full['NetworkSettings']['Networks']), {name})
            found = full['NetworkSettings']['Networks'][name]
            self.assertEqual((found['IPAddress'], found['IPPrefixLen'], found['Gateway']),
                             (address4, 28, ''))
            self.assertEqual((found['GlobalIPv6Address'], found['GlobalIPv6PrefixLen'],
                              found['IPv6Gateway']), (address6, 64, ''))
            for family, address, prefix in (('-4', address4, 28), ('-6', address6, 64)):
                status, out, err = exec_command(self, session, path, [
                    '/bin/busybox', 'ip', family, 'addr', 'show',
                ])
                self.assertEqual((status, err), (0, b''), out)
                self.assertIn(f'{address}/{prefix}'.encode(), out)
                status, routes, err = exec_command(self, session, path, [
                    '/bin/busybox', 'ip', family, 'route', 'show',
                ])
                self.assertEqual((status, err), (0, b''), routes)
                self.assertNotIn(b'default', routes)

        handler = r'''
set -eu
cat >/tmp/reply <<'RESPONSE'
#!/bin/sh
set -eu
while IFS= read -r header && [ "$header" != "$(printf '\r')" ]; do :; done
printf 'HTTP/1.0 200 OK\r\nContent-Length: %s\r\n\r\n%s' "${#MARKER}" "$MARKER"
RESPONSE
chmod 755 /tmp/reply
export MARKER="$1"
exec /bin/busybox nc -ll -s "$2" -p "$3" -e /tmp/reply
'''
        with alpine(self, session) as base:
            try:
                expected('POST', API + '/networks/create', 201, {
                    'Name': name, 'Driver': 'bridge', 'Internal': True, 'EnableIPv6': True,
                    'IPAM': {'Driver': 'default', 'Config': [
                        {'Subnet': subnet4, 'Gateway': gateway4},
                        {'Subnet': subnet6, 'Gateway': gateway6},
                    ]},
                })
                model = expected('GET', networks, 200)
                self.assertIs(model['EnableIPv6'], True)
                self.assertEqual({(row['Subnet'], row['Gateway']) for row in model['IPAM']['Config']},
                                 {(subnet4, gateway4), (subnet6, gateway6)})

                def config(address4, address6, command, alias):
                    return {
                        'Image': base, 'Cmd': command, 'HostConfig': {'NetworkMode': name},
                        'NetworkingConfig': {'EndpointsConfig': {name: {
                            'IPAMConfig': {'IPv4Address': address4, 'IPv6Address': address6},
                            'Aliases': [alias],
                        }}},
                    }

                with ExitStack() as owned:
                    server, sid = owned.enter_context(container(self, session, name + '-ipv4',
                        config(server4, server6,
                               ['/bin/sh', '-ec', handler, 'server', marker4.decode(), server4, '18080'],
                               'dual-canary4')))
                    second4, second6 = '198.19.57.5', 'fd42:434a:1000:58::5'
                    other, oid = owned.enter_context(container(self, session, name + '-ipv6',
                        config(second4, second6,
                               ['/bin/sh', '-ec', handler, 'server', marker6.decode(), second6, '18081'],
                               'dual-canary6')))
                    reader, rid = owned.enter_context(container(self, session, name + '-client',
                        config(client4, client6, ['/bin/sleep', '90'], 'dual-reader')))
                    for path in (server, other, reader):
                        expected('POST', path + '/start', 204)
                    endpoint(server, server4, server6)
                    endpoint(other, second4, second6)
                    endpoint(reader, client4, client6)
                    links = expected('GET', networks, 200)['Containers']
                    self.assertEqual(set(links), {sid, oid, rid})
                    self.assertEqual((links[sid]['IPv4Address'], links[sid]['IPv6Address']),
                                     (server4 + '/28', server6 + '/64'))
                    def rejected_endpoint(suffix, address4, address6):
                        owned_name = name + suffix
                        path = API + '/containers/' + owned_name
                        spec = config(address4, address6, ['/bin/sleep', '15'], owned_name)
                        try:
                            code, raw = session.request('POST', API + '/containers/create?name=' + owned_name, spec)
                            if code == 201:
                                code, raw = session.request('POST', path + '/start')
                                self.assertIn(code, (400, 403, 409, 500), raw)
                                model = expected('GET', path + '/json', 200)
                                self.assertFalse(model['State']['Running'])
                                active = model['NetworkSettings']['Networks'].get(name, {})
                                self.assertFalse(active.get('IPAddress') or active.get('GlobalIPv6Address'))
                            else:
                                self.assertIn(code, (400, 403, 409, 500), raw)
                        finally:
                            code, raw = session.request('DELETE', path + '?force=true')
                            self.assertIn(code, (204, 404), raw)

                    rejected_endpoint('-occupied4', server4, 'fd42:434a:1000:58::6')
                    rejected_endpoint('-occupied6', '198.19.57.6', second6)
                    rejected_endpoint('-outside4', '198.19.58.7', 'fd42:434a:1000:58::7')
                    rejected_endpoint('-outside6', '198.19.57.8', 'fd42:434a:1000:59::8')
                    self.assertEqual(expected('GET', networks, 200)['Containers'], links)
                    for host, port, marker in ((server4, 18080, marker4),
                                               (f'[{second6}]', 18081, marker6)):
                        status, out, err = exec_command(self, session, reader, [
                            '/bin/busybox', 'wget', '-q', '-T', '2', '-O', '-', f'http://{host}:{port}/',
                        ])
                        self.assertEqual((status, out, err), (0, marker, b''))
            finally:
                status, raw = session.request('DELETE', networks)
                self.assertIn(status, (204, 404), raw)
        session.record({'static_ipv4_ipam_and_reachability': True, 'static_ipv6_ipam_and_reachability': True,
                        'invalid_or_duplicate_addresses_preserved_live_leases': True,
                        'ipv4_response': marker4.decode(), 'ipv6_response': marker6.decode()})

    def test_vpn_proxy(self):
        'DC-059: Use an owned WireGuard split route and an allowlisted HTTP proxy without changing host routes.'
        session = self.compatibility
        label = 'conjet-vpn-route-' + uuid.uuid4().hex[:12]
        proof = '/owned-proof'
        service = 'http://vpn-route.conjet.test' + proof
        rejected = 'http://not-allowed.conjet.test' + proof
        vpn_bytes = b'owned VPN route marker\n'
        plain = b'owned ordinary direct route marker\n'

        program = '/usr/local/bin/conjet-vpn-probe'

        with ExitStack() as resources:
            base = resources.enter_context(alpine(self, session))
            routes = resources.enter_context(session.vpn_proxy_services())
            self.assertLess(routes.probe.stat().st_size, 8 * 1024 * 1024)
            payload = routes.probe.read_bytes()
            tarball = io.BytesIO()
            with tarfile.open(fileobj=tarball, mode='w', format=tarfile.USTAR_FORMAT) as archive:
                entry = tarfile.TarInfo(program[1:])
                entry.mode, entry.size = 0o755, len(payload)
                archive.addfile(entry, io.BytesIO(payload))
            layer = tarball.getvalue()
            (_, config, layers), = image_archives.records(
                self, image_archives.saved(self, session, base))
            metadata = json.loads(config)
            metadata['rootfs']['diff_ids'].append('sha256:' + hashlib.sha256(layer).hexdigest())
            metadata['history'].append({'created_by': 'neutral VPN route HTTP probe'})
            tagged = label + ':probe'
            resources.callback(image_archives.clean, self, session, tagged)
            image_archives.load(self, session, image_archives.build_archive(
                {tagged: json.dumps(metadata).encode()}, [*layers, layer]))
            gateway = routes.name
            proxy = f'http://{gateway}:{routes.proxy}'
            direct = f'http://{gateway}:{routes.direct}{proof}'
            tunnel = f'http://{gateway}:{routes.vpn}{proof}'

            def get(path, address, *, forward='', bypass=''):
                return exec_command(self, session, path, [
                    '/bin/busybox', 'env', '-i', f'http_proxy={forward}', f'no_proxy={bypass}',
                    program, address,
                ])

            def launch(suffix, mode):
                return container(self, session, label + '-' + suffix, {
                    'Image': tagged, 'Cmd': ['/bin/sleep', '60'],
                    'HostConfig': {'NetworkMode': mode, **routes.options},
                })

            def start(path):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)

            with launch('isolated', 'none') as (path, _):
                start(path)
                code, out, errors = get(path, service, forward=proxy)
                self.assertNotEqual(code, 0, errors)
                self.assertEqual(out, b'')

            with launch('connected', 'bridge') as (path, _):
                start(path)
                self.assertEqual(get(path, tunnel), (0, vpn_bytes, b''))
                self.assertEqual(get(path, service, forward=proxy), (0, vpn_bytes, b''))
                code, out, errors = get(path, rejected, forward=proxy)
                self.assertEqual((code, out, errors), (1, b'', b'HTTP 403\n'))
                self.assertEqual(get(path, direct, forward=proxy, bypass=gateway), (0, plain, b''))

        session.record({
            'wireguard_exact_split_route': True, 'authorized_http_proxy_reached_vpn': True,
            'unapproved_proxy_origin_blocked': True, 'ordinary_route_bypassed_proxy': True,
            'isolated_workload_had_no_proxy_path': True,
        })
