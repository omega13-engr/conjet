"""Pinned, disposable docker-container workers for Buildx comparison cases."""

from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import time
from typing import Callable
from urllib.parse import quote
import uuid

from support import API


# Each test owns a fresh worker. A second solve signals the waiting RUN
# through a shared cache mount after the overlap assertions have passed.
WAIT_FOR_RELEASE = (
    'n=0; until test -f /gate/release; do n=$((n+1)); '
    'test "$n" -lt 240 || exit 71; /bin/busybox sleep 0.05; done; '
)


def release_build(worker, context):
    release = context.parent / 'release.Dockerfile'
    release.write_text(
        'FROM scratch\nCOPY busybox /bin/busybox\nCOPY loader /lib/ld-musl-aarch64.so.1\n'
        'RUN --mount=type=cache,id=fixture-gate,target=/gate '
        '["/bin/busybox","touch","/gate/release"]\n')
    worker.build('--file', release, '--output', 'type=cacheonly', context)


BUILDKIT = 'docker.io/moby/buildkit@sha256:771795ae105f698c5a354aecb1a1be2cf1f1c17c97b348c8b19f7cded83fb97c'
DOCKER = Path(os.environ.get('CONJET_COMPAT_DOCKER', '/opt/homebrew/bin/docker'))
if 'CONJET_COMPAT_DOCKER' in os.environ:
    if DOCKER.resolve(strict=True) != DOCKER or not DOCKER.is_relative_to('/Volumes/ExternalSSD/dev_workspace/tmp'):
        raise ValueError('Docker override must be a canonical ExternalSSD scratch file')
    with DOCKER.open('rb') as source:
        if hashlib.file_digest(source, 'sha256').hexdigest() != 'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077':
            raise ValueError('Docker override differs from pinned CLI')
BUILDX = Path('/opt/homebrew/lib/docker/cli-plugins/docker-buildx')


@dataclass(frozen=True)
class BuildKit:
    build: Callable
    command: Callable
    start: Callable
    name: str
    bootstrap: str


@contextmanager
def buildkit(test, session, root, label):
    connection = session.connection
    for path, expected in (
            (DOCKER, 'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'),
            (BUILDX, '32208f721e053f3cf56741e16c585019f9281e4a1cda9bbbeaee35a32fb0d28f')):
        with path.open('rb') as source:
            test.assertEqual(hashlib.file_digest(source, 'sha256').hexdigest(), expected, path)

    config = root / 'docker-config'
    plugins = config / 'cli-plugins'
    plugins.mkdir(parents=True)
    (plugins / 'docker-buildx').symlink_to(BUILDX)
    endpoint = 'unix://' + str(connection.endpoint)
    name = f'conjet-{label}-{uuid.uuid4().hex[:12]}'
    context = 'private'
    env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config)}
    host, selected = ('--host', endpoint), ('--context', context)

    def call(selector, *arguments, timeout=25, redact=(), expected_exit=0):
        connection.connect()
        connection.close()
        # Record the operation and duration only. CLI arguments can contain secrets.
        event = {'operation': ' '.join(arguments[:2])}
        session.runtime_measurements.setdefault('builder_commands', []).append(event)
        started = time.monotonic()
        result = session.run_host(
            [DOCKER, '--config', config, *selector, *arguments],
            cwd=root, env=env, text=True, timeout=timeout,
        )
        connection.connect()
        connection.close()
        event['seconds'] = round(time.monotonic() - started, 4)
        output = result.stdout + result.stderr
        # Verify secrets against the original stream in the fixture, but
        # keep credentials out of exception text if a command fails.
        detail = output
        for value in redact:
            detail = detail.replace(value, '[redacted]')
        test.assertEqual(result.returncode, expected_exit, detail)
        return output

    call(host, 'context', 'create', context, '--docker', f'host={endpoint}')
    image_path = API + '/images/' + quote(BUILDKIT, safe='')
    original, raw = session.request('GET', image_path + '/json')
    test.assertIn(original, (200, 404), raw)
    try:
        call(selected, 'buildx', 'create', '--name', name, '--driver',
             'docker-container', '--driver-opt', f'image={BUILDKIT}', context)
        ready = call(selected, 'buildx', 'inspect', name, '--bootstrap', timeout=120)
        test.assertRegex(ready, r'(?m)^Driver:\s+docker-container$')
        test.assertRegex(ready, r'(?m)^Status:\s+running$')
        status, raw = session.request('GET', image_path + '/json')
        test.assertEqual(status, 200, raw)
        test.assertTrue(any(ref.endswith(BUILDKIT.split('@', 1)[1])
                            for ref in json.loads(raw)['RepoDigests']))

        def build_args(arguments):
            return ('build', '--builder', name, '--platform', 'linux/arm64',
                    '--network', 'none', '--progress', 'plain', *arguments)

        def build(*arguments, timeout=30, redact=(), expected_exit=0):
            return call(selected, 'buildx', *build_args(arguments), timeout=timeout, redact=redact,
                        expected_exit=expected_exit)

        def command(operation, *arguments):
            return call(selected, 'buildx', operation, '--builder', name, *arguments)

        @contextmanager
        def start(log, *arguments):
            connection.connect()
            connection.close()
            argv = [DOCKER, '--config', config, *selected, 'buildx', *build_args(arguments)]
            with log.open('w') as output, subprocess.Popen(
                    argv, cwd=root, env=env, stdout=output, stderr=output,
                    start_new_session=True) as process:
                try:
                    yield process
                finally:
                    if process.poll() is None:
                        try:
                            os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        process.wait(timeout=session.remaining_timeout(10))
                    connection.connect()
                    connection.close()

        yield BuildKit(build, command, start, name, ready)
    finally:
        worker = 'buildx_buildkit_' + name + '0'
        worker_path = API + '/containers/' + worker
        cache_path = API + '/volumes/' + worker + '_state'
        try:
            call(selected, 'buildx', 'rm', name)
            test.assertEqual(session.request('GET', worker_path + '/json')[0], 404)
            test.assertEqual(session.request('GET', cache_path)[0], 404)
        finally:
            for target in (worker_path + '?force=true', cache_path):
                status, raw = session.request('DELETE', target)
                test.assertIn(status, (204, 404), raw)
            if original == 404:
                status, raw = session.request('DELETE', image_path)
                test.assertIn(status, (200, 404), raw)
