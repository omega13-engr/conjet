"""Ecosystem conformance fixtures and pending contracts."""

from contextlib import ExitStack, contextmanager
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time
import unittest
from urllib.parse import urlencode
import uuid

from builders import DOCKER, buildkit
import image_archives
from sdk_clients import clients, start_probe
from support import API, alpine, exec_command, pinned_image


class CompatibilityTests(unittest.TestCase):
    def test_testcontainers(self):
        'DC-074: Exercise five pinned Testcontainers clients against actual workloads and private networks.'
        session = self.compatibility
        connection = session.connection

        start = r'''
set -eu
cat >/tmp/response <<'RESPONSE'
#!/bin/sh
set -eu
IFS= read -r request
test "$request" = conjet-fixture-request
printf 'conjet-sdk-canary\n'
RESPONSE
chmod 755 /tmp/response
echo conjet-fixture-ready
exec /bin/busybox nc -ll -p 18080 -e /tmp/response
'''
        check = "printf 'conjet-fixture-request\\n' | /bin/busybox nc -w 1 fixture-peer 18080; exit 19"
        results = {}

        def remove(path):
            code, raw = session.request('DELETE', path + ('?force=true' if '/containers/' in path else ''))
            self.assertIn(code, (204, 404), raw)

        endpoint = str(connection.endpoint)
        policy = ('(version 1) (allow default) (deny network-outbound) '
                  '(allow network-outbound (remote unix-socket (path-literal '
                  + json.dumps(endpoint) + ')))')
        # Stop all probes before removing any of their resources on cancellation.
        with (alpine(self, session) as image, TemporaryDirectory(dir=connection.root) as temporary,
              ExitStack() as resources, ExitStack() as processes):
            scratch = Path(temporary)
            pending = []
            for language, version, command, additions in clients(self, scratch):
                prefix = 'conjet-tc-' + language + '-' + uuid.uuid4().hex[:12]
                targets = [API + '/containers/' + prefix + '-client',
                           API + '/containers/' + prefix + '-server',
                           API + '/networks/' + prefix + '-net']
                for path in reversed(targets):
                    resources.callback(remove, path)
                home = scratch / language
                home.mkdir(exist_ok=True)
                env = {'HOME': str(home), 'TMPDIR': str(home),
                       'DOCKER_CONFIG': str(home / 'docker-config'),
                       'DOCKER_HOST': 'unix://' + endpoint, 'DOCKER_API_VERSION': '1.44',
                       'TESTCONTAINERS_RYUK_DISABLED': 'true', 'TESTCONTAINERS_CHECKS_DISABLE': 'true',
                       'PATH': '/opt/homebrew/bin:/usr/bin:/bin', **additions}
                connection.connect()
                connection.close()
                finish = start_probe(processes, session,
                                     ['/usr/bin/sandbox-exec', '-p', policy, *command, image, prefix, start, check],
                                     home, env)
                pending.append((language, version, targets, finish))

            for language, version, targets, finish in pending:
                probe = finish()
                connection.connect()
                connection.close()
                detail = f'{language}: {probe.stdout}{probe.stderr}'
                self.assertEqual(probe.returncode, 0, detail)
                self.assertEqual(probe.stdout.splitlines().count('fixture-complete'), 1, detail)
                for path in targets:
                    code, raw = session.request('GET', path + ('/json' if '/containers/' in path else ''))
                    self.assertEqual(code, 404, raw)
                results[language] = version
            # Every SDK removed its own resources, as verified above.
            resources.pop_all()
        self.assertEqual(set(results), {'java', 'node', 'python', 'go', 'dotnet'})
        session.record({'clients': results, 'readiness_log_verified': True,
                        'private_alias_response_sha256': hashlib.sha256(b'conjet-sdk-canary\n').hexdigest(),
                        'exec_exit': 19, 'sdk_removal_verified': True})

    def test_devcontainers(self):
        'DC-075: Launch, edit, rebuild and reopen with the pinned Dev Container CLI.'
        session = self.compatibility
        connection = session.connection
        prefix = 'conjet-devcontainer-' + uuid.uuid4().hex[:12]
        image = prefix + ':local'
        cli_location = os.environ.get('CONJET_COMPAT_DEVCONTAINER_CLI')
        self.assertTrue(cli_location, 'provide Dev Container CLI 0.80.3 via CONJET_COMPAT_DEVCONTAINER_CLI')
        cli = Path(cli_location).resolve(strict=True)
        self.assertTrue(cli.is_relative_to(connection.root.parent))
        with cli.open('rb') as source:
            self.assertEqual(hashlib.file_digest(source, 'sha256').hexdigest(),
                             'e2626f9f8905195a3e37bff307fe604c1237ce26f42f558d4055c1432e253fdb')
        mounted = b'workspace input\n'
        revised = b'changed by non-root\n'
        path = API + '/containers/' + prefix

        with (TemporaryDirectory(dir=connection.root) as scratch,
              TemporaryDirectory(dir=session.bind_fixture_root(), prefix='develop-') as source,
              alpine(self, session) as base):
            work = Path(scratch)
            source = Path(source)
            source.chmod(0o777)
            seed = source / 'tracked.txt'
            seed.write_bytes(mounted)
            seed.chmod(0o644)
            context = work / 'build'
            context.mkdir()
            (context / 'passwd').write_text('root:x:0:0:root:/root:/bin/sh\nfixture:x:1234:2345:Fixture:/home/fixture:/bin/sh\n')
            (context / 'group').write_text('root:x:0:\nfixture:x:2345:\n')
            for filename in ('passwd', 'group'):
                (context / filename).chmod(0o644)
            home_contents = context / 'home'
            home_contents.mkdir()
            home_marker = home_contents / 'fixture-home'
            home_marker.write_bytes(b'owned container home\n')
            home_marker.chmod(0o644)
            local_base = prefix + '-base'
            (context / 'Dockerfile').write_text(
                f'FROM {local_base}\n'
                'COPY passwd group /etc/\n'
                'COPY release /release\n'
                'COPY --chown=1234:2345 home/ /home/fixture/\n'
                'WORKDIR /workspace\n'
            )
            layout = work / 'base-layout'
            blobs = layout / 'blobs' / 'sha256'
            blobs.mkdir(parents=True)
            (_, base_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, base))

            def encode(model):
                return json.dumps(model, separators=(',', ':')).encode()

            def insert(payload, media_type):
                digest = hashlib.sha256(payload).hexdigest()
                (blobs / digest).write_bytes(payload)
                return {'digest': 'sha256:' + digest, 'mediaType': media_type, 'size': len(payload)}

            config_type = 'application/vnd.oci.image.config.v1+json'
            layer_type = 'application/vnd.oci.image.layer.v1.tar+gzip'
            manifest_type = 'application/vnd.oci.image.manifest.v1+json'
            index_type = 'application/vnd.oci.image.index.v1+json'
            packed = []
            for layer, diff in zip(layers, json.loads(base_config)['rootfs']['diff_ids'], strict=True):
                compressed = layer.startswith(b'\x1f\x8b')
                contents = gzip.decompress(layer) if compressed else layer
                self.assertEqual('sha256:' + hashlib.sha256(contents).hexdigest(), diff)
                packed.append(insert(layer if compressed else gzip.compress(contents, mtime=0), layer_type))
            model = {'schemaVersion': 2, 'mediaType': manifest_type,
                     'config': insert(base_config, config_type), 'layers': packed}
            base_descriptor = insert(encode(model), manifest_type)
            descriptor = {**base_descriptor, 'platform': {'os': 'linux', 'architecture': 'arm64'}}
            (layout / 'oci-layout').write_text('{"imageLayoutVersion":"1.0.0"}')
            (layout / 'index.json').write_bytes(encode(
                {'schemaVersion': 2, 'mediaType': index_type, 'manifests': [descriptor]}))

            @contextmanager
            def inspectable_base():
                query = urlencode({'repo': local_base, 'tag': 'latest'})
                status, raw = session.request('POST', image_archives.image_path(base) + '/tag?' + query)
                self.assertEqual(status, 201, raw)
                try:
                    yield
                finally:
                    image_archives.clean(self, session, local_base + ':latest')

            workspace = work / 'workspace'
            workspace.mkdir()
            build_file = work / 'build-spec' / 'devcontainer.json'
            build_file.parent.mkdir()
            build_file.write_text(json.dumps({'build': {
                'context': str(context), 'dockerfile': str(context / 'Dockerfile'),
                'options': ['--build-context',
                            f"{local_base}=oci-layout://{layout}@{base_descriptor['digest']}"],
            }}))
            config = work / 'devcontainer.json'
            config.write_text(json.dumps({
                'image': image, 'workspaceFolder': '/workspace',
                'workspaceMount': f'type=bind,source={source},target=/workspace',
                'containerUser': '1234:2345', 'remoteUser': '1234:2345',
                'updateRemoteUserUID': False, 'userEnvProbe': 'none',
                'runArgs': ['--name=' + prefix, '--network=none'],
            }))
            label = 'dev.conjet.fixture=' + prefix
            endpoint = str(connection.endpoint)
            policy = ('(version 1) (allow default) (deny network-outbound) '
                      '(allow network-outbound (remote unix-socket (path-literal '
                      + json.dumps(endpoint) + ')))')

            with (inspectable_base(), buildkit(self, session, work, 'devcontainer') as kit,
                  session.stage_bind_fixtures([seed])):
                home = work / 'home'
                home.mkdir()
                env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(home), 'TMPDIR': scratch,
                       'DOCKER_HOST': 'unix://' + endpoint, 'DOCKER_CONFIG': str(work / 'docker-config'),
                       'BUILDX_BUILDER': kit.name}

                def call(operation, *arguments):
                    connection.connect()
                    connection.close()
                    result = session.run_host(
                        ['/usr/bin/sandbox-exec', '-p', policy, '/opt/homebrew/bin/node', cli, operation,
                         '--workspace-folder', workspace, '--docker-path', DOCKER,
                         *arguments], cwd=work, env=env, timeout=85,
                    )
                    connection.connect()
                    connection.close()
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    return result.stdout

                def lifecycle(release, *, rebuild=False):
                    proof_file = context / 'release'
                    proof_file.write_bytes(release)
                    proof_file.chmod(0o644)
                    args = ('--no-cache',) if rebuild else ()
                    built = call('build', '--config', build_file, '--image-name', image, *args)
                    self.assertEqual(json.loads(built.splitlines()[-1])['outcome'], 'success')
                    loaded = image_archives.inspect(self, session, image)
                    flags = ('--remove-existing-container',) if rebuild else ()
                    up = call('up', '--config', config, '--id-label', label,
                              '--mount-workspace-git-root=false', *flags)
                    model = json.loads(up.splitlines()[-1])
                    self.assertEqual(model['outcome'], 'success')
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    container = json.loads(raw)
                    self.assertEqual((container['Id'], container['Image'], container['State']['Running']),
                                     (model['containerId'], loaded['Id'], True))
                    (mount,) = container['Mounts']
                    self.assertEqual((mount['Source'], mount['Destination'], mount['RW']),
                                     (str(source), '/workspace', True))
                    return container

                def execute(container, script):
                    return call('exec', '--config', config, '--container-id', container['Id'],
                                '--', '/bin/sh', '-ec', script)

                try:
                    first = lifecycle(b'baseline image\n')
                    proof = execute(first, 'id -u; id -g; pwd; cat /release tracked.txt; '
                                    'test "$(cat /home/fixture/fixture-home)" = "owned container home"; '
                                    'touch /home/fixture/nonroot-writable; '
                                    "printf 'changed by non-root\\n' > change.tmp; "
                                    "mv change.tmp edited.txt; cat edited.txt")
                    self.assertEqual(proof, b'1234\n2345\n/workspace\nbaseline image\n' + mounted + revised)
                    if session.connection.server_version['platform'] == 'Conjet Native OCI':
                        self.assertEqual((source / 'edited.txt').read_bytes(), revised)
                    status, raw = session.request('POST', image_archives.image_path(image)
                                                  + '/tag?' + urlencode({'repo': prefix, 'tag': 'baseline'}))
                    self.assertEqual(status, 201, raw)
                    rebuilt = lifecycle(b'rebuilt image\n', rebuild=True)
                    self.assertNotEqual(rebuilt['Id'], first['Id'])
                    self.assertNotEqual(rebuilt['Image'], first['Image'])
                    self.assertEqual(session.request('GET', API + '/containers/' + first['Id'] + '/json')[0], 404)
                    proof = execute(rebuilt, 'id -u; id -g; pwd; cat /release tracked.txt edited.txt')
                    self.assertEqual(proof, b'1234\n2345\n/workspace\nrebuilt image\n' + mounted + revised)
                finally:
                    status, _ = session.request('GET', path + '/json')
                    if status == 200:
                        self.assertEqual(exec_command(self, session, path,
                                         ['/bin/rm', '-f', '/workspace/edited.txt', '/workspace/change.tmp']),
                                         (0, b'', b''))
                    status, raw = session.request('DELETE', path + '?force=true')
                    self.assertIn(status, (204, 404), raw)
                    image_archives.clean(self, session, image)
                    image_archives.clean(self, session, prefix + ':baseline')
        session.record({'cli': '0.80.3', 'uid_gid': '1234:2345', 'workspace_rw': True,
                        'rebuild_replaced_container_and_image': True,
                        'edit_sha256_after_recreate': hashlib.sha256(revised).hexdigest()})

    def test_database_stack(self):
        'DC-076: Exercise a live reverse proxy, application, PostgreSQL and Redis across recreation and engine restart.'
        session = self.compatibility
        prefix = 'conjet-db-stack-' + uuid.uuid4().hex[:12]
        network = prefix + '-network'
        network_path = API + '/networks/' + network
        volumes = {name: prefix + '-' + name for name in ('pg', 'redis')}
        pins = {
            'pg': ('postgres', 'sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'),
            'redis': ('redis', 'sha256:52d1ea8a654b10f06af3ecda4e9dbcd035c7868b5c49ee7975de917f81de13db'),
            'proxy': ('nginx', 'sha256:a8b39bd9cf0f83869a2162827a0caf6137ddf759d50a171451b335cecc87d236'),
        }
        port = '8081/tcp'
        password = 'disposable-stack-only'
        app = r"""
set -eu
cat >/tmp/stack-response <<'RESPONSE'
#!/bin/sh
set -eu
cr=$(printf '\r')
IFS= read -r request
case "$request" in
    "GET /cgi-bin/status HTTP/1."[01]"$cr") ;;
    *) exit 1;;
esac
n=0
while IFS= read -r header && [ "$header" != "$cr" ]; do
    n=$((n+1))
    test "$n" -le 32
done
db=$(psql -h pg -d fixture -U fixture -Atc 'SELECT value FROM stack_fixture')
reply=$(printf '*2\r\n$3\r\nGET\r\n$4\r\nflag\r\n*1\r\n$4\r\nQUIT\r\n' |
    /bin/busybox timeout 3 /bin/busybox nc redis 6379 | tr -d '\r')
redis=$(printf '%s\n' "$reply" | sed -n '2p')
test -n "$db" && test -n "$redis"
test "$(printf '%s\n' "$reply" | sed -n '1p')" = "\$${#redis}"
test "$(printf '%s\n' "$reply" | sed -n '3p')" = +OK
body=$(printf 'postgres=%s\nredis=%s' "$db" "$redis")
printf 'HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: %s\r\nConnection: close\r\n\r\n%s\n' \
    "$((${#body} + 1))" "$body"
RESPONSE
chmod 755 /tmp/stack-response
exec /bin/busybox nc -ll -p 8080 -e /tmp/stack-response
"""
        proxy = r"""
set -eu
resolver=$(awk '$1 == "nameserver" {print $2; exit}' /etc/resolv.conf)
test -n "$resolver"
{
    cat <<'NGINX'
worker_processes 1;
pid /tmp/nginx.pid;
error_log stderr;
events { worker_connections 64; }
http {
    access_log off;
    client_body_temp_path /tmp/nginx-body;
    proxy_temp_path /tmp/nginx-proxy;
    fastcgi_temp_path /tmp/nginx-fastcgi;
    uwsgi_temp_path /tmp/nginx-uwsgi;
    scgi_temp_path /tmp/nginx-scgi;
NGINX
    printf 'resolver %s ipv6=off valid=1s;\n' "$resolver"
    cat <<'NGINX'
    server {
        listen 8081;
        location = /status {
            set $upstream app:8080;
            proxy_pass http://$upstream/cgi-bin/status;
            add_header X-Conjet-Fixture reverse-proxy;
        }
    }
}
NGINX
} >/tmp/nginx.conf
exec nginx -c /tmp/nginx.conf -g 'daemon off;'
"""

        def checked(method, path, expected, body=None):
            status, raw = session.request(method, path, body)
            self.assertEqual(status, expected, raw)
            return raw

        def batch(method, requests, expected):
            # Dispatch independent operations before waiting for replies. Each
            # peer is verified against the current engine, including after restart.
            peers = {}
            replies = {}
            with ExitStack() as connections:
                for service, (path, body) in requests.items():
                    peer = session.connection.peer(timeout=session.remaining_timeout(5))
                    connections.callback(peer.close)
                    payload = json.dumps(body).encode() if body is not None else None
                    headers = {'Content-Type': 'application/json'} if payload is not None else {}
                    peer.request(method, path, body=payload, headers=headers)
                    peers[service] = peer
                for service, peer in peers.items():
                    peer.sock.settimeout(session.remaining_timeout(5))
                    with peer.getresponse() as response:
                        raw = response.read(1024 * 1024 + 1)
                        self.assertLessEqual(len(raw), 1024 * 1024)
                        self.assertIn(response.status, expected, (method, service, raw))
                        replies[service] = raw
            return replies

        @contextmanager
        def stack(images):
            specifications = {
                'pg': {
                    'Image': images['pg'],
                    'Env': ['POSTGRES_USER=fixture', 'POSTGRES_DB=fixture',
                            'POSTGRES_PASSWORD=' + password],
                },
                'redis': {'Image': images['redis'], 'Cmd': [
                    'redis-server', '--appendonly', 'yes', '--appendfsync', 'always']},
                'app': {
                    'Image': images['pg'], 'Entrypoint': ['/bin/sh', '-c'], 'Cmd': [app],
                    'Env': ['PGPASSWORD=' + password, 'PGCONNECT_TIMEOUT=2'],
                },
                'proxy': {'Image': images['proxy'], 'User': '101:101',
                          'Entrypoint': ['/bin/sh', '-c'],
                          'Cmd': [proxy], 'ExposedPorts': {port: {}}},
            }
            for service, spec in specifications.items():
                spec['HostConfig'] = {'NetworkMode': network,
                                      'RestartPolicy': {'Name': 'always'}}
                spec['NetworkingConfig'] = {'EndpointsConfig': {
                    network: {'Aliases': [service]},
                }}
                if service in volumes:
                    target = '/data' if service == 'redis' else '/var/lib/postgresql/data'
                    spec['HostConfig']['Mounts'] = [
                        {'Type': 'volume', 'Source': volumes[service], 'Target': target}]
                if service == 'app':
                    # The PostgreSQL image declares a volume for its server.
                    # This container only runs the client.
                    spec['HostConfig']['Tmpfs'] = {'/var/lib/postgresql/data': 'size=1048576'}
                if service == 'proxy':
                    spec['HostConfig']['PortBindings'] = {port: [
                        {'HostIp': '127.0.0.1', 'HostPort': ''}]}

            names = {service: prefix + '-' + service for service in specifications}
            routes = {service: API + '/containers/' + name for service, name in names.items()}
            try:
                created = batch('POST', {
                    service: (API + '/containers/create?' + urlencode({'name': name}), specifications[service])
                    for service, name in names.items()
                }, (201,))
                paths = {service: (path, json.loads(created[service])['Id'])
                         for service, path in routes.items()}
                batch('POST', {service: (path + '/start', None)
                               for service, path in routes.items()}, (204,))
                yield paths
            finally:
                batch('DELETE', {service: (path + '?force=true', None)
                                 for service, path in routes.items()}, (204, 404))
            batch('GET', {service: (path + '/json', None)
                          for service, path in routes.items()}, (404,))

        def seed(paths, command, db, redis):
            # Poll inside the database container to avoid three Docker API calls
            # per attempt. The TCP listener opens only after initdb finishes.
            seconds = max(1, int(session.remaining_timeout(30)))
            status, out, err = exec_command(self, session, paths['pg'][0], [
                '/bin/busybox', 'timeout', str(seconds), '/bin/sh', '-ec',
                'until /usr/local/bin/pg_isready -q -h 127.0.0.1 -U fixture -d fixture; '
                'do sleep 0.05; done; '
                'exec /usr/local/bin/psql -U fixture -d fixture -v ON_ERROR_STOP=1 -c "$1"',
                'seed', command.format(db=db)])
            self.assertEqual(status, 0, out + err)
            result = exec_command(self, session, paths['redis'][0],
                                  ['/usr/local/bin/redis-cli', 'SET', 'flag', redis])
            self.assertEqual(result, (0, b'OK\n', b''))

        def served(paths, db, redis):
            deadline = time.monotonic() + session.remaining_timeout(30)
            expected = f'postgres={db}\nredis={redis}\n'.encode()
            while True:
                error = None
                try:
                    model = json.loads(checked('GET', paths['proxy'][0] + '/json', 200))
                    bindings = model['NetworkSettings']['Ports'].get(port)
                    if bindings:
                        published, = bindings
                        self.assertEqual(published['HostIp'], '127.0.0.1')
                        with session.published_tcp(int(published['HostPort'])) as stream:
                            stream.settimeout(session.remaining_timeout(3))
                            stream.sendall(b'GET /status HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n')
                            with http.client.HTTPResponse(stream) as response:
                                response.begin()
                                got = (response.status, response.getheader('X-Conjet-Fixture'),
                                       response.read(4096))
                        if got == (200, 'reverse-proxy', expected):
                            break
                        error = repr(got)
                    else:
                        error = f'proxy has no published endpoint: {model["State"]!r}'
                except (ConnectionError, TimeoutError, http.client.HTTPException) as failure:
                    if time.monotonic() >= deadline:
                        raise
                    error = str(failure)
                if time.monotonic() >= deadline:
                    details = {}
                    for service, (path, _) in paths.items():
                        model = json.loads(checked('GET', path + '/json', 200))
                        code, logs = session.request('GET', path + '/logs?stdout=true&stderr=true')
                        details[service] = (model['State'], code, logs[-4096:])
                    self.fail(f'reverse proxy did not serve the expected response: {error}; {details!r}')
                time.sleep(session.remaining_timeout(0.05))
            inspected = batch('GET', {service: (path + '/json', None)
                                      for service, (path, _) in paths.items()}, (200,))
            for service, (_, identifier) in paths.items():
                info = json.loads(inspected[service])
                self.assertEqual(info['Id'], identifier)
                self.assertIs(info['State']['Running'], True)
            return hashlib.sha256(expected).hexdigest()

        with ExitStack() as images:
            resolved = {name: images.enter_context(pinned_image(self, session, repository, digest))
                        for name, (repository, digest) in pins.items()}
            try:
                checked('POST', API + '/networks/create', 201,
                        {'Name': network, 'Driver': 'bridge'})
                for volume in volumes.values():
                    checked('POST', API + '/volumes/create', 201, {'Name': volume})
                with stack(resolved) as initial:
                    seed(initial, "CREATE TABLE stack_fixture(value text); "
                         "INSERT INTO stack_fixture VALUES ('{db}');", 'first-row', 'first-cache')
                    before = served(initial, 'first-row', 'first-cache')
                with stack(resolved) as recreated:
                    for service in recreated:
                        self.assertNotEqual(recreated[service][1], initial[service][1])
                    self.assertEqual(served(recreated, 'first-row', 'first-cache'), before)
                    seed(recreated, "UPDATE stack_fixture SET value = '{db}';",
                         'second-row', 'second-cache')
                    updated = served(recreated, 'second-row', 'second-cache')
                    self.assertNotEqual(before, updated)
                    session.restart_engine()
                    self.assertEqual(served(recreated, 'second-row', 'second-cache'), updated)
            finally:
                for volume in volumes.values():
                    status, raw = session.request('DELETE', API + '/volumes/' + volume)
                    self.assertIn(status, (204, 404), raw)
                status, raw = session.request('DELETE', network_path)
                self.assertIn(status, (204, 404), raw)

        session.record({'first_response_sha256': before, 'updated_response_sha256': updated,
                        'recreation_preserved_both_stores': True,
                        'engine_restart_restored_all_services_and_publication': True,
                        'manifests': {name: digest for name, (_, digest) in pins.items()}})
