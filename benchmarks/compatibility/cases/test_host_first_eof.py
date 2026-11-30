"""FIX-005: host-first EOF through the native host gateway."""

import json
import socket
import threading
import time
import unittest
from uuid import uuid4

from support import alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_host_first_eof(self):
        session = self.compatibility
        payload = (uuid4().hex + '\n').encode() * 1024
        errors = []
        stopped = threading.Event()
        delivered = threading.Event()
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            listener.listen(1)
            listener.settimeout(0.1)
            port = listener.getsockname()[1]

            def serve():
                try:
                    while not stopped.is_set():
                        try:
                            peer, _ = listener.accept()
                            break
                        except TimeoutError:
                            continue
                    else:
                        return
                    with peer:
                        peer.settimeout(1)
                        request = b''
                        while not request.endswith(b'\r\n\r\n'):
                            chunk = peer.recv(1)
                            if not chunk or len(request) >= 8192:
                                raise RuntimeError('incomplete or oversized HTTP request')
                            request += chunk
                        peer.sendall(b'HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n' + payload)
                    delivered.set()
                except (OSError, RuntimeError) as error:
                    errors.append(repr(error))

            worker = threading.Thread(target=serve)
            worker.start()
            try:
                with alpine(self, session) as image, container(
                    self, session, 'conjet-host-eof-' + uuid4().hex[:12],
                    {'Image': image, 'Cmd': ['/bin/sleep', '30'],
                     'HostConfig': {'NetworkMode': 'bridge'}},
                ) as (path, _):
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)
                    # No Content-Length or chunk framing: wget must read EOF
                    # to complete this close-delimited response. Unlike nc's
                    # duplex mode it does not wait for unrelated local stdin.
                    code, stdout, stderr = exec_command(
                        self, session, path,
                        ['busybox', 'timeout', '-s', 'KILL', '2', 'busybox',
                         'wget', '-q', '-O', '-',
                         f'http://host.docker.internal:{port}/host-first-eof'])
                    self.assertEqual(code, 0, stderr)
                    self.assertEqual(stdout, payload)
                    self.assertEqual(stderr, b'')
                    worker.join(timeout=0.2)
                    self.assertFalse(worker.is_alive())
                    self.assertEqual(errors, [])
                    self.assertTrue(delivered.is_set())
                    # Inspect only the authenticated VMM's connections to our
                    # unique port. TIME_WAIT in the kernel is not an owned fd.
                    until = time.monotonic() + 0.5
                    while True:
                        sockets = session.run_host(
                            ['/usr/sbin/lsof', '-nP', '-a', '-p', str(session.connection.expected_pid),
                             '-iTCP:' + str(port), '-Ff'], timeout=0.5)
                        if sockets.returncode == 1 and not sockets.stdout and not sockets.stderr:
                            break
                        self.assertEqual(sockets.returncode, 0, sockets.stderr)
                        self.assertLess(time.monotonic(), until, sockets.stdout)
                        time.sleep(0.01)
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    self.assertTrue(json.loads(raw)['State']['Running'])
            finally:
                stopped.set()
                worker.join(timeout=1.2)
                self.assertFalse(worker.is_alive(), 'owned host server did not stop')
        session.record({'host_first_eof': True, 'buffered_output_intact': True,
                        'host_relay_socket_released': True, 'container_still_running': True,
                        'host_server_joined': True})
