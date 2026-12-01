"""Bounded authenticated stream faults against an explicitly owned fixture session."""
import concurrent.futures
import gzip
import hashlib
import hmac
import io
import json
import os
import socket
import stat
import struct
import tarfile
import threading
import time
from pathlib import Path

from .run import remaining_case_timeout

HEADER = struct.Struct('>4sBBHI16s')
CAPABILITY = 'native_verified_layer_stream_v1'


def proof(key, role, identifier, client, guest, boot):
    return hmac.new(key, b'CJLS1' + role + b'\x01\x01\x01' + identifier + client + guest + boot,
                    hashlib.sha256).hexdigest()


class Peer:
    def __init__(self, session, deadline):
        self.deadline = deadline
        session = Path(session).resolve(strict=True)
        if not session.is_relative_to('/Volumes/ExternalSSD/dev_workspace/tmp'):
            raise ValueError('stream QA requires an owned ExternalSSD session')
        descriptor = os.open(session / 'launch.key', os.O_RDONLY | os.O_NOFOLLOW)
        try:
            meta = os.fstat(descriptor)
            if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.getuid() or meta.st_mode & 0o077:
                raise ValueError('invalid private fixture key ownership')
            key = os.read(descriptor, 33)
            if len(key) != 32:
                raise ValueError('invalid private fixture key length')
        finally:
            os.close(descriptor)
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.timeout()
            self.socket.connect(str(session / 'native-launch.sock'))
            identifier, client = os.urandom(16), os.urandom(32)
            self.send(1, {'versions': [1], 'client_nonce': client.hex()}, identifier)
            challenge = self.receive(2, identifier)
            guest, boot = bytes.fromhex(challenge['guest_nonce']), bytes.fromhex(challenge['boot_id'])
            if (challenge['version'] != 1 or len(guest) != 32 or len(boot) != 16
                    or not hmac.compare_digest(challenge['proof'], proof(key, b'G', identifier, client, guest, boot))):
                raise ValueError('fixture guest proof differs')
            self.send(3, {'proof': proof(key, b'H', identifier, client, guest, boot)}, identifier)
            hello = self.receive(4, identifier)
            if hello['boot_id'] != challenge['boot_id'] or CAPABILITY not in hello['capabilities']:
                raise ValueError('stream capability or boot differs')
            self.boot = hello['boot_id']
        except BaseException:
            self.socket.close()
            raise

    def timeout(self):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError('stream fault case deadline')
        self.socket.settimeout(left)
        return left

    def exact(self, size):
        result = bytearray()
        while len(result) < size:
            self.timeout()
            chunk = self.socket.recv(size - len(result))
            if not chunk:
                raise EOFError('fixture peer closed')
            result.extend(chunk)
        return bytes(result)

    def send(self, kind, body, identifier=None):
        identifier = identifier or os.urandom(16)
        payload = json.dumps(body, separators=(',', ':')).encode()
        if len(payload) > 16_384:
            raise ValueError('fixture control frame exceeds bound')
        self.timeout()
        self.socket.sendall(HEADER.pack(b'CJLS', 1, kind, 0, len(payload), identifier) + payload)
        return identifier

    def receive(self, kind, identifier):
        magic, version, actual, flags, size, correlation = HEADER.unpack(self.exact(HEADER.size))
        if magic != b'CJLS' or version != 1 or flags or size > 16_384 or correlation != identifier:
            raise ValueError('fixture frame header/correlation differs')
        body = json.loads(self.exact(size))
        if actual != kind:
            raise ValueError('fixture unexpected response kind: ' + str(actual))
        return body

    def request(self, kind, body):
        return self.receive(kind, self.send(kind, body))

    def image(self, action):
        return self.request(21, {'boot_id': self.boot, 'budget_ms': 5000, 'operation': action})

    def query(self, image):
        return self.image({'action': 'layer_query', 'blobs': image['descriptors']})['missing']

    def upload_metadata(self, image):
        missing = self.query(image)
        for digest, data in image['metadata'].items():
            if digest not in missing:
                continue
            transfer = os.urandom(16).hex()
            begun = self.image({'action': 'layer_begin', 'transfer': transfer, 'digest': digest, 'size': len(data)})
            if begun['offset'] == len(data):
                continue
            identifier = self.send(44, {'boot_id': self.boot, 'budget_ms': 1000,
                                       'transfer': transfer, 'offset': 0, 'length': len(data)})
            if self.receive(44, identifier)['offset'] != 0:
                raise ValueError('fixture upload not staged')
            self.timeout()
            self.socket.sendall(data)
            if self.receive(44, identifier)['offset'] != len(data):
                raise ValueError('fixture upload length differs')
            self.image({'action': 'layer_commit', 'transfer': transfer})

    def begin(self, image):
        identifier = self.send(45, {'boot_id': self.boot, 'manifest': image['manifest'],
                                   'index': 0, 'budget_ms': 5000, 'profile': False})
        ready = self.receive(45, identifier)
        if ready['chain'] != image['diff']:
            raise ValueError('fixture chain differs')
        return identifier, ready

    def reject_and_close_body(self, payload):
        self.timeout()
        self.socket.sendall(payload)
        self.socket.shutdown(socket.SHUT_WR)
        self.timeout()
        try:
            if self.socket.recv(1):
                raise AssertionError('failed stream returned a control response instead of closing')
        except ConnectionResetError:
            pass

    def close(self):
        try:
            self.socket.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.socket.close()

    def __enter__(self):
        return self

    def __exit__(self, *unused):
        self.close()


