"""Buildx conformance fixtures and pending contracts."""
import base64
from contextlib import ExitStack
import gzip
import hashlib
import http.client
import io
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import time
import unittest
from urllib.parse import quote, urlencode
import uuid

from builders import BUILDKIT, BUILDX, DOCKER, WAIT_FOR_RELEASE, buildkit, release_build
from guest_probe import compile_probe
import image_archives
from support import API, alpine, container, demultiplex, exec_command, pinned_image


def scratch_shell(test, session, base, context):
    """Materialize the pinned image's shell and loader for a network-free build."""
    (_, _, [layer]), = image_archives.records(test, image_archives.saved(test, session, base))
    with tarfile.open(fileobj=io.BytesIO(layer), mode='r:*') as image:
        members = {item.name.removeprefix('./'): item for item in image}
        busybox = members['bin/busybox']
        loader = members['lib/ld-musl-aarch64.so.1']
        test.assertTrue(busybox.isfile())
        if loader.issym():
            test.assertIn(loader.linkname, ('libc.musl-aarch64.so.1', '/lib/libc.musl-aarch64.so.1'))
            loader = members['lib/libc.musl-aarch64.so.1']
        test.assertTrue(loader.isfile())
        for entry, name in ((busybox, 'busybox'), (loader, 'loader')):
            test.assertIn(entry.size, range(1, 2 * 1024 * 1024))
            payload = image.extractfile(entry).read()
            test.assertTrue(payload.startswith(b'\x7fELF'))
            target = context / name
            target.write_bytes(payload)
            target.chmod(0o755)


