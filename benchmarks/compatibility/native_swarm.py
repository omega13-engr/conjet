"""Provision the native Linux peers used by the registered multi-node Swarm cases."""
from contextlib import ExitStack, closing, contextmanager, nullcontext
import hashlib
import http.client
import io
import json
from pathlib import Path
import os
import re
import select as readiness
import subprocess
import secrets
import tarfile
import time
import traceback
from types import SimpleNamespace
import unittest
import uuid

from .run import CaseSession, remaining_case_timeout

PORT = '18081/tcp'
SUBNET = '10.247.15.0/24'
VNI_OPTION = 'com.docker.network.driver.overlay.vxlanid_list'


@contextmanager
def owned_gateway(connection, binary, image, names, members, controls, evidence):
    if (not connection.endpoint.is_relative_to(connection.root)
            or not binary.is_relative_to(connection.root / 'Conjet.app')
            or not binary.is_file() or binary.is_symlink()):
        raise RuntimeError('Swarm gateway must use the installed package and its private Docker endpoint')
    lease = {address: secrets.token_hex(32) for address in members}
    payload = {'Image': image, 'Peers': [
        {'Name': name, 'Address': address, 'Lease': lease[address], 'Management': controls[address]}
        for name, address in zip(names, members, strict=True)
    ]}
    manifest = connection.endpoint.parent / ('leases-' + uuid.uuid4().hex + '.json')
    with ExitStack() as cleanup:
        cleanup.callback(manifest.unlink, missing_ok=True)
        with os.fdopen(os.open(manifest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as stream:
            json.dump(payload, stream)
        output = cleanup.enter_context((connection.root / 'owned-swarm-peer-gateway.log').open('w+'))
        process = subprocess.Popen(
            [binary, '--native', connection.endpoint, '--peer-leases', manifest],
            cwd=connection.root, env={'PATH': '/usr/bin:/bin', 'HOME': str(connection.root)},
            stdout=subprocess.PIPE, stderr=output,
        )

        def stop():
            status = process.poll()
            if status is None:
                process.terminate()
                try:
                    status = process.wait(timeout=remaining_case_timeout(25))
                except BaseException:
                    process.kill()
                    process.wait(timeout=0.3)
                    raise
            process.stdout.close()
            evidence['gateway_reaped'] = status == 0
            if status != 0:
                output.seek(0)
                error = re.sub(r'[0-9a-f]{64}', '[redacted]', output.read(4096))
                raise RuntimeError(f'packaged gateway exited {status}: {error}')

        cleanup.callback(stop)
        ready, _, _ = readiness.select([process.stdout], [], [], remaining_case_timeout(10))
        line = process.stdout.readline(8) if ready else b''
        if not re.fullmatch(rb'[0-9]{4,5}\n', line) or not 1024 <= int(line) <= 65535:
            raise RuntimeError('packaged peer gateway did not advertise a private loopback port')
        manifest.unlink()
        running = subprocess.check_output(
            ['/bin/ps', '-p', str(process.pid), '-o', 'comm='],
            text=True, timeout=remaining_case_timeout(5),
        ).strip()
        if Path(running).resolve(strict=True) != binary:
            raise RuntimeError('Swarm gateway process does not belong to the installed package')
        yield int(line), lease


class NodeConnection(http.client.HTTPConnection):
    def __init__(self, owner, timeout=35):
        self.owner = owner
        self._readonly_request = None
        super().__init__('127.0.0.1', owner.port, timeout=timeout)

    def peer(self, timeout=12):
        return NodeConnection(self.owner, timeout)

    def request(self, method, url, body=None, headers=None, *, encode_chunked=False):
        headers = dict(headers or ())
        headers['Authorization'] = 'Bearer ' + self.owner.capability
        headers['Connection'] = 'close'
        self._readonly_request = (method, url, headers) if method == 'GET' and body is None else None
        return super().request(method, url, body, headers, encode_chunked=encode_chunked)

    def getresponse(self):
        request, self._readonly_request = self._readonly_request, None
        try:
            return super().getresponse()
        except (http.client.RemoteDisconnected, ConnectionResetError):
            if request is None:
                raise
            # The isolated port relay can close a request before headers
            # arrive. Only retry a read, through a newly verified connection.
            self.close()
            self.owner.record_read_reconnect()
            method, url, headers = request
            super().request(method, url, headers=headers)
            return super().getresponse()

    def connect(self):
        model = self.owner.inspect()
        assert model['Id'] == self.owner.identifier and model['State']['Running']
        [address] = model['NetworkSettings']['Ports'][PORT]
        assert address['HostIp'] == '127.0.0.1' and int(address['HostPort']) == self.port
        super().connect()


class NativeNode:
    def __init__(self, test, session, owner, index, path, identifier, capability):
        self.test, self.session, self.owner = test, session, owner
        self.path, self.identifier = path, identifier
        self.address = f'10.247.15.{11 + index}'
        self.capability = capability
        self.port = None
        self.connection = None

    def request(self, method, route, expected, data=None):
        code, body = self.session.request(method, route, data)
        self.test.assertIn(code, expected, body)
        return json.loads(body) if body else None

    def record_read_reconnect(self):
        evidence = self.owner.evidence
        evidence['read_reconnects'] = evidence.get('read_reconnects', 0) + 1

    def inspect(self):
        return self.request('GET', self.path + '/json', (200,))

    def daemon_pid(self):
        model = self.inspect()
        self.test.assertEqual(model['Id'], self.identifier)
        self.test.assertTrue(model['State']['Running'])
        birth = model['State']['StartedAt']
        self.test.assertFalse(birth.startswith('0001-'))
        return birth

    def start(self):
        self.request('POST', self.path + '/start', (204,))
        with self.starting():
            with closing(self.connection.peer(timeout=3)) as rejected:
                # Call the base request method to omit the credential while
                # holding the same endpoint ownership checks.
                http.client.HTTPConnection.request(rejected, 'GET', '/v1.44/info')
                with rejected.getresponse() as response:
                    self.test.assertEqual(response.status, 401)
            return self.daemon_pid()

    @contextmanager
    def starting(self):
        model = self.inspect()
        [address] = model['NetworkSettings']['Ports'][PORT]
        self.test.assertEqual(address['HostIp'], '127.0.0.1')
        self.port = int(address['HostPort'])
        self.connection = NodeConnection(self)
        deadline = time.monotonic() + remaining_case_timeout(24)
        peer = CaseSession(self.connection.peer(timeout=1))
        while True:
            try:
                status, body = peer.request('GET', '/v1.44/info')
            except (OSError, http.client.HTTPException):
                status = 0
            if status == 200 and 'Swarm' in json.loads(body):
                break
            if time.monotonic() >= deadline:
                self.test.fail('leased native node did not expose its Docker Swarm adapter')
            time.sleep(remaining_case_timeout(0.05))
        yield

    def stop(self):
        self.connection = None
        # The parent connection's five-second timeout is shorter than the
        # requested stop grace. CaseSession still caps this at the case deadline.
        control = CaseSession(self.session.connection.peer(timeout=15))
        status, body = control.request('POST', self.path + '/stop?t=10')
        self.test.assertEqual(status, 204, body)
        self.test.assertFalse(self.inspect()['State']['Running'])

    def control_command(self, target):
        self.test.assertIs(target.owner, self.owner)
        self.test.assertIsNot(target, self)
        return ['/swarm-node', '--member', self.address, '--subnet', SUBNET,
                '--check-peer', target.address]

    def verify_control_to(self, target):
        from support import exec_command
        result = exec_command(self.test, self.session, self.path, self.control_command(target))
        self.test.assertEqual(result, (0, b'', b''))

    def verify_partition(self):
        from support import API, demultiplex
        # Send all four probes before waiting for the failed TCP dials. Keep
        # each exec attached so a rejected launch cannot count as isolation.
        with ExitStack() as sockets:
            pending = []
            for peer in self.owner.nodes:
                if peer is self:
                    continue
                for source, target in ((self, peer), (peer, self)):
                    model = source.request('POST', source.path + '/exec', (201,), {
                        'Cmd': source.control_command(target), 'AttachStdout': True,
                        'AttachStderr': True, 'Tty': False,
                    })
                    path = API + '/exec/' + model['Id']
                    client = self.session.connection.peer(timeout=remaining_case_timeout(5))
                    sockets.callback(client.close)
                    client.request('POST', path + '/start', b'{"Detach":false,"Tty":false}',
                                   {'Content-Type': 'application/json'})
                    pending.append((path, client))
            for path, client in pending:
                with client.getresponse() as response:
                    self.test.assertEqual(response.status, 200)
                    data = response.read(65537)
                    self.test.assertLessEqual(len(data), 65536)
                    demultiplex(self.test, data)
                result = self.request('GET', path + '/json', (200,))
                self.test.assertIs(result['Running'], False)
                self.test.assertIs(type(result['ExitCode']), int)
                self.test.assertEqual(result['ExitCode'], 1)

    def management(self, method, path, allowed, data=None):
        session = CaseSession(self.connection.peer(timeout=12))
        status, raw = session.request(method, '/v1.44' + path, data)
        if status not in allowed:
            raise RuntimeError(f'owned peer route {path} returned {status}')
        return json.loads(raw) if raw else None

    def fetch_ingress(self, target, port):
        from support import exec_command
        self.test.assertIs(target.owner, self.owner)
        self.test.assertIsNot(target, self)
        self.test.assertEqual(port, 23830)
        command = ['/bin/busybox', 'wget', '-T', '4', '-q', '-O', '-', f'http://{target.address}:{port}/']
        status, output, error = exec_command(self.test, self.session, self.path, command)
        self.test.assertEqual((status, error), (0, b''))
        leader = self.owner.nodes[0]
        if self is leader:
            from support import API

            owned = self.request('GET', API + '/networks', (200,))
            member_pattern = re.compile(r'cjov-([a-z0-9]{25})-[012]')
            IDs = {match[1] for network in owned if (match := member_pattern.fullmatch(network['Name']))}
            network_id, = IDs
            model = leader.management('GET', '/networks/' + network_id, (200,))
            self.test.assertEqual(model['Id'], network_id)
            self.test.assertEqual(model['Driver'], 'overlay')
            self.test.assertTrue(model['Attachable'])
            vni = str(int(model['Options'][VNI_OPTION]))
            counters = self.request('GET', API + '/conjet/swarm/overlay/' + vni, (200,))['packets']
            self.test.assertEqual(len(counters), 3)
            self.test.assertTrue(all(type(rx) is int and type(tx) is int and rx > 0 and tx > 0
                                     for rx, tx in counters))
            self.owner.evidence['overlay_packets'][vni] = counters
        return output

    @contextmanager
    def partition(self):
        bridge = self.owner.network
        self.request('POST', bridge + '/disconnect', (200,), {'Container': self.identifier})
        self.test.assertNotIn(self.owner.name, self.inspect()['NetworkSettings']['Networks'])
        try:
            self.verify_partition()
            yield
        finally:
            self.request('POST', bridge + '/connect', (200,), {
                'Container': self.identifier,
                'EndpointConfig': {'IPAMConfig': {'IPv4Address': self.address}},
            })


@contextmanager
def nodes(test, session, core, overlay, evidence):
    from support import API, alpine, container
    import image_archives

    mode = 'overlay' if overlay else 'quorum'
    prefix = f'conjet-native-{mode}-' + uuid.uuid4().hex[:12]
    peer_binary = core.with_name('conjet-swarm-peer-linux-arm64')
    agent = peer_binary.resolve(strict=True)
    test.assertEqual(agent, peer_binary)
    gateway = core.with_name('conjet-swarm-companion')
    binary = agent.read_bytes()
    evidence['peer_sha256'] = hashlib.sha256(binary).hexdigest()
    if overlay:
        with gateway.open('rb') as artifact:
            evidence['gateway_sha256'] = hashlib.file_digest(artifact, 'sha256').hexdigest()
        evidence['overlay_packets'] = {}
    test.assertGreater(len(binary), 1024 * 1024)
    test.assertEqual(binary[:4], b'\x7fELF')
    layer = io.BytesIO()
    with tarfile.open(fileobj=layer, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        if not overlay:
            # The statically linked quorum peer only needs a writable temporary
            # directory for its local control socket and the state volume.
            for path, mode_bits in (('tmp', 0o1777), ('state', 0o700)):
                directory = tarfile.TarInfo(path)
                directory.type, directory.mode = tarfile.DIRTYPE, mode_bits
                archive.addfile(directory)
        executable = tarfile.TarInfo('swarm-node')
        executable.size, executable.mode = len(binary), 0o755
        archive.addfile(executable, io.BytesIO(binary))
    encoded_layer = layer.getvalue()
    tag = prefix + ':owned'
    with (alpine(test, session) if overlay else nullcontext()) as alpine_name:
        if overlay:
            base = image_archives.saved(test, session, alpine_name)
            (_, config, layers), = image_archives.records(test, base)
            image = json.loads(config)
        else:
            layers = []
            image = {'architecture': 'arm64', 'os': 'linux', 'config': {},
                     'rootfs': {'type': 'layers', 'diff_ids': []}}
        image['rootfs']['diff_ids'].append('sha256:' + hashlib.sha256(encoded_layer).hexdigest())
        image['config'].update({'Cmd': ['/swarm-node'], 'Entrypoint': []})
        image = json.dumps(image, sort_keys=True, separators=(',', ':')).encode()
        with ExitStack() as cleanup:
            cleanup.callback(image_archives.clean, test, session, tag)
            image_archives.load(test, session, image_archives.build_archive(
                {tag: image}, [*layers, encoded_layer]))

            def request(method, route, allowed, body=None):
                code, payload = session.request(method, route, body)
                test.assertIn(code, allowed, payload)
                return json.loads(payload) if payload else None

            network = prefix + '-fabric'
            request('POST', API + '/networks/create', (201,), {
                'Name': network, 'Driver': 'bridge', 'Internal': True,
                'IPAM': {'Config': [{'Subnet': SUBNET, 'Gateway': '10.247.15.1'}]},
            })
            fabric = API + '/networks/' + network
            cleanup.callback(request, 'DELETE', fabric, (204, 404))
            management = 'bridge'
            if not overlay:
                management = prefix + '-management'
                request('POST', API + '/networks/create', (201,), {
                    'Name': management, 'Driver': 'bridge', 'Internal': True,
                })
                cleanup.callback(request, 'DELETE', API + '/networks/' + management, (204, 404))
            parent = SimpleNamespace(network=fabric, name=network, image=alpine_name, evidence=evidence)
            members = [f'10.247.15.{index}' for index in (11, 12, 13)]
            names = [prefix + '-' + str(index) for index in range(3)]
            controls = {address: secrets.token_hex(32) for address in members}
            gateway_shutdown = cleanup.enter_context(ExitStack())
            if overlay:
                engine_port, leases = gateway_shutdown.enter_context(owned_gateway(
                    session.connection, gateway, alpine_name, names, members, controls, evidence))
            prepared = []
            for index in range(3):
                volume = names[index]
                request('POST', API + '/volumes/create', (201,), {'Name': volume})
                cleanup.callback(request, 'DELETE', API + '/volumes/' + volume, (204, 404))
                address = f'10.247.15.{11 + index}'
                capability = controls[address]
                model = {
                    'Image': tag, 'ExposedPorts': {PORT: {}},
                    'Labels': {'dev.conjet.swarm.peer': volume},
                    'Cmd': ['/swarm-node', '--state', '/state', '--member', address,
                            '--subnet', SUBNET, '--management-interface', 'cjpeer0',
                            '--management-port', '18081'],
                    'Env': ['CONJET_SWARM_PEER_CONTROL=' + capability],
                    'HostConfig': {
                        'NetworkMode': management, 'AutoRemove': overlay,
                        'PortBindings': {PORT: [{'HostIp': '127.0.0.1', 'HostPort': ''}]},
                        'Mounts': [{'Type': 'volume', 'Source': volume, 'Target': '/state'}],
                    },
                    'NetworkingConfig': {'EndpointsConfig': {
                        management: {'Aliases': [volume]},
                        network: {'IPAMConfig': {'IPv4Address': address}},
                    }},
                }
                if overlay:
                    model['Cmd'].extend(('--worker-port', str(engine_port)))
                    model['Env'].append('CONJET_SWARM_PEER_ENGINE=' + leases[address])
                    if index == 0:
                        model['Cmd'].append('--coordinator')
                path, identifier = cleanup.enter_context(container(test, session, volume, model))
                node = NativeNode(test, session, parent, index, path, identifier, capability)
                node.start()
                prepared.append(node)
            test.assertEqual(len({node.identifier for node in prepared}), 3)
            test.assertEqual(len({node.port for node in prepared}), 3)
            parent.nodes = tuple(prepared)
            cleanup.callback(gateway_shutdown.close)
            try:
                yield tuple(prepared)
                if overlay:
                    packets = evidence['overlay_packets']
                    test.assertEqual(len(packets), 1, 'missing kernel overlay counter receipt')
                    vni, = packets
                    request('GET', API + '/conjet/swarm/overlay/' + vni, (404,))
            except (OSError, AssertionError, RuntimeError, http.client.HTTPException) as error:
                # Teardown can itself time out. Preserve the first failure without
                # recording peer request bodies or private control parameters.
                for _ in range(8):
                    if error.__context__ is None:
                        break
                    error = error.__context__
                evidence['failure_type'] = type(error).__name__
                evidence['failure_stack'] = [
                    f'{Path(frame.filename).name}:{frame.lineno} {frame.name}'
                    for frame in traceback.extract_tb(error.__traceback__)[-10:]
                ]
                from support import demultiplex
                for node in prepared:
                    status, raw = session.request('GET', node.path + '/logs?stdout=true&stderr=true')
                    if status == 200:
                        output = b'\n'.join(demultiplex(test, raw))[-7000:].decode(errors='replace')
                        evidence.setdefault('peer_logs', []).append(re.sub(r'SWMTKN-1-[A-Za-z0-9-]+|(?<![0-9a-f])[0-9a-f]{64}(?![0-9a-f])', '[redacted]', output).splitlines()[-25:])
                raise



def fixture(client, core, selected, evidence):
    # The registered suite consumes one topology per Swarm case, in matrix order.
    pending = iter(case['id'] for case in selected if case['id'] in ('DC-083', 'DC-084'))

    def next_cohort():
        case = next(pending, None)
        if case is None:
            raise RuntimeError('no owned Swarm fixture remains in the selected matrix')
        test = unittest.TestCase()
        return nodes(test, CaseSession(client()), core, case == 'DC-083',
                     evidence.setdefault(case, {}))

    return next_cohort
