"""Ecosystem conformance fixtures and pending contracts."""

from contextlib import ExitStack, contextmanager
import hashlib
import http.client
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time
import unittest
import uuid

from sdk_clients import clients
from support import API, alpine, container, exec_command, pinned_image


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

        with alpine(self, session) as image, TemporaryDirectory(dir=connection.root) as temporary:
            scratch = Path(temporary)
            for language, version, command, additions in clients(self, scratch):
                with self.subTest(client=language):
                    prefix = 'conjet-tc-' + language + '-' + uuid.uuid4().hex[:12]
                    endpoint = str(connection.endpoint)
                    policy = ('(version 1) (allow default) (deny network-outbound) '
                              '(allow network-outbound (remote unix-socket (path-literal '
                              + json.dumps(endpoint) + ')))')
                    targets = [API + '/containers/' + prefix + '-client',
                               API + '/containers/' + prefix + '-server',
                               API + '/networks/' + prefix + '-net']
                    env = {'HOME': str(scratch), 'TMPDIR': str(scratch),
                           'DOCKER_CONFIG': str(scratch / 'docker-config'),
                           'DOCKER_HOST': 'unix://' + endpoint, 'DOCKER_API_VERSION': '1.44',
                           'TESTCONTAINERS_RYUK_DISABLED': 'true', 'TESTCONTAINERS_CHECKS_DISABLE': 'true',
                           'PATH': '/opt/homebrew/bin:/usr/bin:/bin', **additions}
                    try:
                        connection.connect()
                        connection.close()
                        probe = subprocess.run(
                            ['/usr/bin/sandbox-exec', '-p', policy, *command, image, prefix, start, check],
                            cwd=scratch, env=env, text=True, capture_output=True, timeout=80,
                        )
                        connection.connect()
                        connection.close()
                        self.assertEqual(probe.returncode, 0, probe.stdout + probe.stderr)
                        self.assertEqual(probe.stdout.splitlines().count('fixture-complete'), 1,
                                         probe.stdout + probe.stderr)
                        for path in targets:
                            code, raw = session.request('GET', path + ('/json' if '/containers/' in path else ''))
                            self.assertEqual(code, 404, raw)
                        results[language] = version
                    finally:
                        for path in targets:
                            code, raw = session.request(
                                'DELETE', path + ('?force=true' if '/containers/' in path else ''))
                            self.assertIn(code, (204, 404), raw)
        self.assertEqual(set(results), {'java', 'node', 'python', 'go', 'dotnet'})
        session.record({'clients': results, 'readiness_log_verified': True,
                        'private_alias_response_sha256': hashlib.sha256(b'conjet-sdk-canary\n').hexdigest(),
                        'exec_exit': 19, 'sdk_removal_verified': True})

    def test_devcontainers(self):
        'DC-075: Open a pinned development fixture with mounts, non-root user, exec and rebuild; verify file edits.'
        self.fail('UNIMPLEMENTED DC-075; no runtime compatibility evidence')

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
            with ExitStack() as workloads:
                paths = {}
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
                    path, identifier = workloads.enter_context(
                        container(self, session, prefix + '-' + service, spec))
                    checked('POST', path + '/start', 204)
                    paths[service] = (path, identifier)
                yield paths
            for path, _ in paths.values():
                checked('GET', path + '/json', 404)

        def seed(paths, command, db, redis):
            pg = paths['pg'][0]
            ready = ['/usr/local/bin/pg_isready', '-h', '127.0.0.1', '-U', 'fixture', '-d', 'fixture']
            deadline = time.monotonic() + 30
            while (probe := exec_command(self, session, pg, ready))[0] != 0:
                self.assertLess(time.monotonic(), deadline, probe)
                time.sleep(0.2)
            status, out, err = exec_command(self, session, pg, [
                '/usr/local/bin/psql', '-U', 'fixture', '-d', 'fixture', '-v', 'ON_ERROR_STOP=1',
                '-c', command.format(db=db)])
            self.assertEqual(status, 0, out + err)
            result = exec_command(self, session, paths['redis'][0],
                                  ['/usr/local/bin/redis-cli', 'SET', 'flag', redis])
            self.assertEqual(result, (0, b'OK\n', b''))

        def served(paths, db, redis):
            deadline = time.monotonic() + 30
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
                            stream.settimeout(3)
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
                    error = str(failure)
                if time.monotonic() >= deadline:
                    details = {}
                    for service, (path, _) in paths.items():
                        model = json.loads(checked('GET', path + '/json', 200))
                        code, logs = session.request('GET', path + '/logs?stdout=true&stderr=true')
                        details[service] = (model['State'], code, logs[-4096:])
                    self.fail(f'reverse proxy did not serve the expected response: {error}; {details!r}')
                time.sleep(0.2)
            for path, identifier in paths.values():
                info = json.loads(checked('GET', path + '/json', 200))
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
