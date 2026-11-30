"""An owned Distribution fixture for disposable Basic and Bearer credentials."""
from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
import base64
import hashlib
import hmac
import http.server
import json
import secrets
import socket
import ssl
import sys
import threading
import time
from urllib.parse import parse_qs, urlsplit


def content_digest(body):
    return 'sha256:' + hashlib.sha256(body).hexdigest()


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = False
    allow_reuse_address = False

    def handle_error(self, request, client_address):
        if not isinstance(sys.exception(), ssl.SSLError):
            super().handle_error(request, client_address)


@dataclass(frozen=True, repr=False)
class Client:
    authority: str
    username: str
    valid_password: str
    expired_password: str
    measurements: list
    forbidden: tuple[str, ...]
    manifest_digest: str
    token_authority: str | None = None
    identity_token: str | None = None


@contextmanager
def reserve_registry():
    # Hold a unique address before the disposable engine starts. The server
    # begins listening only while the fixture runs.
    with Server(('127.0.0.1', 0), None, bind_and_activate=False) as server:
        server.server_bind()
        yield server


@contextmanager
def serve(server, handler):
    server.RequestHandlerClass = handler
    try:
        worker = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
        server.server_activate()
        worker.start()
        try:
            yield
        finally:
            server.shutdown()
            worker.join(timeout=5)
            assert not worker.is_alive()
    finally:
        server.server_close()