class CompatibilityTests(unittest.TestCase):
    def test_dockerfile(self):
        'DC-060: Compare separately solved recipes against the frontend bundled in the pinned BuildKit worker.'
        session = self.compatibility
        prefix = 'conjet-dockerfile-' + uuid.uuid4().hex[:12]
        tag = prefix + ':result'
        shell = (
            'FROM scratch\n'
            'COPY busybox /bin/busybox\n'
            'COPY loader /lib/ld-musl-aarch64.so.1\n'
            'SHELL ["/bin/busybox", "sh", "-c"]\n'
        )
        expected = {}
        with (TemporaryDirectory(dir=session.connection.root) as temporary, alpine(self, session) as base,
              pinned_image(self, session, 'alpine/git', 'sha256:03f286375fb0275390265d6204d5c3aacc5a07851da77746e9ada894fb656c1e') as git_image):
            root = Path(temporary)
            source = root / 'context'
            source.mkdir()
            scratch_shell(self, session, base, source)
            (source / 'payload').write_bytes(b'fixture-payload\n')
            (source / 'ignored').write_bytes(b'fixture-never-copied\n')
            (source / 'ignore-case.Dockerfile.dockerignore').write_text(
                '*\n!payload\n!ignored\nignored\n')
            with tarfile.open(source / 'fixture.tar', mode='w', format=tarfile.USTAR_FORMAT) as archive:
                member = tarfile.TarInfo('expanded')
                member.size = len(b'fixture-archive\n')
                archive.addfile(member, io.BytesIO(b'fixture-archive\n'))

            with buildkit(self, session, root, 'dockerfile') as kit:
                def export(label, dockerfile, files, *options):
                    recipe = source / (label + '.Dockerfile')
                    recipe.write_text(dockerfile)
                    output = root / label
                    kit.build('--file', recipe, '--output', f'type=local,dest={output}',
                              *options, source)
                    verify(label, files)

                def verify(label, files):
                    output = root / label
                    paths = {item.relative_to(output).as_posix()
                             for item in output.rglob('*') if item.is_file()}
                    self.assertEqual(paths, set(files))
                    hashes = {}
                    for name, data in files.items():
                        actual = (output / name).read_bytes()
                        self.assertEqual(actual, data)
                        hashes[name] = hashlib.sha256(actual).hexdigest()
                    expected[label] = hashes

                def bake_exports(recipes):
                    # Keep distinct Dockerfiles (including per-file ignore rules),
                    # solves and output directories while sharing one Buildx client.
                    targets = {}
                    for label, dockerfile, _, args in recipes:
                        recipe = source / (label + '.Dockerfile')
                        recipe.write_text(dockerfile)
                        output = root / label
                        output.mkdir()
                        targets[label] = {
                            'context': str(source), 'dockerfile': recipe.name,
                            'platforms': ['linux/arm64'], 'network': 'none', 'args': args,
                            'output': [f'type=local,dest={output}'],
                        }
                    plan = root / 'docker-bake.json'
                    plan.write_text(json.dumps({'target': targets}))
                    kit.command('bake', '--progress', 'plain', '--file', str(plan), *targets)
                    for label, _, files, _ in recipes:
                        with self.subTest(recipe=label):
                            verify(label, files)

                local_recipes = (
                    ('from-arg-env',
                     'ARG STAGE=linux/arm64\nFROM --platform=${STAGE} scratch AS compile\n'
                     + shell.split('\n', 1)[1] +
                     'ARG PREFIX=default\nENV FIXTURE=${PREFIX}-env\n'
                     'RUN printf "%s\\n" "$FIXTURE" >/app.txt\n'
                     'FROM scratch\nCOPY --from=compile /app.txt /app.txt\n',
                     {'app.txt': b'passing-env\n'}, {'PREFIX': 'passing'}),
                    ('copy-chown-chmod-link',
                     shell.replace('FROM scratch\n', 'FROM scratch AS verify\n', 1) +
                     'COPY --link --chown=1234:2345 --chmod=0640 payload /payload\n'
                     'RUN /bin/busybox stat -c "%u:%g:%a" /payload >/proof\n'
                     'FROM scratch\nCOPY --from=verify /proof /proof\n',
                     {'proof': b'1234:2345:640\n'}, {}),
                    ('add-archive',
                     shell.replace('FROM scratch\n', 'FROM scratch AS verify\n', 1) +
                     'ADD --link --chown=1001:1002 --chmod=0644 fixture.tar /content/\n'
                     'RUN /bin/busybox stat -c "%u:%g:%a" /content/expanded >/proof\n'
                     'FROM scratch\nCOPY --from=verify /content/expanded /content/expanded\n'
                     'COPY --from=verify /proof /proof\n',
                     {'content/expanded': b'fixture-archive\n', 'proof': b'1001:1002:644\n'}, {}),
                    ('unpacked-disabled',
                     'FROM scratch\nADD --unpack=false fixture.tar /fixture.tar\n',
                     {'fixture.tar': (source / 'fixture.tar').read_bytes()}, {}),
                    ('ignore-case',
                     'FROM scratch\nCOPY . /\n',
                     {'payload': b'fixture-payload\n'}, {}),
                    ('heredoc-workdir-user-run',
                     shell.replace('FROM scratch\n', 'FROM scratch AS build\n', 1) +
                     'WORKDIR /workspace\nCOPY <<EOF /hello\n' 'hello-heredoc\nEOF\n'
                     'RUN /bin/busybox chmod 777 /workspace\n'
                     'USER 1234:2345\n'
                     'RUN --network=none ["/bin/busybox", "sh", "-c", "/bin/busybox id -u > identity; /bin/busybox id -g >> identity; pwd >> identity; /bin/busybox cat /hello >> identity"]\n'
                     'FROM scratch\nCOPY --from=build /workspace/identity /proof\n',
                     {'proof': b'1234\n2345\n/workspace\nhello-heredoc\n'}, {}),
                    ('run-bind-cache-tmpfs',
                     shell.replace('FROM scratch\n', 'FROM scratch AS build\n', 1) +
                     'RUN --mount=type=bind,source=payload,target=/input '
                     '--mount=type=cache,id=dockerfile-meta,target=/fixture-cache,sharing=locked '
                     '--mount=type=tmpfs,target=/volatile,size=65536 '
                     'if (printf overwrite >/input) 2>/dev/null; then exit 73; fi; '
                     '/bin/busybox cat /input >/fixture-cache/result; '
                     '/bin/busybox cat /fixture-cache/result >/volatile/result; '
                     '/bin/busybox cat /volatile/result >/out\n'
                     'RUN --mount=type=cache,id=dockerfile-meta,target=/fixture-cache,sharing=locked '
                     'test ! -e /volatile/result; exec /bin/busybox cmp /out /fixture-cache/result\n'
                     'FROM scratch\nCOPY --from=build /out /out\n',
                     {'out': b'fixture-payload\n'}, {}),
                )

                def owned_address(path):
                    status, raw = session.request('POST', path + '/start')
                    self.assertEqual(status, 204, raw)
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    address = ipaddress.IPv4Address(json.loads(raw)['NetworkSettings']['Networks']['bridge']['IPAddress'])
                    self.assertTrue(address.is_private)
                    return address

                compressed = gzip.compress((source / 'fixture.tar').read_bytes(), mtime=0)
                encoded = base64.b64encode(compressed).decode()
                source_digest = 'sha256:' + hashlib.sha256(compressed).hexdigest()
                http_script = r'''
set -eu
printf %s "$1" | /bin/busybox base64 -d >/tmp/context.tar.gz
cat >/tmp/response <<'RESPONSE'
#!/bin/sh
set -eu
cr=$(printf '\r')
IFS= read -r request
case "$request" in
    "GET /data.tar.gz HTTP/1."[01]"$cr") send=yes;;
    "HEAD /data.tar.gz HTTP/1."[01]"$cr") send=no;;
    *) exit 1;;
esac
count=0
while IFS= read -r header && [ "$header" != "$cr" ]; do
    count=$((count+1))
    test "$count" -le 32
done
printf 'HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: %s\r\nConnection: close\r\n\r\n' "$(wc -c </tmp/context.tar.gz)"
if [ "$send" = yes ]; then cat /tmp/context.tar.gz; fi
RESPONSE
chmod 755 /tmp/response
exec /bin/busybox nc -ll -p 18080 -e /tmp/response
'''
                server = {'Image': base, 'Cmd': ['/bin/sh', '-ec', http_script, 'source', encoded],
                          'HostConfig': {'NetworkMode': 'bridge'}}
                with container(self, session, prefix + '-http', server) as (path, _):
                    address = owned_address(path)
                    url = f'http://{address}:18080/data.tar.gz'
                    export('run-network-modes',
                           shell.replace('FROM scratch\n', 'FROM scratch AS build\n', 1) +
                           f'RUN --network=default /bin/busybox wget -Y off -q -T 2 -O /allowed {url}\n'
                           'RUN --network=none '
                           f'if /bin/busybox wget -Y off -q -T 2 -O /denied {url}; then exit 73; fi; '
                           'test ! -s /denied\n'
                           'FROM scratch\nCOPY --from=build /allowed /data.tar.gz\n',
                           {'data.tar.gz': compressed}, '--network', 'default')
                    export('run-host-with-entitlement',
                           shell.replace('FROM scratch\n', 'FROM scratch AS build\n', 1) +
                           f'RUN --network=host /bin/busybox wget -Y off -q -T 2 -O /data.tar.gz {url}\n'
                           'FROM scratch\nCOPY --from=build /data.tar.gz /data.tar.gz\n',
                           {'data.tar.gz': compressed}, '--allow', 'network.host')
                    bake_exports(local_recipes + (
                        ('verified-remote-unpack',
                         f'FROM scratch\nADD --checksum={source_digest} --unpack=true {url} /verified/\n',
                         {'verified/expanded': b'fixture-archive\n'}, {}),
                        ('verified-remote-bytes',
                         f'FROM scratch\nADD --checksum={source_digest} {url} /data.tar.gz\n',
                         {'data.tar.gz': compressed}, {}),
                    ))
                    recipe = source / 'bad-checksum.Dockerfile'
                    recipe.write_text(f'FROM scratch\nADD --checksum=sha256:{"1" * 64} {url} /proof\n')
                    reject = root / 'bad-checksum'
                    result = kit.build('--file', recipe, '--output', f'type=local,dest={reject}',
                                       source, expected_exit=1)
                    self.assertRegex(result.lower(), r'(checksum|digest).*(mismatch|expected|match)')
                    self.assertFalse(reject.exists())
                    expected['changed-checksum'] = {'rejected': 'digest mismatch'}

                git_script = r'''
set -eu
git init -q -b fixture /tmp/source
cd /tmp/source
printf 'neutral repository\n' >marker
git add marker
git -c user.name=Fixture -c user.email=fixture@example.test commit -qm fixture
git clone -q --bare /tmp/source /tmp/fixture.git
cat >/tmp/upload <<'UPLOAD'
#!/bin/sh
set -eu
length=$(dd bs=1 count=4 2>/dev/null)
case "$length" in
    [0-9a-f][0-9a-f][0-9a-f][0-9a-f]) ;;
    *) exit 1;;
esac
count=$((0x$length - 4))
request='git-upload-pack /fixture.git'
test "$count" -ge "${#request}"
test "$count" -le 512
test "$(dd bs=1 count="${#request}" 2>/dev/null)" = "$request"
dd bs=1 count="$((count - ${#request}))" of=/dev/null 2>/dev/null
exec git upload-pack --strict /tmp/fixture.git
UPLOAD
chmod 755 /tmp/upload
exec /bin/busybox nc -ll -p 9418 -e /tmp/upload
'''
                with container(self, session, prefix + '-git', {
                        'Image': git_image, 'Entrypoint': ['/bin/sh', '-ec'], 'Cmd': [git_script],
                        'HostConfig': {'NetworkMode': 'bridge', 'Tmpfs': {'/git': 'size=1048576'}},
                }) as (path, _):
                    address = owned_address(path)
                    deadline = time.monotonic() + session.remaining_timeout(8)
                    while True:
                        code, out, err = exec_command(self, session, path, ['git', '-C', '/tmp/fixture.git',
                                                                              'rev-parse', 'fixture'])
                        if code == 0:
                            break
                        self.assertLess(time.monotonic(), deadline, out + err)
                        time.sleep(session.remaining_timeout(0.1))
                    commit = out.decode().strip()
                    self.assertRegex(commit, r'^[0-9a-f]{40}$')
                    url = f'git://{address}:9418/fixture.git#fixture'
                    proof = shell.replace('FROM scratch\n', 'FROM scratch AS proof\n', 1)
                    bake_exports((
                        ('git-kept',
                         proof + f'ADD --keep-git-dir=true --checksum={commit} {url} /src/\n'
                         'RUN test -s /src/.git/HEAD\n'
                         'FROM scratch\nCOPY --from=proof /src/marker /proof\n',
                         {'proof': b'neutral repository\n'}, {}),
                        ('git-excluded',
                         proof + f'ADD --keep-git-dir=false {url} /src/\n'
                         'RUN test ! -e /src/.git\n'
                         'FROM scratch\nCOPY --from=proof /src/marker /proof\n',
                         {'proof': b'neutral repository\n'}, {}),
                    ))

                blocked = (
                    ('unknown-mount', 'RUN --mount=type=never-normalized true', 'unsupported mount type'),
                    ('unknown-network', 'RUN --network=missing true', 'invalid network mode'),
                    ('host-network-without-entitlement', 'RUN --network=host true', 'network.host'),
                    ('missing-secret', 'RUN --mount=type=secret,id=absent,required=true true', 'secret absent'),
                    ('missing-agent', 'RUN --mount=type=ssh,id=absent,required=true true', 'ssh'),
                    ('copy-parents-labs', 'COPY --parents payload /content/', 'unknown flag: --parents'),
                    ('copy-exclude-labs', 'COPY --exclude=ignored . /content/', 'unknown flag: --exclude'),
                    ('add-exclude-labs', 'ADD --exclude=ignored . /content/', 'unknown flag: --exclude'),
                    ('rootful-insecure-run', 'RUN --security=insecure true', 'unknown flag: --security'),
                    ('missing-device', 'RUN --device=fixture.local/device=absent,required=true true',
                     'device'),
                )
                # Each rejection must produce its own diagnostic and no artifact.
                # Bound concurrent solves and reap every CLI before the worker exits.
                for offset in range(0, len(blocked), 3):
                    with ExitStack() as processes:
                        pending = []
                        for label, line, diagnostic in blocked[offset:offset + 3]:
                            path = source / (label + '.Dockerfile')
                            path.write_text(shell + line + '\n')
                            output = root / (label + '-no-artifact')
                            log = root / (label + '.log')
                            process = processes.enter_context(kit.start(
                                log, '--file', path, '--output', f'type=local,dest={output}', source))
                            pending.append((label, diagnostic, output, log, process))
                        for label, diagnostic, output, log, process in pending:
                            with self.subTest(recipe=label):
                                self.assertEqual(process.wait(timeout=session.remaining_timeout(15)), 1)
                                self.assertIn(diagnostic, log.read_text().lower())
                                self.assertFalse(output.exists())
                                expected[label] = {'rejected': diagnostic}

                metadata = source / 'metadata.Dockerfile'
                metadata.write_text(shell.replace('FROM scratch\n', 'FROM scratch AS base\n', 1) +
                    'MAINTAINER Neutral Fixture\n'
                    'ONBUILD COPY payload /trigger\n'
                    'FROM base AS runtime\n'
                    'ENV FIXTURE=metadata\nLABEL org.example.test=metadata\n'
                    'USER 1001:1002\nWORKDIR /\n'
                    'VOLUME ["/data"]\nEXPOSE 8080/tcp 9090/udp\nSTOPSIGNAL SIGUSR2\n'
                    'HEALTHCHECK --interval=3s --timeout=4s --start-period=6s '
                    '--start-interval=1s --retries=5 CMD ["/bin/busybox", "true"]\n'
                    'ENTRYPOINT ["/bin/busybox", "echo"]\nCMD ["metadata-default"]\n')
                try:
                    kit.build('--file', metadata, '--target', 'runtime', '--load', '--tag', tag, source)
                    _, image_config, _ = image_archives.records(
                        self, image_archives.saved(self, session, tag))[0]
                    image = json.loads(image_config)
                    self.assertEqual(image.get('author'), 'Neutral Fixture')
                    config = image['config']
                    options = {
                        'Env': 'FIXTURE=metadata', 'Labels': {'org.example.test': 'metadata'},
                        'User': '1001:1002', 'WorkingDir': '/',
                        'Volumes': {'/data': {}}, 'ExposedPorts': {'8080/tcp': {}, '9090/udp': {}},
                        'StopSignal': 'SIGUSR2', 'Shell': ['/bin/busybox', 'sh', '-c'],
                        'Healthcheck': {'Test': ['CMD', '/bin/busybox', 'true'],
                                        'Interval': 3_000_000_000, 'Timeout': 4_000_000_000,
                                        'StartPeriod': 6_000_000_000, 'StartInterval': 1_000_000_000,
                                        'Retries': 5},
                        'Entrypoint': ['/bin/busybox', 'echo'], 'Cmd': ['metadata-default'],
                    }
                    self.assertIn(options.pop('Env'), config['Env'])
                    self.assertEqual({key: config[key] for key in options}, options)
                    export('onbuild-trigger', metadata.read_text() +
                           'FROM scratch\nCOPY --from=runtime /trigger /trigger\n',
                           {'trigger': b'fixture-payload\n'})
                finally:
                    image_archives.clean(self, session, tag)
        session.record({'output_sha256': expected, 'docker_image_config_checked': True,
                        'worker_manifest': BUILDKIT.rsplit('@', 1)[1]})

    def test_cache_invalidation(self):
        'DC-061: Unchanged, source-only and dependency changes reuse only valid cache; outputs have expected checksums.'
        session = self.compatibility
        observed = {}
        with TemporaryDirectory(dir=session.connection.root) as scratch:
            root = Path(scratch)
            source = root / 'context'
            source.mkdir()
            (source / 'Dockerfile').write_text('FROM scratch\nCOPY deps.lock /app/deps.lock\n'
                                              'COPY source.txt /app/source.txt\n')
            with buildkit(self, session, root, 'cache') as kit:
                for stage, dependency, contents, expected_cache in (
                        ('cold', b'library=v1\n', b'source=v1\n', []),
                        ('unchanged', b'library=v1\n', b'source=v1\n', ['deps.lock', 'source.txt']),
                        ('source-edit', b'library=v1\n', b'source=v2\n', ['deps.lock']),
                        ('dependency-edit', b'library=v2\n', b'source=v2\n', [])):
                    (source / 'deps.lock').write_bytes(dependency)
                    (source / 'source.txt').write_bytes(contents)
                    output = root / stage
                    progress = kit.build('--output', f'type=local,dest={output}', source)
                    copies = dict(re.findall(r'(?m)^#(\d+) \[\d+/\d+\] COPY (deps\.lock|source\.txt) ', progress))
                    self.assertEqual(sorted(copies.values()), ['deps.lock', 'source.txt'], progress)
                    hits = sorted(copies[key] for key in set(re.findall(r'(?m)^#(\d+) CACHED\s*$', progress))
                                  if key in copies)
                    self.assertEqual(hits, expected_cache, progress)
                    paths = sorted(p.relative_to(output).as_posix() for p in output.rglob('*') if p.is_file())
                    self.assertEqual(paths, ['app/deps.lock', 'app/source.txt'])
                    checksums = {}
                    for file, expected in (('app/deps.lock', dependency), ('app/source.txt', contents)):
                        actual = hashlib.sha256((output / file).read_bytes()).hexdigest()
                        self.assertEqual(actual, hashlib.sha256(expected).hexdigest())
                        checksums[file] = actual
                    observed[stage] = {'cached': hits, 'sha256': checksums}
        session.record({'driver': 'docker-container', 'buildkit_manifest': BUILDKIT.split('@', 1)[1],
                        'stages': observed})

    def test_secret_ssh(self):
        'DC-062: Secret and SSH sessions work; secret material is absent from final image, history and exported cache.'
        session = self.compatibility
        checksum = 'f9339d060b4d59540d1a0e48ede53d2fc1b9b41567f0b31a32dafa7c3f6512c5'
        probe = base64.b64decode(compile_probe(self, session.connection, 'dc062-agent.S', checksum))
        secret = secrets.token_hex(32).encode()
        proof = b'neutral-secret-ssh\n'
        tagged = 'conjet-secret-ssh-' + uuid.uuid4().hex[:12] + ':result'

        def audit(payload, surface, sensitive):
            for value in sensitive:
                self.assertFalse(value in payload, f'credential bytes appeared in {surface}')
            if payload.startswith(b'\x1f\x8b'):
                with gzip.GzipFile(fileobj=io.BytesIO(payload)) as compressed:
                    data = compressed.read(24 * 1024 * 1024 + 1)
                self.assertLessEqual(len(data), 24 * 1024 * 1024)
                for value in sensitive:
                    self.assertFalse(value in data, f'credential bytes appeared in compressed {surface}')
                return data
            return payload

        with TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as base:
            root = Path(scratch)
            context = root / 'context'
            context.mkdir()
            scratch_shell(self, session, base, context)
            (context / 'agent-probe').write_bytes(probe)
            (context / 'agent-probe').chmod(0o755)

            token = root / 'token'
            token.write_bytes(secret)
            token.chmod(0o600)
            key = root / 'key'
            socket_path = root / 'agent.sock'
            environment = {'HOME': str(root), 'PATH': '/usr/bin:/bin',
                           'SSH_AUTH_SOCK': str(socket_path)}
            subprocess.run(['/usr/bin/ssh-keygen', '-q', '-t', 'ed25519', '-N', '',
                            '-C', 'neutral-buildkit-fixture', '-f', key],
                           env=environment, cwd=root, check=True, timeout=session.remaining_timeout(10),
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            public = base64.b64decode(key.with_suffix('.pub').read_bytes().split()[1], validate=True)
            secret_digest = hashlib.sha256(secret).hexdigest()
            public_digest = hashlib.sha256(public).hexdigest()
            private_lines = [line for line in key.read_bytes().splitlines() if not line.startswith(b'-----')]
            self.assertTrue(private_lines)
            sensitive = [secret, *private_lines, base64.b64decode(b''.join(private_lines), validate=True)]
            redact = [value.decode() for value in (secret, *private_lines)]

            check = (
                'set -eu; '
                'secret=$(/bin/busybox sha256sum /run/secrets/fixture-token); '
                f'test "$(printf "%s" "$secret" | /bin/busybox cut -d " " -f 1)" = {secret_digest}; '
                '/agent-probe "$SSH_AUTH_SOCK" > /public-agent-key; '
                'key=$(/bin/busybox sha256sum /public-agent-key); '
                f'test "$(printf "%s" "$key" | /bin/busybox cut -d " " -f 1)" = {public_digest}; '
                '/bin/busybox rm /public-agent-key; '
                'printf "neutral-secret-ssh\\n" >/proof'
            )
            (context / 'Dockerfile').write_text(
                'FROM scratch AS verify\n'
                'COPY busybox /bin/busybox\n'
                'COPY loader /lib/ld-musl-aarch64.so.1\n'
                'COPY agent-probe /agent-probe\n'
                'RUN --mount=type=secret,id=fixture-token,required=true '
                '--mount=type=ssh,id=fixture-agent,required=true '
                + json.dumps(['/bin/busybox', 'sh', '-c', check]) + '\n'
                'FROM scratch\nCOPY --from=verify /proof /proof\n'
            )
            agent = subprocess.Popen(['/usr/bin/ssh-agent', '-D', '-a', socket_path],
                                     env=environment, cwd=root,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + session.remaining_timeout(5)
                while not socket_path.is_socket():
                    self.assertIsNone(agent.poll(), 'the fixture SSH agent exited')
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(session.remaining_timeout(0.025))
                subprocess.run(['/usr/bin/ssh-add', key], env=environment, cwd=root, check=True,
                               timeout=session.remaining_timeout(10), stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL)
                cache = root / 'cache'
                try:
                    with buildkit(self, session, root, 'secret-ssh') as kit:
                        progress = kit.build('--no-cache', '--load', '--tag', tagged,
                                         '--secret', f'id=fixture-token,src={token}',
                                         '--ssh', f'fixture-agent={socket_path}',
                                         '--cache-to', f'type=local,dest={cache},mode=max,compression=gzip',
                                         context, timeout=120, redact=redact)
                        audit(progress.encode(), 'BuildKit progress', sensitive)
                        archive = image_archives.saved(self, session, tagged)
                        audit(archive, 'image archive', sensitive)
                        (_, config, [output]), = image_archives.records(self, archive)
                        audit(config, 'image config', sensitive)
                        data = audit(output, 'image layer', sensitive)
                        with tarfile.open(fileobj=io.BytesIO(data), mode='r:') as image:
                            member, = (entry for entry in image if entry.isfile())
                            self.assertEqual(member.name.removeprefix('./'), 'proof')
                            self.assertEqual(image.extractfile(member).read(), proof)
                        status, history = session.request('GET', image_archives.image_path(tagged) + '/history')
                        self.assertEqual(status, 200, history)
                        self.assertTrue(json.loads(history))
                        audit(history, 'image history', sensitive)

                        index = json.loads((cache / 'index.json').read_bytes())
                        self.assertTrue(index['manifests'])
                        blobs = list((cache / 'blobs' / 'sha256').iterdir())
                        self.assertGreaterEqual(len(blobs), 3)
                        self.assertLessEqual(sum(blob.stat().st_size for blob in blobs), 48 * 1024 * 1024)
                        for blob in blobs:
                            self.assertTrue(blob.is_file() and not blob.is_symlink())
                            payload = blob.read_bytes()
                            self.assertEqual(hashlib.sha256(payload).hexdigest(), blob.name)
                            audit(payload, 'exported cache blob', sensitive)
                        audit((cache / 'index.json').read_bytes(), 'exported cache index', sensitive)
                finally:
                    image_archives.clean(self, session, tagged)
            finally:
                if agent.poll() is None:
                    agent.terminate()
                    try:
                        agent.wait(timeout=session.remaining_timeout(5))
                    except subprocess.TimeoutExpired:
                        agent.kill()
                        agent.wait(timeout=session.remaining_timeout(5))
                self.assertIsNotNone(agent.returncode)
        session.record({'secret_mount_verified': True, 'ssh_agent_identity_verified': True,
                        'proof_sha256': hashlib.sha256(proof).hexdigest(),
                        'image_history_and_cache_leak_checks': True})

    def test_drivers(self):
        'DC-063: Qualify default docker and docker-container drivers separately with explicit capability reporting.'
        session = self.compatibility
        prefix = 'conjet-driver-' + uuid.uuid4().hex[:12]
        marker = b'conjet-driver-build\n'
        normalized = {}

        with TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as base:
            root = Path(scratch)
            source = root / 'context'
            source.mkdir()
            scratch_shell(self, session, base, source)
            (source / 'marker').write_bytes(marker)
            (source / 'Dockerfile').write_text(
                'FROM scratch\nCOPY busybox /bin/busybox\n'
                'COPY loader /lib/ld-musl-aarch64.so.1\n'
                'COPY marker /proof\nENTRYPOINT ["/bin/busybox","cat","/proof"]\n'
            )
            cli_root = root / 'default'
            cli_root.mkdir()
            environment = {'HOME': str(cli_root), 'PATH': '/usr/bin:/bin',
                           'DOCKER_CONFIG': str(cli_root / 'config')}
            plugins = cli_root / 'config' / 'cli-plugins'
            plugins.mkdir(parents=True)
            for executable, digest in (
                    (DOCKER, 'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'),
                    (BUILDX, '32208f721e053f3cf56741e16c585019f9281e4a1cda9bbbeaee35a32fb0d28f')):
                with executable.open('rb') as binary:
                    self.assertEqual(hashlib.file_digest(binary, 'sha256').hexdigest(), digest)
            (plugins / BUILDX.name).symlink_to(BUILDX)

            def default(*arguments):
                started = time.monotonic()
                session.connection.connect()
                session.connection.close()
                result = session.run_host(
                    [DOCKER, '--host', f'unix://{session.connection.endpoint}', 'buildx', *arguments],
                    cwd=root, env=environment, text=True, timeout=60,
                )
                session.connection.connect()
                session.connection.close()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                session.runtime_measurements['default_' + arguments[0]] = round(time.monotonic() - started, 4)
                return result.stdout + result.stderr

            def inspect_capabilities(output, driver):
                self.assertRegex(output, r'(?m)^Driver:\s+' + re.escape(driver) + r'\s*$')
                self.assertRegex(output, r'(?m)^Status:\s+running\s*$')
                self.assertRegex(output, r'(?m)^BuildKit(?: version)?:\s+v?\d+\.\d+')
                self.assertRegex(output, r'(?m)^Platforms:\s+[^\n]*\blinux/arm64\b')

            def verify_image(name):
                status, raw = session.request('GET', API + '/images/' + name + '/json')
                self.assertEqual(status, 200, raw)
                self.assertEqual(json.loads(raw)['Architecture'], 'arm64')
                spec = {'Image': name, 'HostConfig': {'NetworkMode': 'none'}}
                with container(self, session, name.replace(':', '-'), spec) as (path, _):
                    status, raw = session.request('POST', path + '/start')
                    self.assertEqual(status, 204, raw)
                    status, raw = session.request('POST', path + '/wait')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(json.loads(raw)['StatusCode'], 0, raw)
                    status, raw = session.request('GET', path + '/logs?stdout=1&stderr=1')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(demultiplex(self, raw), (marker, b''))

            args = ('--platform', 'linux/arm64', '--network', 'none', '--progress', 'plain')
            default_tag, worker_tag = prefix + ':default', prefix + ':worker'
            image_path = API + '/images/' + quote(BUILDKIT, safe='')
            originally_present, raw = session.request('GET', image_path + '/json')
            self.assertIn(originally_present, (200, 404), raw)
            starting_resources = session.resources()
            try:
                system = default('inspect', '--bootstrap')
                inspect_capabilities(system, 'docker')
                default('build', *args, '--tag', default_tag, source)
                verify_image(default_tag)
                normalized['docker'] = {'arm64': True, 'automatic_image_load': True}

                with buildkit(self, session, root / 'dedicated', 'drivers') as worker:
                    inspect_capabilities(worker.bootstrap, 'docker-container')
                    output = root / 'local'
                    worker.build('--output', f'type=local,dest={output}', source)
                    self.assertEqual((output / 'proof').read_bytes(), marker)
                    worker.build('--load', '--tag', worker_tag, source)
                    verify_image(worker_tag)
                    normalized['docker-container'] = {'arm64': True, 'explicit_image_load': True,
                                                      'local_export_verified': True}

                # The default driver's idle worker may expire while the
                # dedicated driver runs. After both builds, require complete
                # reclamation of the two drivers' containers and volumes.
                worker_resources = ('containers', 'volumes')
                deadline = time.monotonic() + session.remaining_timeout(20)
                while True:
                    current = session.resources()
                    if all(current[key] == starting_resources[key] for key in worker_resources):
                        break
                    self.assertLess(time.monotonic(), deadline, 'default worker did not release its slots')
                    time.sleep(session.remaining_timeout(.1))

            finally:
                for image in (default_tag, worker_tag):
                    status, raw = session.request('DELETE', API + '/images/' + image)
                    self.assertIn(status, (200, 404), raw)
                if originally_present == 404:
                    status, raw = session.request('DELETE', image_path)
                    self.assertIn(status, (200, 404), raw)
        session.record({'drivers': normalized, 'proof_sha256': hashlib.sha256(marker).hexdigest()})

    def test_outputs(self):
        'DC-064: Independently verify local, Docker load, OCI archive and private registry outputs.'
        session = self.compatibility
        prefix = 'conjet-output-' + uuid.uuid4().hex[:12]
        tagged = prefix + ':local'
        repository = 'fixture/output'
        marker = b'conjet-export-proof\n'
        registry_pin = 'sha256:fa647fc1e5d5df7d8d923fb6332aab8e78783f8fca1a1394efb4011f68f5a793'

        def digest(data):
            return 'sha256:' + hashlib.sha256(data).hexdigest()

        def request(method, path, expected, body=None):
            status, raw = session.request(method, path, body)
            self.assertEqual(status, expected, raw)
            return raw

        def blob_payload(archive, descriptor):
            value = descriptor['digest']
            self.assertRegex(value, r'^sha256:[0-9a-f]{64}$')
            entry = archive.getmember('blobs/sha256/' + value[7:])
            self.assertTrue(entry.isfile())
            self.assertLessEqual(entry.size, 16 * 1024 * 1024)
            raw = archive.extractfile(entry).read()
            self.assertEqual(len(raw), descriptor['size'])
            self.assertEqual(digest(raw), value)
            return raw

        def registry_get(port, path, expected):
            with session.published_tcp(port) as stream:
                stream.settimeout(session.remaining_timeout(4))
                channel = http.client.HTTPConnection('127.0.0.1', port, timeout=stream.gettimeout())
                channel.sock = stream
                try:
                    channel.request('GET', path, headers={'Connection': 'close', 'Accept':
                        'application/vnd.oci.image.manifest.v1+json, '
                        'application/vnd.docker.distribution.manifest.v2+json'})
                    with channel.getresponse() as response:
                        self.assertEqual(response.status, expected)
                        body = response.read(16 * 1024 * 1024 + 1)
                        self.assertLessEqual(len(body), 16 * 1024 * 1024)
                        return body, response.getheader('Docker-Content-Digest')
                finally:
                    channel.close()

        with (TemporaryDirectory(dir=session.connection.root) as temporary, alpine(self, session) as base,
              pinned_image(self, session, 'registry', registry_pin) as registry_image):
            root = Path(temporary)
            context = root / 'context'
            context.mkdir()
            scratch_shell(self, session, base, context)
            (context / 'proof').write_bytes(marker)
            for name in ('proof', 'busybox', 'loader'):
                os.utime(context / name, (0, 0))
            (context / 'Dockerfile').write_text(
                'FROM scratch\nCOPY busybox /bin/busybox\nCOPY loader /lib/ld-musl-aarch64.so.1\n'
                'COPY proof /proof\nCMD ["/bin/busybox", "cat", "/proof"]\n'
            )
            options = ('--provenance=false', '--sbom=false', '--build-arg', 'SOURCE_DATE_EPOCH=0')
            with buildkit(self, session, root, 'output') as kit:
                local = root / 'local'
                kit.build(*options, '--output', f'type=local,dest={local}', context)
                files = {path.relative_to(local).as_posix(): path.read_bytes()
                         for path in local.rglob('*') if path.is_file()}
                self.assertEqual(files, {'bin/busybox': (context / 'busybox').read_bytes(),
                    'lib/ld-musl-aarch64.so.1': (context / 'loader').read_bytes(), 'proof': marker})

                oci = root / 'output.tar'
                kit.build(*options, '--output', f'type=oci,dest={oci}', context)
                with tarfile.open(oci, 'r:') as archive:
                    index = json.load(archive.extractfile('index.json'))
                    (platform,) = index['manifests']
                    self.assertEqual(platform['platform'], {'architecture': 'arm64', 'os': 'linux'})
                    manifest = json.loads(blob_payload(archive, platform))
                    configuration = blob_payload(archive, manifest['config'])
                    diffids = []
                    for descriptor in manifest['layers']:
                        data = blob_payload(archive, descriptor)
                        self.assertTrue(descriptor['mediaType'].endswith('+gzip'))
                        diffids.append(digest(gzip.decompress(data)))
                    config = json.loads(configuration)
                    self.assertEqual(config['rootfs']['diff_ids'], diffids)
                    self.assertEqual(config['config']['Cmd'], ['/bin/busybox', 'cat', '/proof'])

                try:
                    kit.build(*options, '--load', '--tag', tagged, context)
                    loaded = image_archives.inspect(self, session, tagged)
                    self.assertRegex(loaded['Id'], r'^sha256:[0-9a-f]{64}$')
                    (_, saved_config, _), = image_archives.records(
                        self, image_archives.saved(self, session, tagged))
                    self.assertEqual(digest(saved_config), manifest['config']['digest'])
                    self.assertEqual(loaded['RootFS']['Layers'], diffids)
                    image_archives.runnable(self, session, prefix + '-loaded', tagged, marker.decode().strip())
                finally:
                    image_archives.clean(self, session, tagged)
                self.assertEqual(session.request('GET', image_archives.image_path(tagged) + '/json')[0], 404)

                volume = prefix + '-store'
                request('POST', '/v1.44/volumes/create', 201, {'Name': volume})
                port_key = '5000/tcp'
                try:
                    with container(self, session, prefix + '-registry', {
                            'Image': registry_image, 'ExposedPorts': {port_key: {}},
                            'HostConfig': {'NetworkMode': 'bridge',
                                'Mounts': [{'Type': 'volume', 'Source': volume, 'Target': '/var/lib/registry'}],
                                'PortBindings': {port_key: [{'HostIp': '127.0.0.1', 'HostPort': ''}]}},
                    }) as (registry, _):
                        request('POST', registry + '/start', 204)
                        net = json.loads(request('GET', registry + '/json', 200))['NetworkSettings']
                        guest = ipaddress.IPv4Address(net['Networks']['bridge']['IPAddress'])
                        self.assertTrue(guest.is_private)
                        (binding,) = net['Ports'][port_key]
                        self.assertEqual(binding['HostIp'], '127.0.0.1')
                        port = int(binding['HostPort'])
                        deadline = time.monotonic() + session.remaining_timeout(12)
                        while True:
                            try:
                                registry_get(port, '/v2/', 200)
                                break
                            except (OSError, http.client.HTTPException):
                                self.assertLess(time.monotonic(), deadline, 'registry did not become ready')
                                time.sleep(session.remaining_timeout(0.15))

                        name = f'{guest}:5000/{repository}:result'
                        kit.build(*options, '--output',
                                  f'type=image,name={name},push=true,registry.insecure=true,oci-mediatypes=true',
                                  context, timeout=50)
                        address = f'127.0.0.1:{port}/{repository}'
                        payload, actual = registry_get(port, f'/v2/{repository}/manifests/result', 200)
                        self.assertEqual(actual, digest(payload))
                        self.assertEqual(actual, platform['digest'])
                        remote = json.loads(payload)
                        self.assertEqual(remote['config'], manifest['config'])
                        self.assertEqual(remote['layers'], manifest['layers'])
                        for descriptor in (remote['config'], *remote['layers']):
                            body, _ = registry_get(port, f'/v2/{repository}/blobs/' + descriptor['digest'], 200)
                            self.assertEqual((digest(body), len(body)), (descriptor['digest'], descriptor['size']))
                        reference = f'{address}@{actual}'
                        pull = type(session)(session.connection.peer(timeout=session.remaining_timeout(55)))
                        try:
                            query = urlencode({'fromImage': address, 'tag': actual, 'platform': 'linux/arm64'})
                            status, raw = pull.request('POST', '/v1.44/images/create?' + query)
                            self.assertEqual(status, 200, raw)
                            self.assertFalse(any(json.loads(line).get('error') for line in raw.splitlines()), raw)
                            pulled = image_archives.inspect(self, session, reference)
                            self.assertRegex(pulled['Id'], r'^sha256:[0-9a-f]{64}$')
                            self.assertIn(reference, pulled['RepoDigests'])
                            (_, saved_config, _), = image_archives.records(
                                self, image_archives.saved(self, session, reference))
                            self.assertEqual(digest(saved_config), manifest['config']['digest'])
                            self.assertEqual(pulled['RootFS']['Layers'], diffids)
                            image_archives.runnable(self, session, prefix + '-pulled', reference, marker.decode().strip())
                        finally:
                            image_archives.clean(self, session, reference)
                finally:
                    status, raw = session.request('DELETE', '/v1.44/volumes/' + volume)
                    self.assertIn(status, (204, 404), raw)
        session.record({'exports': ['docker-load', 'oci', 'local', 'registry'],
                        'same_config_and_layers_verified': True, 'same_oci_manifest_at_registry': True,
                        'runnable_marker_sha256': digest(marker)})

    def test_cancel_concurrent(self):
        'DC-065: An interrupted RUN releases its cache references while a sibling solves and the full cache remains usable.'
        session = self.compatibility
        expected = b'neutral-sibling-v1\n'

        def wait_for(stream, process, marker):
            pattern = re.compile(rf'(?m)^#\d+ \d+(?:\.\d+)? {re.escape(marker)}$')
            deadline = time.monotonic() + session.remaining_timeout(20)
            while not pattern.search(stream.read_text()):
                self.assertIsNone(process.poll(), stream.read_text())
                self.assertLess(time.monotonic(), deadline, stream.read_text())
                time.sleep(session.remaining_timeout(0.05))

        def use_count(output):
            states = re.findall(r'(?mi)^Reclaimable:\s*(true|false)\s*$', output)
            self.assertTrue(states, output)
            return sum(state.lower() == 'false' for state in states)

        with TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as base:
            root = Path(scratch)
            cancelled, sibling = (root / name for name in ('cancelled', 'sibling'))
            for context, recipe in (
                    (cancelled, 'echo fixture-cancel-running; /bin/busybox sleep 60; '
                                '/bin/busybox cp /payload /result'),
                    (sibling, 'echo fixture-sibling-running; '
                              + WAIT_FOR_RELEASE +
                              '/bin/busybox cat /payload > /result')):
                context.mkdir()
                scratch_shell(self, session, base, context)
                (context / 'payload').write_bytes(expected)
                (context / 'Dockerfile').write_text(
                    'FROM scratch AS run\n'
                    'COPY busybox /bin/busybox\n'
                    'COPY loader /lib/ld-musl-aarch64.so.1\n'
                    'COPY payload /payload\n'
                    'RUN --mount=type=cache,id=fixture-gate,target=/gate '
                    + json.dumps(['/bin/busybox', 'sh', '-c', recipe]) + '\n'
                    'FROM scratch\nCOPY --from=run /result /result\n'
                )
            # A fresh dedicated worker owns this cache. Release the sibling
            # only once the other build has demonstrably exited on SIGINT.
            interrupted_output = root / 'interrupted-output'
            sibling_output = root / 'sibling-output'
            cached_output = root / 'cached-output'
            cancelled_log, sibling_log = root / 'cancelled.log', root / 'sibling.log'
            with buildkit(self, session, root, 'cancel-concurrent') as kit:
                with kit.start(cancelled_log, '--output', f'type=local,dest={interrupted_output}',
                               cancelled) as cancelled_build:
                    wait_for(cancelled_log, cancelled_build, 'fixture-cancel-running')
                    self.assertGreater(use_count(kit.command('du', '--verbose')), 0)
                    self.assertIsNone(cancelled_build.poll(), cancelled_log.read_text())
                    with kit.start(sibling_log, '--output', f'type=local,dest={sibling_output}',
                                   sibling) as sibling_build:
                        wait_for(sibling_log, sibling_build, 'fixture-sibling-running')
                        self.assertIsNone(cancelled_build.poll(), cancelled_log.read_text())
                        self.assertIsNone(sibling_build.poll(), sibling_log.read_text())
                        os.killpg(cancelled_build.pid, signal.SIGINT)
                        self.assertNotEqual(cancelled_build.wait(timeout=session.remaining_timeout(10)), 0)
                        self.assertIsNone(sibling_build.poll(), sibling_log.read_text())
                        release_build(kit, sibling)
                        self.assertEqual(sibling_build.wait(timeout=session.remaining_timeout(20)), 0,
                                         sibling_log.read_text())
                self.assertFalse((interrupted_output / 'result').exists())
                self.assertEqual((sibling_output / 'result').read_bytes(), expected)
                deadline = time.monotonic() + session.remaining_timeout(10)
                while use_count(kit.command('du', '--verbose')):
                    self.assertLess(time.monotonic(), deadline, 'BuildKit kept active cache references')
                    time.sleep(session.remaining_timeout(0.1))

                progress = kit.build('--output', f'type=local,dest={cached_output}', sibling)
                running, = re.findall(r'(?m)^#(\d+) \[run \d+/\d+\] RUN ', progress)
                self.assertRegex(progress, rf'(?m)^#{running} CACHED\s*$')
                self.assertEqual((cached_output / 'result').read_bytes(), expected)

        session.record({'concurrent_runs': True, 'cancelled_export_absent': True,
                        'build_cache_released': True, 'sibling_run_cache_hit': True,
                        'sibling_output_sha256': hashlib.sha256(expected).hexdigest()})

    def test_contexts_bake(self):
        'DC-066: Build with an owned HTTP tar context, local named context, and cache imported on a fresh worker.'
        session = self.compatibility
        remote_payload = b'neutral-remote-context\n'
        local_payload = b'neutral-named-context\n'
        built_payload = b'neutral-run-cache\n'
        manifest_payload = b'neutral-bake-manifest\n'
        remote_recipe = b'FROM scratch\nCOPY remote.txt /remote.txt\n'
        tarball = io.BytesIO()
        with tarfile.open(fileobj=tarball, mode='w', format=tarfile.USTAR_FORMAT) as archive:
            for name, payload in (('Dockerfile', remote_recipe), ('remote.txt', remote_payload)):
                entry = tarfile.TarInfo(name)
                entry.size = len(payload)
                archive.addfile(entry, io.BytesIO(payload))
        compressed = gzip.compress(tarball.getvalue(), mtime=0)
        remote_server = r'''
set -eu
printf %s "$1" | /bin/busybox base64 -d >/tmp/context.tar.gz
cat >/tmp/context-response <<'RESPONSE'
#!/bin/sh
set -eu
cr=$(printf '\r')
IFS= read -r request
case "$request" in
    "GET /context.tar.gz HTTP/1."[01]"$cr") body=yes;;
    "HEAD /context.tar.gz HTTP/1."[01]"$cr") body=no;;
    *) exit 1;;
esac
n=0
while IFS= read -r header && [ "$header" != "$cr" ]; do
    n=$((n+1))
    test "$n" -le 32
done
printf 'HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: %s\r\nConnection: close\r\n\r\n' \
    "$(wc -c </tmp/context.tar.gz)"
if [ "$body" = yes ]; then cat /tmp/context.tar.gz; fi
RESPONSE
chmod 755 /tmp/context-response
exec /bin/busybox nc -ll -p 8080 -e /tmp/context-response
'''
        result = {}

        def verify(label, output, files):
            paths = sorted(item.relative_to(output).as_posix()
                           for item in output.rglob('*') if item.is_file())
            self.assertEqual(paths, sorted(files))
            result[label] = {}
            for name, expected in files.items():
                data = (output / name).read_bytes()
                self.assertEqual(data, expected)
                result[label][name] = hashlib.sha256(data).hexdigest()

        with TemporaryDirectory(dir=session.connection.root) as temporary, alpine(self, session) as image:
            root = Path(temporary)
            source, secondary, pull, fresh = (root / name for name in ('context', 'named', 'exporter', 'importer'))
            for path in (source, secondary, pull, fresh):
                path.mkdir()
            scratch_shell(self, session, image, source)
            (secondary / 'named.txt').write_bytes(local_payload)
            (source / 'Dockerfile').write_text(
                'FROM scratch AS seed\n'
                'COPY busybox /bin/busybox\n'
                'COPY loader /lib/ld-musl-aarch64.so.1\n'
                'RUN ["/bin/busybox", "sh", "-c", "echo neutral-run-cache > /run.txt"]\n'
                'FROM scratch\n'
                'COPY --from=seed /run.txt /run.txt\n'
                'COPY --from=more /named.txt /named.txt\n'
            )
            cache = root / 'cache'
            files = {'run.txt': built_payload, 'named.txt': local_payload}
            with buildkit(self, session, pull, 'contexts-export') as exporter:
                exporter.build('--build-context', f'more={secondary}', '--cache-to',
                               f'type=local,dest={cache},mode=max',
                               '--output', f'type=local,dest={root / "export"}', source)
                verify('exported', root / 'export', files)
            self.assertTrue(json.loads((cache / 'index.json').read_bytes())['manifests'])

            name = 'conjet-http-context-' + uuid.uuid4().hex[:12]
            with buildkit(self, session, fresh, 'contexts-import') as importer, container(
                self, session, name, {
                    'Image': image,
                    'Cmd': ['/bin/sh', '-ec', remote_server, 'fixture', base64.b64encode(compressed).decode()],
                    'HostConfig': {'NetworkMode': 'bridge'},
                },
            ) as (path, _):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                address = ipaddress.IPv4Address(json.loads(raw)['NetworkSettings']['Networks']['bridge']['IPAddress'])
                self.assertFalse(address.is_global)
                deadline = time.monotonic() + session.remaining_timeout(8)
                while True:
                    response = exec_command(self, session, path, [
                        '/bin/busybox', 'wget', '-q', '-T', '1', '-O', '-', 'http://127.0.0.1:8080/context.tar.gz',
                    ])
                    if response[0] == 0:
                        self.assertEqual(response, (0, compressed, b''))
                        break
                    self.assertLess(time.monotonic(), deadline, response)
                    time.sleep(session.remaining_timeout(0.1))
                remote = root / 'remote'
                importer.build('--output', f'type=local,dest={remote}',
                               f'http://{address}:8080/context.tar.gz')
                verify('remote', remote, {'remote.txt': remote_payload})

                progress = importer.build('--build-context', f'more={secondary}',
                                          '--cache-from', f'type=local,src={cache}',
                                          '--output', f'type=local,dest={root / "import"}', source)
                self.assertIn('importing cache manifest from', progress)
                run, = re.findall(r'(?m)^#(\d+) \[seed \d+/\d+\] RUN ', progress)
                self.assertRegex(progress, rf'(?m)^#{run} CACHED\s*$')
                verify('imported', root / 'import', files)

                (source / 'seed.Dockerfile').write_text('FROM scratch\nCOPY manifest.txt /manifest.txt\n')
                (source / 'manifest.txt').write_bytes(manifest_payload)
                (source / 'bundle.Dockerfile').write_text(
                    'FROM scratch\nCOPY --from=metadata /manifest.txt /manifest.txt\n'
                    'COPY --from=more /named.txt /named.txt\n'
                )
                plan = fresh / 'docker-bake.json'
                plan.write_text(json.dumps({
                    'group': {'verify': {'targets': ['bundle', 'manifest']}},
                    'target': {
                        'seed': {'context': str(source), 'dockerfile': 'seed.Dockerfile'},
                        'bundle': {'context': str(source), 'dockerfile': 'bundle.Dockerfile',
                                   'contexts': {'metadata': 'target:seed', 'more': str(secondary)},
                                   'output': [f'type=local,dest={root / "bundle"}']},
                        'manifest': {'inherits': ['seed'], 'output': [f'type=local,dest={root / "manifest"}']},
                    },
                }))
                bundle, manifest = root / 'bundle', root / 'manifest'
                bundle.mkdir()
                manifest.mkdir()
                importer.command('bake', '--progress', 'plain', '--file', str(plan),
                                 '--allow', f'fs.read={source}', '--allow', f'fs.read={secondary}',
                                 '--allow', f'fs.write={bundle}', '--allow', f'fs.write={manifest}',
                                 'verify')
                verify('bake_bundle', root / 'bundle',
                       {'manifest.txt': manifest_payload, 'named.txt': local_payload})
                verify('bake_manifest', root / 'manifest', {'manifest.txt': manifest_payload})
        session.record({'outputs': result, 'external_cache_used_on_fresh_worker': True,
                        'worker_manifest': BUILDKIT.split('@', 1)[1]})
