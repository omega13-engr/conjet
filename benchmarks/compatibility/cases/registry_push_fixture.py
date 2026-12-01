"""A disposable Distribution endpoint that returns a non-UUID upload location."""

from contextlib import contextmanager
from hashlib import sha256
from http.server import BaseHTTPRequestHandler
import json
from dataclasses import dataclass, field
import socket
import threading
from urllib.parse import parse_qs, urlsplit

MAX_BODY = 16 * 1024 * 1024
REPOSITORY = 'compat/push-proof'


def digest(payload):
    return 'sha256:' + sha256(payload).hexdigest()


@dataclass
class Registry:
    authority: str
    scheme: str = 'http'
    repository: str = REPOSITORY
    blobs: dict = field(default_factory=dict)
    manifests: dict = field(default_factory=dict)
    uploads: dict = field(default_factory=dict)
    posted: int = 0
    completed: list = field(default_factory=list)
    deny: bool = False
    drop_upload: bool = False
    dropped: int = 0

    def upload_path(self, session):
        return f'/v2/{self.repository}/blobs/uploads/{session}'

    def location(self, session):
        return f'{self.scheme}://{self.authority}{self.upload_path(session)}?_state=owned&generation=2'


@contextmanager
def push_registry(server, *, advertised_port=None, tls_context=None):
    fixture = Registry(f'127.0.0.1:{advertised_port or server.server_port}',
                       scheme='https' if tls_context is not None else 'http')
    prefix = f'/v2/{fixture.repository}/'
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'

        def setup(self):
            self.request.settimeout(5)
            if tls_context is not None:
                self.request = tls_context.wrap_socket(self.request, server_side=True)
            super().setup()

        def log_message(self, *_):
            pass

        def handle_one_request(self):
            try:
                if tls_context is None and self.connection.recv(1, socket.MSG_PEEK) == b'\x16':
                    self.connection.sendall(b'HTTP/1.1 400 Bad Request\r\n'
                                            b'Content-Length: 0\r\nConnection: close\r\n\r\n')
                    self.close_connection = True
                    return
                super().handle_one_request()
            except (TimeoutError, BrokenPipeError, ConnectionResetError):
                self.close_connection = True

        def reply(self, status, body=b'', *, headers=()):
            self.send_response(status)
            self.send_header('Connection', 'close')
            self.send_header('Docker-Distribution-API-Version', 'registry/2.0')
            self.send_header('Content-Length', str(len(body)))
            for key, value in headers:
                self.send_header(key, value)
            self.end_headers()
            if self.command != 'HEAD':
                self.wfile.write(body)

        def read_body(self):
            if self.headers.get('Transfer-Encoding') == 'chunked':
                payload = bytearray()
                while True:
                    line = self.rfile.readline(40)
                    if not line.endswith(b'\r\n'):
                        raise ValueError('invalid fixture upload framing')
                    size = int(line.strip(), 16)
                    if size + len(payload) > MAX_BODY:
                        raise ValueError('fixture upload exceeds its bound')
                    chunk = self.rfile.read(size)
                    if len(chunk) != size or self.rfile.read(2) != b'\r\n':
                        raise ValueError('truncated fixture upload')
                    if not size:
                        return bytes(payload)
                    payload.extend(chunk)
            length = int(self.headers.get('Content-Length', '0'))
            if not 0 <= length <= MAX_BODY:
                raise ValueError('invalid fixture upload length')
            payload = self.rfile.read(length)
            if len(payload) != length:
                raise ValueError('truncated fixture upload')
            return payload

        def do_HEAD(self):
            self.do_GET()

        def do_GET(self):
            path = urlsplit(self.path).path
            if path == '/v2/':
                self.reply(200, b'{}')
            elif path.startswith(prefix + 'blobs/') and (entry := fixture.blobs.get(path.rsplit('/', 1)[1])) is not None:
                index = path.rsplit('/', 1)[1]
                self.reply(200, entry, headers=(('Docker-Content-Digest', index),
                                                ('Content-Type', 'application/octet-stream')))
            elif path.startswith(prefix + 'manifests/'):
                entry = fixture.manifests.get(path.rsplit('/', 1)[1])
                if entry is None:
                    self.reply(404, b'{"errors":[{"code":"MANIFEST_UNKNOWN","message":"manifest unknown"}]}',
                               headers=(('Content-Type', 'application/json'),))
                    return
                content, media = entry
                self.reply(200, content, headers=(('Docker-Content-Digest', digest(content)),
                                                  ('Content-Type', media)))
            else:
                self.reply(404)

        def do_POST(self):
            if urlsplit(self.path).path != prefix + 'blobs/uploads/':
                self.reply(404)
                return
            if fixture.deny:
                self.reply(401, headers=(('WWW-Authenticate', 'Basic realm="owned-compat-fixture"'),))
                return
            with lock:
                fixture.posted += 1
                upload = f'opaque.Conjet_~{fixture.posted}'
                fixture.uploads[upload] = b''
            self.reply(202, headers=(('Location', fixture.location(upload)),
                                     ('Docker-Upload-UUID', upload), ('Range', '0-0')))

        def upload(self):
            parsed = urlsplit(self.path)
            upload = parsed.path.removeprefix(prefix + 'blobs/uploads/')
            query = parse_qs(parsed.query)
            if (upload not in fixture.uploads or query.get('_state') != ['owned']
                    or query.get('generation') != ['2']):
                raise ValueError('fixture upload location lost its session state')
            return upload, query

        def disconnect_upload(self):
            with lock:
                if not fixture.drop_upload:
                    return False
                fixture.drop_upload = False
                fixture.deny = True
            if not self.rfile.peek(1):
                raise ValueError('expected data in the interrupted upload')
            fixture.dropped += 1
            self.connection.shutdown(socket.SHUT_RDWR)
            self.close_connection = True
            return True

        def do_PATCH(self):
            try:
                upload, _ = self.upload()
                if self.disconnect_upload():
                    return
                body = self.read_body()
                total = len(fixture.uploads[upload]) + len(body)
                if total > MAX_BODY:
                    raise ValueError('fixture upload exceeds its bound')
                fixture.uploads[upload] += body
            except (KeyError, ValueError):
                self.reply(400)
                return
            self.reply(202, headers=(('Location', fixture.location(upload)),
                                     ('Docker-Upload-UUID', upload),
                                     ('Range', f'0-{max(total - 1, 0)}')))

        def do_PUT(self):
            path = urlsplit(self.path).path
            if fixture.deny:
                self.reply(401, headers=(('WWW-Authenticate', 'Basic realm="owned-compat-fixture"'),))
                return
            try:
                if path.startswith(prefix + 'manifests/'):
                    body = self.read_body()
                    media = self.headers.get('Content-Type')
                    document = json.loads(body)
                    if 'manifests' in document:
                        if any(entry['digest'] not in fixture.manifests for entry in document['manifests']):
                            raise ValueError('index referred to an absent fixture manifest')
                    else:
                        references = [document['config']['digest'], *(layer['digest'] for layer in document['layers'])]
                        if any(reference not in fixture.blobs for reference in references):
                            raise ValueError('manifest referred to an absent fixture blob')
                    index = digest(body)
                    fixture.manifests[path.rsplit('/', 1)[1]] = fixture.manifests[index] = (body, media)
                else:
                    upload, query = self.upload()
                    if self.disconnect_upload():
                        return
                    body = fixture.uploads[upload] + self.read_body()
                    index, = query.get('digest', ())
                    if len(body) > MAX_BODY or digest(body) != index:
                        raise ValueError('fixture blob digest differed')
                    with lock:
                        fixture.uploads.pop(upload)
                        fixture.blobs[index] = body
                        fixture.completed.append(upload)
            except (KeyError, ValueError, TypeError):
                self.reply(400)
                return
            self.reply(201, headers=(('Docker-Content-Digest', index), ('Location', path)))

        def do_DELETE(self):
            try:
                upload, _ = self.upload()
                fixture.uploads.pop(upload, None)
            except ValueError:
                self.reply(404)
                return
            self.reply(204)

    server.RequestHandlerClass = Handler
    server.server_activate()
    listener = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
    listener.start()
    try:
        yield fixture
    finally:
        server.shutdown()
        listener.join(timeout=5)
        if listener.is_alive():
            raise RuntimeError('owned registry listener did not stop')
        server.server_close()