@contextmanager
def token_registry(server, config, layers, *, advertised_port=None, manifest_gate=None,
                   tls_context=None, redirect_tokens=None, basic=False, token_listener=None,
                   identity_refresh=False):
    repository = 'fixture/token'
    assert len(config) < 65536 and 0 < len(layers) <= 4
    assert all(0 < len(layer) < 16 * 1024 * 1024 for layer in layers)
    authority = f'127.0.0.1:{advertised_port or server.server_port}'
    token_authority = f'127.0.0.1:{token_listener.server_port}' if token_listener else authority
    scheme = 'https' if tls_context is not None else 'http'
    service = authority if tls_context is not None else 'owned-conjet-fixture'
    accepted_scope = f'repository:{repository}:pull'
    username = 'private-fixture'
    good, expired = (secrets.token_urlsafe(24) for _ in range(2))
    accepted, expired_token = (secrets.token_urlsafe(32) for _ in range(2))
    identity_token = secrets.token_urlsafe(24) + '+&=%' if identity_refresh else None

    def basic_header(password):
        return 'Basic ' + base64.b64encode((username + ':' + password).encode()).decode()

    if basic and (tls_context is None or redirect_tokens is not None):
        raise ValueError('the Basic fixture requires TLS and has no token redirect')
    if token_listener is not None and (basic or tls_context is None or token_listener is server):
        raise ValueError('the separate token fixture requires distinct HTTPS Bearer endpoints')
    if identity_refresh and token_listener is None:
        raise ValueError('the identity refresh fixture requires a separate HTTPS token service')
    authorization = basic_header(good) if basic else 'Bearer ' + accepted
    challenge = ('Basic realm="owned-compat-fixture"' if basic else
                 f'Bearer realm="{scheme}://{token_authority}/token",service="{service}",scope="{accepted_scope}"')
    denied_body = (b'{"errors":[{"code":"UNAUTHORIZED","message":"fixture credentials rejected"}]}'
                   if basic else b'{"errors":[{"code":"UNAUTHORIZED","message":"fixture token rejected"}]}')
    measurements = []
    prefix = '/v2/' + repository
    entries = {}
    for payload in [config, *layers]:
        entries[content_digest(payload)] = payload
    document = 'application/vnd.docker.distribution.manifest.v2+json'
    manifest = json.dumps({'mediaType': document, 'schemaVersion': 2,
        'config': {'mediaType': 'application/vnd.docker.container.image.v1+json',
                   'size': len(config), 'digest': content_digest(config)},
        'layers': [{'mediaType': 'application/vnd.docker.image.rootfs.diff.tar.gzip',
                    'size': len(layer), 'digest': content_digest(layer)} for layer in layers],
    }, separators=(',', ':')).encode()
    manifest_hash = content_digest(manifest)

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'

        def setup(self):
            self.request.settimeout(3)
            if tls_context is not None:
                self.request = tls_context.wrap_socket(self.request, server_side=True)
            super().setup()

        def handle_one_request(self):
            try:
                if tls_context is None and self.connection.recv(1, socket.MSG_PEEK) == b'\x16':
                    # A Docker loopback registry may try TLS before its HTTP
                    # fallback. Return the fixed HTTP framing Go recognizes.
                    self.connection.sendall(b'HTTP/1.1 400 Bad Request\r\n'
                                            b'Content-Length: 0\r\nConnection: close\r\n\r\n')
                    self.close_connection = True
                    return
                super().handle_one_request()
            except (TimeoutError, BrokenPipeError, ConnectionResetError):
                self.close_connection = True

        def log_message(self, *_):
            pass

        def reply(self, status, payload=b'', content_type='application/json', fields=()):
            self.send_response(status)
            self.send_header('Connection', 'close')
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(payload)))
            self.send_header('Docker-Distribution-API-Version', 'registry/2.0')
            for key, value in fields:
                self.send_header(key, value)
            self.end_headers()
            if self.command != 'HEAD':
                self.wfile.write(payload)

        def do_HEAD(self):
            self.route()

        def do_GET(self):
            self.route()

        def do_POST(self):
            if basic or (token_listener is not None and self.server is not token_listener):
                self.reply(405)
                return
            if self.path == '/redirected-token':
                measurements.append('token_redirect_followed')
                self.reply(409)
                return
            if self.path != '/token' or self.headers.get_content_type() != 'application/x-www-form-urlencoded':
                self.reply(405)
                return
            length = self.headers.get('Content-Length', '')
            if not length.isascii() or not 1 <= len(length) <= 4 or not length.isdecimal() or not 1 <= int(length) <= 4096:
                self.reply(400)
                return
            try:
                fields = parse_qs(self.rfile.read(int(length)).decode('ascii'), max_num_fields=12)
                if identity_refresh and fields.get('grant_type') == ['refresh_token']:
                    self.refresh_identity(fields)
                    return
                (name,) = fields.get('username', ())
                (password,) = fields.get('password', ())
            except (ValueError, UnicodeError):
                self.reply(400)
                return
            if fields.get('grant_type') != ['password']:
                self.reply(400)
                return
            auth = 'Basic ' + base64.b64encode((name + ':' + password).encode()).decode()
            self.issue_token(fields, auth)

        def refresh_identity(self, fields):
            token = fields.get('refresh_token', [])
            if (fields.get('service') != [service] or fields.get('scope', []) not in ([], [accepted_scope])
                    or not fields.get('client_id') or any(key in fields for key in ('username', 'password'))):
                self.reply(400)
                return
            if len(token) != 1 or not hmac.compare_digest(token[0].encode(), identity_token.encode()):
                measurements.append('identity_refresh_denied')
                self.reply(401, b'{"errors":[{"code":"UNAUTHORIZED","message":"invalid fixture identity"}]}')
                return
            measurements.append('identity_refreshed_for_pull' if fields.get('scope') else 'identity_refreshed_for_login')
            self.reply_token(accepted, 300)

        def issue_token(self, fields, auth):
            if fields.get('service') != [service] or any(
                    scope != accepted_scope for scope in fields.get('scope', ())):
                self.reply(400)
                return

            if hmac.compare_digest(auth, basic_header(good)):
                if identity_refresh and (fields.get('offline_token') != ['true'] or fields.get('scope')):
                    self.reply(401)
                    return
                if redirect_tokens is not None and redirect_tokens.is_set():
                    measurements.append('token_redirect_offered')
                    self.reply(307, fields=(('Location', f'{scheme}://{token_authority}/redirected-token'),))
                    return
                token, lifetime = accepted, 300
                measurements.append('issued_live')
                if token_listener is not None:
                    measurements.append('separate_authority_issued_token')
            elif hmac.compare_digest(auth, basic_header(expired)):
                token, lifetime = expired_token, 1
                measurements.append('issued_expired')
            else:
                measurements.append('denied_basic')
                self.reply(401, b'{"errors":[{"code":"UNAUTHORIZED","message":"invalid fixture identity"}]}')
                return
            self.reply_token(token, lifetime, identity_token if token == accepted else None)

        def reply_token(self, token, lifetime, refresh=None):
            issued = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(
                time.time() if token == accepted else time.time() - 600))
            document = {'token': token, 'access_token': token, 'expires_in': lifetime, 'issued_at': issued}
            if refresh is not None:
                document['refresh_token'] = refresh
            self.reply(200, json.dumps(document).encode())

        def route(self):
            parsed = urlsplit(self.path)
            if len(self.path) > 2048 or parsed.netloc or parsed.scheme or parsed.fragment:
                self.reply(400)
                return
            auth = self.headers.get('Authorization', '')
            token_route = not basic and (token_listener is None or self.server is token_listener)
            if token_route and parsed.path == '/redirected-token':
                measurements.append('token_redirect_followed')
                self.reply(409)
                return
            if token_route and parsed.path == '/token':
                self.issue_token(parse_qs(parsed.query, max_num_fields=12), auth)
                return
            if token_listener is not None:
                if self.server is token_listener:
                    self.reply(404)
                    return
                if auth.startswith('Basic '):
                    measurements.append('registry_received_password')
            if parsed.path != '/v2/' and not parsed.path.startswith(prefix + '/'):
                self.reply(404)
                return
            if not hmac.compare_digest(auth, authorization):
                if hmac.compare_digest(auth, 'Bearer ' + expired_token):
                    measurements.append('denied_expired')
                if basic:
                    measurements.append('basic_challenged')
                    if auth:
                        measurements.append('denied_basic')
                self.reply(401, denied_body, fields=(('WWW-Authenticate', challenge),))
                return
            measurements.append('accepted_live')
            if parsed.path == '/v2/':
                self.reply(200, b'{}')
            elif parsed.path in (prefix + '/manifests/local', prefix + '/manifests/' + manifest_hash):
                if manifest_gate is not None and self.command == 'GET':
                    manifest_gate()
                self.reply(200, manifest, document, (('Docker-Content-Digest', manifest_hash),))
            elif parsed.path.startswith(prefix + '/blobs/'):
                key = parsed.path.removeprefix(prefix + '/blobs/')
                if key in entries:
                    self.reply(200, entries[key], 'application/octet-stream', (('Docker-Content-Digest', key),))
                else:
                    self.reply(404)
            else:
                self.reply(404)

    with ExitStack() as listeners:
        listeners.enter_context(serve(server, Handler))
        if token_listener is not None:
            listeners.enter_context(serve(token_listener, Handler))
        yield Client(authority, username, good, expired, measurements,
                     (good, expired, accepted, expired_token) + ((identity_token,) if identity_refresh else ()),
                     manifest_hash, token_authority if token_listener is not None else None, identity_token)
