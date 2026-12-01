import http.client
import http.server
import json
import socket
import socketserver
import tempfile
import threading
import time
import unittest
from pathlib import Path

from compatibility.create_observer import Observer, permitted


class UnixClient(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__('localhost', timeout=1)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(1)
        self.sock.connect(str(self.path))


class CreateObserverTests(unittest.TestCase):
    def test_rejects_start_exec_build_and_streams(self):
        for path in ['/v1.47/containers/a/start', '/containers/a/restart', '/exec/a/start',
                     '/build', '/images/create', '/containers/a/attach']:
            self.assertFalse(permitted('POST', path))
        self.assertFalse(permitted('GET', '/events'))
        self.assertTrue(permitted('POST', '/v1.47/containers/create?name=fixture'))

    def test_round_trip_correlation_and_no_retained_environment(self):
        calls = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                data = self.rfile.read(int(self.headers['Content-Length']))
                calls.append(data)
                time.sleep(0.01)
                payload = json.dumps({'Id': str(len(calls)) * 64}).encode()
                self.send_response(201)
                self.send_header('Content-Length', str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'upstream.sock'
            server = socketserver.UnixStreamServer(str(path), Handler)
            thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.01})
            thread.start()
            try:
                with Observer(path, time.monotonic() + 2) as observer:
                    for _ in range(4):
                        client = UnixClient(observer.path)
                        try:
                            client.request('POST', '/v1.47/containers/create',
                                           json.dumps({'Image': 'same-image', 'Env': ['SECRET=private-test-value']}))
                            response = client.getresponse()
                            self.assertEqual(response.status, 201)
                            response.read()
                        finally:
                            client.close()
                    rows = observer.checked_requests([str(i) * 64 for i in range(1, 5)])
                    self.assertTrue(all(row['client_elapsed_ns'] >= 10_000_000 for row in rows))
                    self.assertNotIn('private-test-value', json.dumps(rows))
                self.assertFalse(observer.path.exists())
                self.assertFalse(observer.thread.is_alive())
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=1)
            self.assertFalse(thread.is_alive())

    def test_cleanup_interrupts_incomplete_client_body(self):
        with tempfile.TemporaryDirectory() as directory:
            with Observer(Path(directory) / 'upstream.sock', time.monotonic() + 60) as observer:
                client = socket.socket(socket.AF_UNIX)
                client.connect(str(observer.path))
                client.sendall(b'POST /containers/create HTTP/1.0\r\nContent-Length: 100\r\n\r\n{')
                deadline = time.monotonic() + 1
                while not observer.server.active and time.monotonic() < deadline:
                    time.sleep(0.001)
                self.assertTrue(observer.server.active)
                start = time.monotonic()
            client.close()
            self.assertLess(time.monotonic() - start, 1)
            self.assertFalse(observer.server.active)
            self.assertFalse(observer.clients)

    def test_failed_or_missing_requests_never_qualify(self):
        observer = Observer(Path('/unused'), time.monotonic() + 1)
        with self.assertRaisesRegex(AssertionError, 'incomplete'):
            observer.checked_requests([])
        observer.requests = [{'container_id': str(i) * 64} for i in range(4)]
        observer.errors.append('timeout')
        with self.assertRaisesRegex(AssertionError, 'failed'):
            observer.checked_requests([str(i) * 64 for i in range(4)])
