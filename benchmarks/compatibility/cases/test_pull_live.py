"""Verify a Docker Hub pull without dropping a live PostgreSQL connection."""

from contextlib import ExitStack, closing
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import time
import unittest
import uuid

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout

from image_archives import image_path


DOCKER = Path('/opt/homebrew/bin/docker')
DOCKER_SHA256 = 'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'
POSTGRES = ('docker.io/library/postgres@'
            'sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d')
BUSYBOX = ('docker.io/library/busybox@'
           'sha256:2f00809d318560dc1f14d7c10fffd18bfd4dd133b56b04f60fda7f45719b3950')


def read_exact(channel, count):
    output = bytearray()
    while len(output) < count:
        channel.settimeout(remaining_case_timeout(6))
        data = channel.recv(count - len(output))
        if not data:
            raise EOFError('PostgreSQL closed the active connection')
        output.extend(data)
    return bytes(output)


def messages(channel):
    for _ in range(64):
        kind = read_exact(channel, 1)
        length, = struct.unpack('!I', read_exact(channel, 4))
        if not 4 <= length <= 8192:
            raise ValueError('unbounded PostgreSQL fixture response')
        payload = read_exact(channel, length - 4)
        if kind == b'E':
            raise RuntimeError('PostgreSQL rejected the fixture request')
        if kind == b'Z':
            return
        yield kind, payload
    raise ValueError('too many PostgreSQL fixture response messages')


def startup_payload():
    fields = b'user\0fixture\0database\0fixture\0client_encoding\0UTF8\0\0'
    return struct.pack('!II', len(fields) + 8, 196608) + fields


def data_row(payload):
    count, = struct.unpack_from('!H', payload)
    if count != 2:
        raise ValueError('unexpected PostgreSQL fixture column count')
    values = []
    offset = 2
    for _ in range(count):
        length, = struct.unpack_from('!I', payload, offset)
        offset += 4
        end = offset + length
        if end > len(payload):
            raise ValueError('truncated PostgreSQL fixture data row')
        values.append(payload[offset:end])
        offset = end
    if offset != len(payload):
        raise ValueError('unexpected trailing PostgreSQL fixture data')
    return values


class CompatibilityTests(unittest.TestCase):
    def test_active_postgres(self):
        session = self.compatibility
        connection = session.connection
        with DOCKER.open('rb') as stream:
            self.assertEqual(hashlib.file_digest(stream, 'sha256').hexdigest(), DOCKER_SHA256)
        name = 'conjet-pull-' + uuid.uuid4().hex[:12]

        with tempfile.TemporaryDirectory(dir=connection.root) as scratch, ExitStack() as cleanup:
            root = Path(scratch)
            config = root / 'config'
            config.mkdir(mode=0o700)
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                   'TMPDIR': str(root)}
            command = [DOCKER, '--host', f'unix://{connection.endpoint}']

            def call(*args, timeout=15, check=True):
                with closing(connection.peer(timeout=remaining_case_timeout(5))) as peer:
                    peer.connect()
                result = session.run_host([*command, *args], cwd=root, env=env, timeout=timeout)
                if check:
                    self.assertEqual(result.returncode, 0, (args, result.stdout, result.stderr))
                with closing(connection.peer(timeout=remaining_case_timeout(5))) as peer:
                    peer.connect()
                return result.stdout

            def remove_image(image):
                status, raw = session.request('DELETE', image_path(image))
                self.assertIn(status, (200, 404), raw)

            for image in (POSTGRES, BUSYBOX):
                status, raw = session.request('GET', image_path(image) + '/json')
                self.assertEqual(status, 404, raw)
                cleanup.callback(remove_image, image)

            call('pull', '--platform', 'linux/arm64', POSTGRES, timeout=80)
            cleanup.callback(call, 'volume', 'rm', name + '-sql', check=False)
            call('volume', 'create', name + '-sql')
            cleanup.callback(call, 'rm', '--force', name, check=False)
            call('run', '--detach', '--pull', 'never', '--name', name,
                 '--publish', '127.0.0.1::5432/tcp',
                 '--mount', f'type=volume,source={name}-sql,target=/var/lib/postgresql/data',
                 '--env', 'POSTGRES_HOST_AUTH_METHOD=trust',
                 '--env', 'POSTGRES_USER=fixture', '--env', 'POSTGRES_DB=fixture',
                 '--health-cmd', 'pg_isready -h 127.0.0.1 -U fixture -d fixture',
                 '--health-interval', '1s', '--health-timeout', '2s', POSTGRES)

            def inspect():
                return json.loads(call('inspect', name))[0]

            until = time.monotonic() + remaining_case_timeout(65)
            while True:
                detail = inspect()
                self.assertTrue(detail['State']['Running'])
                if detail['State']['Health']['Status'] == 'healthy':
                    break
                self.assertLess(time.monotonic(), until, 'PostgreSQL did not become healthy')
                time.sleep(0.25)
            publication, = detail['NetworkSettings']['Ports']['5432/tcp']
            self.assertEqual(publication['HostIp'], '127.0.0.1')
            port = int(publication['HostPort'])

            def send(channel, payload):
                channel.settimeout(remaining_case_timeout(6))
                channel.sendall(payload)

            def query(channel, statement):
                body = statement.encode() + b'\0'
                send(channel, b'Q' + struct.pack('!I', len(body) + 4) + body)
                row, = [data_row(payload) for kind, payload in messages(channel) if kind == b'D']
                return row

            with session.published_tcp(port) as database:
                send(database, startup_payload())
                auth, = [payload for kind, payload in messages(database) if kind == b'R']
                self.assertEqual(auth, bytes(4))
                before = query(database, "CREATE TABLE conjet_canary(v text); "
                               "INSERT INTO conjet_canary VALUES ('persisted'); "
                               "SELECT v, pg_backend_pid() FROM conjet_canary")
                self.assertEqual(before[0], b'persisted')
                self.assertTrue(before[1].isdigit())
                call('pull', '--platform', 'linux/arm64', BUSYBOX, timeout=85)
                self.assertEqual(query(database, 'SELECT v, pg_backend_pid() FROM conjet_canary'), before)
                send(database, b'X\0\0\0\4')

            after = inspect()
            self.assertEqual(after['Id'], detail['Id'])
            self.assertEqual(after['State']['StartedAt'], detail['State']['StartedAt'])
            pin = json.loads(call('image', 'inspect', BUSYBOX))[0]
            self.assertIn(BUSYBOX.removeprefix('docker.io/library/'),
                          [item.removeprefix('docker.io/library/') for item in pin['RepoDigests']])
            smoke = 'conjet-pulled-' + uuid.uuid4().hex[:12]
            cleanup.callback(call, 'rm', '--force', smoke, check=False)
            self.assertEqual(call('run', '--rm', '--pull', 'never', '--network', 'none',
                                  '--name', smoke, BUSYBOX, '/bin/busybox', 'echo', 'fresh-image'),
                             b'fresh-image\n')

        session.record({'backend_survived': True, 'database_contents': 'persisted',
                        'container_identity_unchanged': True, 'image': BUSYBOX,
                        'new_image_stdout': 'fresh-image'})
