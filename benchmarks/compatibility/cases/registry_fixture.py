"""Bounded Distribution requests for an isolated, task-owned registry."""
import hashlib
import http.client
import json
import time
from urllib.parse import urlsplit


def request(session, port, method, path, *, payload=None, content_type=None, accept=None, bound=8192):
    with session.published_tcp(port) as stream:
        stream.settimeout(5)
        connection = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
        connection.sock = stream
        headers = {'Connection': 'close'}
        if content_type:
            headers['Content-Type'] = content_type
        if accept:
            headers['Accept'] = accept
        try:
            connection.request(method, path, body=payload, headers=headers)
            with connection.getresponse() as reply:
                body = reply.read(bound + 1)
                if len(body) > bound:
                    raise RuntimeError('owned registry response exceeds its bound')
                return reply.status, reply.headers, body
        finally:
            connection.close()


def digest(payload):
    return 'sha256:' + hashlib.sha256(payload).hexdigest()


def seed_owned_registry(test, session, port, repository, tag, config, layers):
    document = 'application/vnd.docker.distribution.manifest.v2+json'
    prefix = '/v2/' + repository
    deadline = time.monotonic() + 12
    while True:
        try:
            status, _, _ = request(session, port, 'GET', '/v2/')
            if status == 200:
                break
        except (OSError, http.client.HTTPException):
            pass
        test.assertLess(time.monotonic(), deadline, 'owned registry did not become ready')
        time.sleep(0.1)

    def blob(data, media_type):
        key = digest(data)
        collection = prefix + '/blobs/uploads/'
        status, headers, reply = request(session, port, 'POST', collection, payload=b'')
        test.assertEqual(status, 202, reply)
        upload = urlsplit(headers.get('Location', ''))
        test.assertIn(upload.scheme, ('', 'http'))
        test.assertIn(upload.netloc, ('', f'127.0.0.1:{port}'))
        test.assertTrue(upload.path.startswith(collection), upload.path)
        test.assertRegex(upload.path.removeprefix(collection), r'^[0-9a-f-]{36}$')
        query = upload.query + '&' if upload.query else ''
        status, headers, body = request(session, port, 'PUT', upload.path + '?' + query + 'digest=' + key,
                                        payload=data, content_type='application/octet-stream')
        test.assertEqual(status, 201, body)
        test.assertEqual(headers.get('Docker-Content-Digest'), key)
        return {'mediaType': media_type, 'digest': key, 'size': len(data)}

    model = {'schemaVersion': 2, 'mediaType': document,
             'config': blob(config, 'application/vnd.docker.container.image.v1+json'),
             'layers': [blob(layer, 'application/vnd.docker.image.rootfs.diff.tar.gzip') for layer in layers]}
    payload = json.dumps(model, separators=(',', ':')).encode()
    status, headers, reply = request(session, port, 'PUT', prefix + '/manifests/' + tag,
                                     payload=payload, content_type=document)
    test.assertEqual(status, 201, reply)
    manifest = digest(payload)
    test.assertEqual(headers.get('Docker-Content-Digest'), manifest)
    return manifest
