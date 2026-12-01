"""Bounded, session-owned HTTP observer for Compose create, never start/up.

The upstream HTTP client measures request/connect through complete response read.
Compose's own buffering/proxy overhead remains in the separately measured CLI
duration. No request bodies, environment values or credentials are retained.
"""
import hashlib
import http.client
import http.server
import json
import os
import re
import socket
import socketserver
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

LIMIT = 16 * 1024 * 1024


def route(path):
    return re.sub(r'^/v[0-9]+\.[0-9]+/', '/', urlsplit(path).path)


def permitted(method, path):
    path = route(path)
    if method in ('GET', 'HEAD'):
        return path != '/events' and not path.endswith(('/logs', '/attach', '/stats'))
    return method == 'POST' and (path in ('/containers/create', '/networks/create', '/volumes/create')
                                 or re.fullmatch(r'/networks/[^/]+/connect', path) is not None)


class Connection(http.client.HTTPConnection):
    def __init__(self, owner):
        super().__init__('localhost')
        self.owner = owner

    def connect(self):
        with self.owner.lock:
            if self.owner.closing:
                raise RuntimeError("observer closing")
            self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(max(0.001, self.owner.deadline - time.monotonic()))
        self.sock.connect(str(self.owner.endpoint))


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'

    def log_message(self, *unused):
        pass

    def forward(self):
        owner = self.server.owner
        client = Connection(owner)
        with owner.lock:
            owner.clients.add(client)
        try:
            if not permitted(self.command, self.path):
                raise ValueError('create-only observer rejected method/path')
            if self.headers.get('Transfer-Encoding'):
                raise ValueError('chunked request is outside create-only contract')
            length = int(self.headers.get('Content-Length', '0'))
            if not 0 <= length <= LIMIT:
                raise ValueError('create request exceeds bound')
            body = self.rfile.read(length)
            if len(body) != length:
                raise ValueError('incomplete create request')
            headers = {key: value for key, value in self.headers.items()
                       if key.lower() not in ('host', 'connection', 'content-length', 'transfer-encoding')}
            headers['Connection'] = 'close'
            started = time.monotonic_ns()
            client.request(self.command, self.path, body, headers)
            response = client.getresponse()
            payload = response.read(LIMIT + 1)
            finished = time.monotonic_ns()
            if len(payload) > LIMIT:
                raise ValueError('create response exceeds bound')
            if self.command == 'POST' and route(self.path) == '/containers/create':
                if response.status != 201:
                    raise ValueError('create API did not return 201')
                identifier = json.loads(payload)['Id']
                if not re.fullmatch('[a-f0-9]{64}', identifier):
                    raise ValueError('invalid create response identity')
                with owner.lock:
                    if len(owner.requests) >= 64:
                        raise ValueError('create observation capacity exceeded')
                    owner.requests.append({'container_id': identifier,
                                           'client_start_ns': started - owner.origin,
                                           'client_end_ns': finished - owner.origin,
                                           'client_elapsed_ns': finished - started,
                                           'request_bytes': length, 'response_bytes': len(payload),
                                           'image': json.loads(body)['Image'],
                                           'request_sha256': hashlib.sha256(body).hexdigest()})
            self.send_response(response.status)
            for key, value in response.getheaders():
                if key.lower() not in ('connection', 'content-length', 'transfer-encoding'):
                    self.send_header(key, value)
            self.send_header('Content-Length', str(len(payload)))
            self.send_header('Connection', 'close')
            self.end_headers()
            if self.command != 'HEAD':
                self.wfile.write(payload)
        except (OSError, ValueError, KeyError, TypeError, RuntimeError, http.client.HTTPException) as error:
            with owner.lock:
                if len(owner.errors) < 64:
                    owner.errors.append(type(error).__name__ + ': ' + str(error)[:200])
            self.close_connection = True
            try:
                self.send_error(502, 'create-only observer rejected or failed request')
            except OSError:
                pass
        finally:
            client.close()
            with owner.lock:
                owner.clients.discard(client)

    do_GET = do_HEAD = do_POST = do_DELETE = do_PUT = forward


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    request_queue_size = 8

    def __init__(self, path, owner):
        self.owner = owner
        self.slots = threading.BoundedSemaphore(8)
        self.active = set()
        super().__init__(str(path), Handler)

    def get_request(self):
        request, address = super().get_request()
        request.settimeout(max(0.001, self.owner.deadline - time.monotonic()))
        return request, address

    def process_request(self, request, address):
        if not self.slots.acquire(blocking=False):
            with self.owner.lock:
                if len(self.owner.errors) < 64:
                    self.owner.errors.append('observer concurrency exceeded')
            request.close()
            return
        with self.owner.lock:
            self.active.add(request)
        try:
            super().process_request(request, address)
        except BaseException:
            self.finish_request_slot(request)
            raise

    def finish_request_slot(self, request):
        with self.owner.lock:
            self.active.discard(request)
        self.slots.release()

    def process_request_thread(self, request, address):
        try:
            super().process_request_thread(request, address)
        finally:
            self.finish_request_slot(request)


class Observer:
    def __init__(self, endpoint, deadline):
        self.endpoint = Path(endpoint)
        self.path = self.endpoint.with_name('create-observer.sock')
        self.deadline, self.origin = deadline, time.monotonic_ns()
        self.requests, self.errors = [], []
        self.lock = threading.Lock()
        self.clients, self.closing = set(), False

    def __enter__(self):
        self.server = Server(self.path, self)
        os.chmod(self.path, 0o600)
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={'poll_interval': 0.02})
        self.thread.start()
        return self

    def __exit__(self, *unused):
        self.server.shutdown()
        with self.lock:
            self.closing = True
            sockets = [*self.server.active, *[c.sock for c in self.clients if c.sock is not None]]
            for connection in sockets:
                try:
                    connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
        self.server.server_close()
        self.thread.join(timeout=2)
        self.path.unlink()
        if self.thread.is_alive():
            raise RuntimeError('create observer did not stop')

    def checked_requests(self, identifiers):
        if self.errors or len(self.requests) != 4 or {x['container_id'] for x in self.requests} != set(identifiers):
            raise AssertionError('incomplete or failed create HTTP observation: ' + str(self.errors))
        return sorted(self.requests, key=lambda row: row['client_start_ns'])
