"""Interactive conformance fixtures and pending contracts."""

from contextlib import closing, contextmanager, ExitStack
import json
import socket
import time
import unittest
from urllib.parse import urlencode
import uuid

import websocket_fixture
from support import API, alpine, container, demultiplex, exec_command

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout


class CompatibilityTests(unittest.TestCase):
    def verify_non_tty_streams(self, session, path):
        def create(script, stdin=False):
            code, body = session.request('POST', path + '/exec', {
                'Cmd': ['/bin/sh', '-c', script], 'Tty': False,
                'AttachStdin': stdin, 'AttachStdout': True, 'AttachStderr': True,
            })
            self.assertEqual(code, 201, body)
            return API + '/exec/' + json.loads(body)['Id']

        def inspect(identifier):
            code, body = session.request('GET', identifier + '/json')
            self.assertEqual(code, 200, body)
            return json.loads(body)

        @contextmanager
        def attach(identifier):
            with closing(session.connection.peer(timeout=remaining_case_timeout(5))) as peer:
                peer.request('POST', identifier + '/start', json.dumps({'Tty': False, 'Detach': False}), {
                    'Content-Type': 'application/json', 'Connection': 'Upgrade', 'Upgrade': 'tcp',
                })
                with peer.sock.makefile('rb') as wire:
                    status = wire.readline(512)
                    self.assertTrue(status.startswith(b'HTTP/1.1 101 '), status)
                    for _ in range(32):
                        header = wire.readline(512)
                        self.assertTrue(header.endswith(b'\r\n'), header)
                        if header == b'\r\n':
                            break
                    else:
                        self.fail('too many exec upgrade response headers')
                    yield peer.sock, wire

        with ExitStack() as active:
            streams = []
            for label, exit_code in (('alpha', 21), ('beta', 22)):
                identifier = create(f'cat; printf "eof:{label}"; printf "err:{label}" >&2; exit {exit_code}',
                                    stdin=True)
                channel, wire = active.enter_context(attach(identifier))
                streams.append((identifier, channel, wire, label, exit_code))
            for identifier, channel, _, label, _ in streams:
                self.assertIs(inspect(identifier)['Running'], True)
                channel.sendall(f'input:{label}\n'.encode())
                channel.shutdown(socket.SHUT_WR)
            for identifier, _, wire, label, exit_code in streams:
                self.assertEqual(demultiplex(self, wire.read(4097)),
                                 (f'input:{label}\neof:{label}'.encode(), f'err:{label}'.encode()))
                state = inspect(identifier)
                self.assertIs(state['Running'], False, state)
                self.assertEqual(state['ExitCode'], exit_code, state)

        disconnected = create(
            'printf ready; sleep 0.35; printf detached; printf stderr >&2; '
            'printf kept >/tmp/non-tty-exec-proof; exit 23',
        )
        with attach(disconnected) as (_, wire):
            header = wire.read(8)
            self.assertEqual(header, b'\x01\0\0\0\0\0\0\x05')
            self.assertEqual(wire.read(5), b'ready')
        while (state := inspect(disconnected))['Running']:
            time.sleep(0.025)
        self.assertEqual(state['ExitCode'], 23, state)
        self.assertEqual(exec_command(self, session, path, ['/bin/cat', '/tmp/non-tty-exec-proof']),
                         (0, b'kept', b''))

    def test_attach_reconnect(self):
        'DC-015: StdinOnce false survives attach disconnect and reconnect without premature EOF.'
        session = self.compatibility
        name = 'conjet-attach-' + uuid.uuid4().hex
        command = (
            'while IFS= read -r line; do '
            'if [ "$line" = finish ]; then printf "done\n"; exit 23; fi; '
            'printf "echo:%s\n" "$line"; done; printf "unexpected-eof\n" >&2; exit 99'
        )

        @contextmanager
        def attach(path, retry=False):
            deadline = time.monotonic() + 3
            while True:
                peer = session.connection.peer(timeout=4)
                try:
                    peer.connect()
                    channel = peer.sock
                    channel.sendall((
                        f'POST {path}/attach?stream=true&stdin=true&stdout=true&stderr=true HTTP/1.1\r\n'
                        'Host: localhost\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: 0\r\n\r\n'
                    ).encode())
                    with channel.makefile('rb', buffering=0) as wire:
                        status = wire.readline(512)
                        headers = {}
                        while True:
                            header = wire.readline(512)
                            if header == b'\r\n':
                                break
                            self.assertTrue(header.endswith(b'\r\n'), repr(header))
                            key, value = header.split(b':', 1)
                            headers[key.lower()] = value.strip()
                            self.assertLessEqual(len(headers), 32)
                        if not (retry and status.startswith(b'HTTP/1.1 409 ')
                                and time.monotonic() < deadline):
                            self.assertTrue(status.startswith(b'HTTP/1.1 101 '), repr(status))
                            self.assertEqual(headers.get(b'upgrade', b'').lower(), b'tcp')
                            yield channel, wire
                            return
                finally:
                    peer.close()
                time.sleep(0.025)

        def read_exact(wire, count):
            data = bytearray()
            while len(data) < count:
                piece = wire.read(count - len(data))
                self.assertTrue(piece, f'EOF after {len(data)}/{count} stream bytes')
                data.extend(piece)
            return bytes(data)

        def lines(wire, expected):
            out = bytearray()
            while len(out) < len(expected):
                header = read_exact(wire, 8)
                self.assertEqual(header[:4], b'\x01\0\0\0')
                size = int.from_bytes(header[4:], 'big')
                self.assertIn(size, range(1, 513))
                out.extend(read_exact(wire, size))
            self.assertEqual(bytes(out), expected)

        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sh', '-c', command], 'Tty': False,
                'OpenStdin': True, 'StdinOnce': False, 'AttachStdin': True,
                'AttachStdout': True, 'AttachStderr': True, 'HostConfig': {'NetworkMode': 'none'},
        }) as (path, _):
            status, body = session.request('POST', path + '/start')
            self.assertEqual(status, 204, body)
            with attach(path) as (channel, wire):
                channel.sendall(b'first\n')
                lines(wire, b'echo:first\n')
            status, body = session.request('GET', path + '/json')
            self.assertEqual(status, 200, body)
            inspect = json.loads(body)
            self.assertIs(inspect['State']['Running'], True)
            self.assertIs(inspect['Config']['OpenStdin'], True)
            self.assertIs(inspect['Config']['StdinOnce'], False)
            with attach(path, retry=True) as (channel, wire):
                channel.sendall(b'second\nfinish\n')
                lines(wire, b'echo:second\ndone\n')
            status, body = session.request('POST', path + '/wait?condition=not-running')
            self.assertEqual(status, 200, body)
            self.assertEqual(json.loads(body)['StatusCode'], 23)
        session.record({'first': 'echo:first', 'second': 'echo:second',
                        'survived_disconnect': True, 'exit': 23})

    def test_tty_resize(self):
        'DC-016: TTY allocation and resize update guest dimensions; non-TTY stdout and stderr remain separate.'
        session = self.compatibility
        token = 'conjet-terminal-' + uuid.uuid4().hex[:16]
        height, width = 37, 119
        script = r'''
            test -t 1 && test -t 2 || exit 40
            exec 3<&1
            printf 'tty-stdout\n'
            printf 'tty-stderr\n' >&2
            i=0
            while [ "$i" -lt 120 ]; do
                size=$(stty size <&3 2>/dev/null) || exit 41
                if [ "$size" = "$1" ]; then
                    printf 'dimensions:%s\n' "$size"
                    exit 17
                fi
                i=$((i+1))
                sleep 0.05
            done
            exit 42
        '''

        with alpine(self, session) as image, container(self, session, token, {
                'Image': image, 'Cmd': ['/bin/sleep', '120'],
                'HostConfig': {'NetworkMode': 'none'},
        }) as (path, _):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            status, raw = session.request('POST', path + '/exec', {
                'Cmd': ['/bin/sh', '-c', script, 'fixture', f'{height} {width}'],
                'AttachStdout': True, 'AttachStderr': True, 'Tty': True,
            })
            self.assertEqual(status, 201, raw)
            identifier = API + '/exec/' + json.loads(raw)['Id']
            resize = identifier + f'/resize?h={height}&w={width}'

            with closing(session.connection.peer(timeout=remaining_case_timeout(12))) as peer:
                # Send the attach request on a separate connection. Read its
                # bounded output after a successful resize on the API connection.
                peer.request('POST', identifier + '/start', json.dumps({'Tty': True, 'Detach': False}),
                             {'Content-Type': 'application/json'})
                deadline = time.monotonic() + remaining_case_timeout(5)
                while True:
                    status, raw = session.request('GET', identifier + '/json')
                    self.assertEqual(status, 200, raw)
                    state = json.loads(raw)
                    if state['Running']:
                        status, raw = session.request('POST', resize)
                        if status == 200:
                            break
                        self.assertIn(status, (404, 409), raw)
                    else:
                        self.assertIn(state.get('ExitCode'), (None, 0), raw)
                    self.assertLess(time.monotonic(), deadline, raw)
                    time.sleep(0.04)
                peer.sock.settimeout(remaining_case_timeout(10))
                with peer.getresponse() as response:
                    status, output = response.status, response.read(4097)
            self.assertEqual(status, 200, output)
            self.assertEqual(output, b'tty-stdout\r\ntty-stderr\r\n' +
                             f'dimensions:{height} {width}\r\n'.encode())
            status, raw = session.request('GET', identifier + '/json')
            self.assertEqual(status, 200, raw)
            terminal = json.loads(raw)
            self.assertIs(terminal['ProcessConfig']['tty'], True)
            self.assertIs(terminal['Running'], False)
            self.assertEqual(terminal['ExitCode'], 17)

            raw = exec_command(self, session, path, [
                '/bin/sh', '-c', 'test ! -t 1 && test ! -t 2 || exit 43; '
                'printf "split-stdout\n"; printf "split-stderr\n" >&2; exit 19',
            ])
            self.assertEqual(raw, (19, b'split-stdout\n', b'split-stderr\n'))
            self.verify_non_tty_streams(session, path)
        session.record({'tty_dimensions': [height, width], 'combined_tty_output': True,
                        'split_non_tty_output': True, 'exec_exits': [17, 19, 21, 22, 23],
                        'concurrent_exec_stdin_eof': True, 'non_tty_process_survived_client_close': True})

    def test_detach_keys(self):
        'DC-017: Detach sequence split across reads detaches without dropping ordinary input or stopping container.'
        session = self.compatibility
        name = 'conjet-detach-' + uuid.uuid4().hex[:16]
        script = (
            'stty -echo || exit 40; printf "terminal-ready\n"; '
            'while IFS= read -r line; do '
            'printf "received:%s\n" "$line"; [ "$line" != finish ] || exit 23; done; exit 99'
        )

        @contextmanager
        def live(path, logs):
            options = {'stream': 'true', 'stdin': 'true', 'stdout': 'true', 'stderr': 'true',
                       'detachKeys': 'x,y', 'logs': str(logs).lower()}
            deadline = time.monotonic() + 5
            while True:
                peer = session.connection.peer(timeout=5)
                try:
                    peer.connect()
                    channel = peer.sock
                    channel.sendall((
                        f'POST {path}/attach?{urlencode(options)} HTTP/1.1\r\nHost: localhost\r\n'
                        'Connection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: 0\r\n\r\n'
                    ).encode())
                    with channel.makefile('rb', buffering=0) as wire:
                        result = wire.readline(512)
                        headers = {}
                        while True:
                            line = wire.readline(512)
                            self.assertTrue(line.endswith(b'\r\n'), repr(line))
                            if line == b'\r\n':
                                break
                            key, value = line.split(b':', 1)
                            headers[key.lower()] = value.strip()
                            self.assertLessEqual(len(headers), 32)
                        if not (result.startswith(b'HTTP/1.1 409 ') and time.monotonic() < deadline):
                            self.assertTrue(result.startswith(b'HTTP/1.1 101 '), repr(result))
                            self.assertEqual(headers[b'upgrade'].lower(), b'tcp')
                            yield channel, wire
                            return
                finally:
                    peer.close()
                time.sleep(0.03)

        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sh', '-c', script], 'Tty': True,
                'OpenStdin': True, 'StdinOnce': False, 'AttachStdin': True, 'AttachStdout': True,
                'HostConfig': {'NetworkMode': 'none'},
        }) as (path, _):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            with live(path, logs=True) as (channel, wire):
                self.assertEqual(wire.readline(256), b'terminal-ready\r\n')
                channel.sendall(b'ordinary-before\n')
                self.assertEqual(wire.readline(256), b'received:ordinary-before\r\n')
                channel.sendall(b'x')
                time.sleep(0.12)
                channel.sendall(b'z\n')
                self.assertEqual(wire.readline(256), b'received:xz\r\n')
                channel.sendall(b'x')
                time.sleep(0.12)
                channel.sendall(b'y')
                self.assertEqual(wire.read(1), b'')
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            detail = json.loads(raw)
            self.assertIs(detail['Config']['Tty'], True)
            self.assertIs(detail['State']['Running'], True)
            with live(path, logs=False) as (channel, wire):
                channel.sendall(b'ordinary-after\nfinish\n')
                self.assertEqual(wire.readline(256), b'received:ordinary-after\r\n')
                self.assertEqual(wire.readline(256), b'received:finish\r\n')
            status, raw = session.request('POST', path + '/wait?condition=not-running')
            self.assertEqual(status, 200, raw)
            self.assertEqual(json.loads(raw)['StatusCode'], 23)
        session.record({'split_detach': True, 'mismatched_prefix_preserved': True,
                        'reattached_live_tty': True, 'exit': 23})

    def test_websocket_attach(self):
        'DC-018: WebSocket masking, ping, close, backpressure and disconnect have bounded memory and correct stream behavior.'
        session = self.compatibility
        name = 'conjet-websocket-' + uuid.uuid4().hex[:16]
        config = {'OpenStdin': True, 'StdinOnce': False,
                  'AttachStdout': True, 'AttachStderr': True,
                  'HostConfig': {'NetworkMode': 'none'}}

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        def running(path):
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            self.assertIs(json.loads(raw)['State']['Running'], True)

        with alpine(self, session) as image:
            script = 'while IFS= read -r line; do printf "echo:%s\n" "$line"; done'
            with container(self, session, name + '-echo', {
                    **config, 'Image': image, 'Cmd': ['/bin/sh', '-c', script],
            }) as (path, _):
                start(path)
                with websocket_fixture.open_attach(self, session, path) as (channel, wire):
                    channel.sendall(websocket_fixture.frame(2, b'masked-message\n'))
                    websocket_fixture.output(self, wire, b'echo:masked-message\n')
                    channel.sendall(websocket_fixture.frame(9, b'owned-ping'))
                    self.assertEqual(websocket_fixture.receive(self, wire), (10, b'owned-ping'))
                    channel.sendall(websocket_fixture.frame(8, b'\x03\xe8'))
                    self.assertEqual(websocket_fixture.receive(self, wire), (8, b'\x03\xe8'))
                running(path)
                with websocket_fixture.open_attach(self, session, path) as (channel, wire):
                    channel.sendall(websocket_fixture.frame(2, b'after-close\n'))
                    websocket_fixture.output(self, wire, b'echo:after-close\n')
                running(path)

            with container(self, session, name + '-pressure', {
                    **config, 'Image': image, 'Cmd': ['/bin/sleep', '120'],
            }) as (path, _):
                start(path)
                before = session.sample_engine_rss('before_backpressure')
                with websocket_fixture.open_attach(self, session, path) as (channel, _):
                    payload = b'z' * 16384
                    channel.settimeout(0.25)
                    completed = 0
                    deadline = time.monotonic() + 5
                    with self.assertRaises((TimeoutError, BrokenPipeError, ConnectionResetError)):
                        while completed < 512 and time.monotonic() < deadline:
                            channel.sendall(websocket_fixture.frame(2, payload))
                            completed += 1
                    self.assertGreater(completed, 0)
                    self.assertLess(completed, 512)
                    peak = session.sample_engine_rss('during_backpressure')
                    self.assertLessEqual(peak - before, 32 * 1024 * 1024)
                    status, raw = session.request('GET', API + '/_ping')
                    self.assertEqual((status, raw), (200, b'OK'))
                    running(path)
                status, raw = session.request('POST', path + '/stop?t=1')
                self.assertEqual(status, 204, raw)
        session.record({'masked_input_echoed': True, 'ping_payload_echoed': True,
                        'normal_close': True, 'stdin_reconnected': True,
                        'producer_backpressured': True, 'owned_engine_rss_growth_under_bytes': 33554432,
                        'control_api_responsive': True, 'stopped_after_disconnect': True})
