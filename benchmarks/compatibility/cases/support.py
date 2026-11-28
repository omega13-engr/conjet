"""Neutral workloads used by the live differential fixtures."""

from contextlib import contextmanager
import json
from urllib.parse import quote, urlencode


try:
    from compatibility.workloads import API, ALPINE, ALPINE_PATH, ensure_alpine
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from workloads import API, ALPINE, ALPINE_PATH, ensure_alpine


@contextmanager
def alpine(test, session):
    original, _ = session.request('GET', ALPINE_PATH + '/json')
    test.assertIn(original, (200, 404))
    try:
        ensure_alpine(session)
        yield ALPINE
    finally:
        if original == 404:
            removed, body = session.request('DELETE', ALPINE_PATH)
            test.assertIn(removed, (200, 404), body)


@contextmanager
def pinned_image(test, session, repository, digest):
    repository = 'docker.io/' + (repository if '/' in repository else 'library/' + repository)
    image = repository + '@' + digest
    path = API + '/images/' + quote(image, safe='')
    original, raw = session.request('GET', path + '/json')
    test.assertIn(original, (200, 404), raw)
    try:
        if original == 404:
            pull = type(session)(session.connection.peer(timeout=120))
            query = urlencode({'fromImage': repository, 'tag': digest, 'platform': 'linux/arm64'})
            status, raw = pull.request('POST', API + '/images/create?' + query)
            test.assertEqual(status, 200, raw)
            test.assertFalse(any('error' in json.loads(line) for line in raw.splitlines()), raw)
        status, raw = session.request('GET', path + '/json')
        test.assertEqual(status, 200, raw)
        info = json.loads(raw)
        test.assertEqual(info['Architecture'], 'arm64')
        test.assertTrue(any(item.rsplit('@', 1)[-1] == digest for item in info['RepoDigests']),
                        info['RepoDigests'])
        yield image
    finally:
        if original == 404:
            status, raw = session.request('DELETE', path)
            test.assertIn(status, (200, 404), raw)


@contextmanager
def container(test, session, name, specification):
    path = API + '/containers/' + name
    try:
        status, data = session.request('POST', API + '/containers/create?' + urlencode({'name': name}),
                                       specification)
        test.assertEqual(status, 201, data)
        yield path, json.loads(data)['Id']
    finally:
        status, data = session.request('DELETE', path + '?force=true')
        test.assertIn(status, (204, 404), data)


def demultiplex(test, data):
    streams = {1: bytearray(), 2: bytearray()}
    offset = 0
    while offset < len(data):
        header = data[offset:offset + 8]
        test.assertEqual(len(header), 8)
        stream = header[0]
        test.assertEqual(header[1:4], b'\0' * 3)
        size = int.from_bytes(header[4:], 'big')
        offset += 8
        test.assertLessEqual(offset + size, len(data))
        payload = data[offset:offset + size]
        if stream == 3:
            test.fail(f'Docker stream error: {payload[:1024]!r}')
        test.assertIn(stream, streams)
        streams[stream].extend(payload)
        offset += size
    return bytes(streams[1]), bytes(streams[2])


def exec_command(test, session, container_path, command):
    status, data = session.request('POST', container_path + '/exec', {
        'Cmd': command, 'AttachStdout': True, 'AttachStderr': True, 'Tty': False,
    })
    test.assertEqual(status, 201, data)
    path = API + '/exec/' + json.loads(data)['Id']
    status, data = session.request('POST', path + '/start', {'Detach': False, 'Tty': False})
    test.assertEqual(status, 200, data)
    stdout, stderr = demultiplex(test, data)
    status, data = session.request('GET', path + '/json')
    test.assertEqual(status, 200, data)
    inspected = json.loads(data)
    test.assertIs(inspected['Running'], False)
    test.assertIs(type(inspected['ExitCode']), int)
    return inspected['ExitCode'], stdout, stderr