def digest(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()


def fixture(label, fault=None):
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode='w', format=tarfile.USTAR_FORMAT) as tar:
        data = label.encode() + b'x' * (1024 * 1024)
        header = tarfile.TarInfo('proof')
        header.mode, header.size = 0o644, len(data)
        tar.addfile(header, io.BytesIO(data))
    raw = archive.getvalue()
    if fault == 'trailer':
        raw = raw[:-1] + b'!'
    diff = digest(b'incorrect-diff-' + label.encode()) if fault == 'diffid' else digest(raw)
    payload = gzip.compress(raw, mtime=0) if fault == 'compressed_digest' else raw
    media = 'application/vnd.oci.image.layer.v1.tar' + ('+gzip' if fault == 'compressed_digest' else '')
    config = json.dumps({'os': 'linux', 'architecture': 'arm64', 'rootfs': {'type': 'layers', 'diff_ids': [diff]}}, separators=(',', ':')).encode()
    blob = digest(payload)
    manifest = json.dumps({'schemaVersion': 2,
                           'config': {'digest': digest(config), 'size': len(config),
                                      'mediaType': 'application/vnd.oci.image.config.v1+json'},
                           'layers': [{'digest': blob, 'size': len(payload), 'mediaType': media}]}, separators=(',', ':')).encode()
    metadata = {digest(config): config, digest(manifest): manifest}
    return {'manifest': digest(manifest), 'config': digest(config), 'blob': blob, 'diff': diff,
            'payload': payload, 'metadata': metadata,
            'descriptors': [{'digest': key, 'size': len(value)} for key, value in metadata.items()]
                           + [{'digest': blob, 'size': len(payload)}]}


def exercise(session, report):
    result = report['layer_stream_faults'] = {'cases': [], 'historical_eof_resolved': False}
    for fault in ['eof', 'cancel', 'compressed_digest', 'diffid', 'trailer']:
        started = time.monotonic()
        deadline = started + min(13, remaining_case_timeout(13))
        case = {'fault': fault, 'passed': False, 'cleanup': False}
        result['cases'].append(case)
        try:
            image = fixture(fault, fault)
            with Peer(session, deadline) as peer:
                peer.upload_metadata(image)
                _, ready = peer.begin(image)
                if ready['state'] != 'ready':
                    raise AssertionError('fault fixture unexpectedly reused a snapshot')
                body = image['payload']
                if fault == 'eof':
                    body = body[:1024]
                elif fault == 'cancel':
                    body = b''
                elif fault == 'compressed_digest':
                    body = body[:4] + b'\x01' + body[5:]
                peer.reject_and_close_body(body)
            with Peer(session, deadline) as probe:
                if image['blob'] not in probe.query(image):
                    raise AssertionError('failed stream published its blob')
                state = probe.request(20, {'budget_ms': 1000})
                if any(item['config_digest'] == image['config'] for item in state['installed_images']):
                    raise AssertionError('failed stream published an image')
                identifier, ready = probe.begin(image)
                if ready['state'] != 'ready':
                    raise AssertionError('failed stream published a snapshot or retained reservation')
                if fault in ('eof', 'cancel', 'compressed_digest'):
                    probe.timeout()
                    probe.socket.sendall(image['payload'])
                    reply = probe.receive(45, identifier)
                    if reply['state'] != 'prepared' or reply['chain'] != image['diff']:
                        raise AssertionError('controlled fault recovery failed')
                    case['verified_recovery'] = True
                else:
                    # Acquisition proves release; deliberately cancel this probe.
                    probe.reject_and_close_body(b'')
                    case['reservation_probe_cancelled'] = True
            case.update(passed=True, cleanup=True, partial_blob_absent=True,
                        partial_snapshot_absent=True, partial_image_absent=True)
        except TimeoutError:
            case['timeout'] = True
            raise
        finally:
            case['elapsed_seconds'] = time.monotonic() - started
            case['timeout'] = case.get('timeout', False) or case['elapsed_seconds'] > 15
    result['duplicate'] = {'passed': False, 'cleanup': False}
    started = time.monotonic()
    try:
        duplicate(session, result)
    finally:
        result['duplicate']['elapsed_seconds'] = time.monotonic() - started


def duplicate(session, result):
    started = time.monotonic()
    deadline = started + min(13, remaining_case_timeout(13))
    image = fixture('duplicate')
    entered = threading.Event()
    with Peer(session, deadline) as owner:
        owner.upload_metadata(image)
        identifier, ready = owner.begin(image)
        if ready['state'] != 'ready':
            raise AssertionError('duplicate fixture owner reused')

        def waiter():
            with Peer(session, deadline) as peer:
                peer.query(image)
                identifier = peer.send(45, {'boot_id': peer.boot, 'manifest': image['manifest'],
                                           'index': 0, 'budget_ms': 5000, 'profile': False})
                entered.set()
                return peer.receive(45, identifier)

        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(waiter)
            if not entered.wait(owner.timeout()):
                raise TimeoutError('duplicate waiter did not enter')
            if pending.done():
                raise AssertionError('duplicate completed before owner sent payload')
            for offset in range(0, len(image['payload']), 65536):
                owner.timeout()
                owner.socket.sendall(image['payload'][offset:offset + 65536])
                time.sleep(0.002)
            complete = owner.receive(45, identifier)
            shared = pending.result(timeout=owner.timeout())
            if (complete['state'] != 'prepared' or shared['state'] != 'prepared'
                    or complete['chain'] != image['diff'] or shared['chain'] != image['diff']
                    or complete['received_bytes'] != len(image['payload']) or shared['received_bytes'] != 0):
                raise AssertionError('duplicate publication was not shared')
    result['duplicate'] = {'passed': True, 'single_payload': True,
                           'elapsed_seconds': time.monotonic() - started, 'cleanup': True}
