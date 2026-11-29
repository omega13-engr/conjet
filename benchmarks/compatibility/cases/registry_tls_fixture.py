"""A private TLS registry, exact image and distinct blob redirect origin."""
import base64
from contextlib import contextmanager
from dataclasses import dataclass
import gzip
import hashlib
import hmac
import http.server
import io
import json
import secrets
import tarfile
import threading

try:
    from compatibility.workloads import ALPINE_CONFIG
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from workloads import ALPINE_CONFIG

REPOSITORY = 'fixture/tls'
CERTIFICATE_HOSTS = ('registry.conjet.test', 'mirror.conjet.test', 'untrusted.conjet.test')
MANIFEST_TYPE = 'application/vnd.docker.distribution.manifest.v2+json'
CONFIG_TYPE = 'application/vnd.docker.container.image.v1+json'
LAYER_TYPE = 'application/vnd.docker.image.rootfs.diff.tar.gzip'


def sha(value):
    return 'sha256:' + hashlib.sha256(value).hexdigest()


@dataclass(frozen=True)
class TLSImage:
    config: bytes
    manifest: bytes
    blobs: dict
    redirected_blob: str


def fixture_image(configuration, layers):
    assert sha(configuration) == ALPINE_CONFIG
    config = json.loads(configuration)
    assert config['architecture'] == 'arm64' and config['os'] == 'linux'
    blobs = {}
    descriptors = []
    for stored, verified in zip(layers, config['rootfs']['diff_ids'], strict=True):
        if stored.startswith(b'\x1f\x8b'):
            with gzip.GzipFile(fileobj=io.BytesIO(stored)) as source:
                raw = source.read(16 * 1024 * 1024 + 1)
        else:
            raw = stored
        assert len(raw) <= 16 * 1024 * 1024 and sha(raw) == verified
        compressed = gzip.compress(raw, mtime=0)
        digest = sha(compressed)
        blobs[digest] = compressed
        descriptors.append({'digest': digest, 'size': len(compressed), 'mediaType': LAYER_TYPE})

    payload = b'owned-registry-tls-origin\n'
    folder = io.BytesIO()
    with tarfile.open(fileobj=folder, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        item = tarfile.TarInfo('proof')
        item.size = len(payload)
        item.mode = 0o444
        archive.addfile(item, io.BytesIO(payload))
    raw = folder.getvalue()
    compressed = gzip.compress(raw, mtime=0)
    digest = sha(compressed)
    blobs[digest] = compressed
    descriptors.append({'digest': digest, 'size': len(compressed), 'mediaType': LAYER_TYPE})
    config['rootfs']['diff_ids'].append(sha(raw))
    config['config'].update({'Entrypoint': [], 'Cmd': ['/bin/cat', '/proof']})
    config.setdefault('history', []).append({'created_by': 'Conjet private TLS fixture'})
    raw_config = json.dumps(config, sort_keys=True, separators=(',', ':')).encode()
    digest_config = sha(raw_config)
    blobs[digest_config] = raw_config
    manifest = json.dumps({
        'mediaType': MANIFEST_TYPE, 'schemaVersion': 2,
        'config': {'digest': digest_config, 'size': len(raw_config), 'mediaType': CONFIG_TYPE},
        'layers': descriptors,
    }, separators=(',', ':')).encode()
    return TLSImage(raw_config, manifest, blobs, digest)


@dataclass(frozen=True, repr=False)
class Witness:
    routes: dict
    origin: str
    blind: str
    username: str
    password: str
    events: list
    manifest: str
    config: str


@contextmanager
def endpoints(context, image):
    username = 'conjet-owned-tls'
    password = secrets.token_urlsafe(24)
    expected = 'Basic ' + base64.b64encode(f'{username}:{password}'.encode()).decode()
    events = []
    origins = {}
    servers = []
    workers = []
    manifest = sha(image.manifest)
    config = sha(image.config)
    prefix = '/v2/' + REPOSITORY

    class Server(http.server.ThreadingHTTPServer):
        daemon_threads = False
        allow_reuse_address = False

    def routes(role):
        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = 'HTTP/1.1'

            def setup(self):
                super().setup()
                self.connection.settimeout(3)

            def log_message(self, *_):
                pass

            def reply(self, code, body=b'', media='application/json', *, location=None, digest=None):
                self.send_response(code)
                self.send_header('Connection', 'close')
                self.send_header('Content-Type', media)
                self.send_header('Content-Length', str(len(body)))
                self.send_header('Docker-Distribution-API-Version', 'registry/2.0')
                if digest is not None:
                    self.send_header('Docker-Content-Digest', digest)
                if code == 401:
                    self.send_header('WWW-Authenticate', 'Basic realm="owned TLS registry"')
                if location is not None:
                    self.send_header('Location', location)
                self.end_headers()
                if self.command == 'GET':
                    self.wfile.write(body)

            def do_HEAD(self):
                self.do_GET()

            def do_GET(self):
                address = self.path
                if len(address) > 1024 or not address.startswith('/'):
                    self.reply(400)
                    return
                authorization = self.headers.get('Authorization', '')
                if role == 'blind':
                    events.append('unexpected_untrusted_http')
                    self.reply(403)
                    return
                if role == 'mirror':
                    if authorization:
                        events.append('mirror_received_authorization')
                        self.reply(403)
                        return
                    if address == '/download/' + image.redirected_blob:
                        events.append('mirror_without_authorization')
                        self.reply(200, image.blobs[image.redirected_blob], 'application/octet-stream',
                                   digest=image.redirected_blob)
                    else:
                        self.reply(404)
                    return
                if not hmac.compare_digest(authorization, expected):
                    events.append('origin_challenged')
                    self.reply(401)
                    return
                events.append('origin_authenticated')
                if address == '/v2/':
                    self.reply(200, b'{}')
                elif address in (prefix + '/manifests/local', prefix + '/manifests/' + manifest):
                    self.reply(200, image.manifest, MANIFEST_TYPE, digest=manifest)
                elif address == prefix + '/blobs/' + image.redirected_blob:
                    events.append('redirected_blob')
                    self.reply(307, location='https://' + origins['mirror'] + '/download/' + image.redirected_blob)
                elif address.startswith(prefix + '/blobs/'):
                    key = address.removeprefix(prefix + '/blobs/')
                    if key in image.blobs:
                        self.reply(200, image.blobs[key], 'application/octet-stream', digest=key)
                    else:
                        self.reply(404)
                else:
                    self.reply(404)

        return Handler

    try:
        for role, host in zip(('origin', 'mirror', 'blind'), CERTIFICATE_HOSTS, strict=True):
            server = Server(('127.0.0.1', 0), routes(role))
            servers.append(server)
            origins[role] = f'{host}:{server.server_port}'
            server.socket.settimeout(3)
            server.socket = context.wrap_socket(server.socket, server_side=True)
        for server in servers:
            worker = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
            worker.start()
            workers.append(worker)
        relay_routes = {target: server.server_address for target, server in zip(origins.values(), servers)}
        yield Witness(relay_routes, origins['origin'], origins['blind'], username, password,
                      events, manifest, config)
    finally:
        for server, worker in zip(servers, workers):
            server.shutdown()
            worker.join(4)
            assert not worker.is_alive()
        for server in servers:
            server.server_close()
