"""Run official Docker and Compose exec clients with a macOS pseudo-terminal."""

from contextlib import contextmanager
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time
import unittest
import uuid

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout

from support import API, alpine

CLIENTS = {
    'docker': ('/opt/homebrew/bin/docker',
               'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'),
    'compose': ('/opt/homebrew/lib/docker/cli-plugins/docker-compose',
                'ef7a33cebc1cc798a9d56d941ad4ba603499051df1bbc2f460aef3b6f3c9f559'),
}


class Terminal:
    def __init__(self, fd, process):
        self.fd = fd
        self.process = process
        self.output = bytearray()

    def read_until(self, marker):
        deadline = time.monotonic() + remaining_case_timeout(8)
        while marker not in self.output:
            if len(self.output) >= 8192:
                raise AssertionError('terminal output exceeded 8192 bytes')
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([self.fd], [], [], left)[0]:
                raise AssertionError(f'waiting for {marker!r}, got {bytes(self.output)!r}')
            try:
                data = os.read(self.fd, 1024)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b''
            if not data:
                status = self.process.wait(timeout=remaining_case_timeout(3))
                raise AssertionError(f'terminal exited {status} before {marker!r}, got {bytes(self.output)!r}')
            self.output.extend(data)


def resize(fd, rows, columns):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))


def kill_group(process):
    if process.poll() is None:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except (PermissionError, ProcessLookupError):
            if process.poll() is None:
                raise
    return process.wait(timeout=remaining_case_timeout(3))


@contextmanager
def terminal(args, env, root):
    master, slave = pty.openpty()
    try:
        try:
            resize(slave, 24, 80)
            process = subprocess.Popen(args, cwd=root, env=env, stdin=slave, stdout=slave,
                                       stderr=slave, start_new_session=True)
        finally:
            os.close(slave)
        try:
            yield Terminal(master, process)
        finally:
            kill_group(process)
    finally:
        os.close(master)


class CompatibilityTests(unittest.TestCase):
    def test_official_clients(self):
        session = self.compatibility
        connection = session.connection
        project = 'conjet-exec-' + uuid.uuid4().hex[:12]
        hashes = {}
        for name, (path, expected) in CLIENTS.items():
            with Path(path).open('rb') as stream:
                hashes[name] = hashlib.file_digest(stream, 'sha256').hexdigest()
            self.assertEqual(hashes[name], expected, f'unexpected {name} client digest')

        with alpine(self, session) as image, tempfile.TemporaryDirectory(dir=connection.root) as scratch:
            root = Path(scratch)
            config = root / 'config'
            plugins = config / 'cli-plugins'
            plugins.mkdir(parents=True)
            (plugins / 'docker-compose').symlink_to(CLIENTS['compose'][0])
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                   'TMPDIR': str(root)}
            docker = [CLIENTS['docker'][0], '--host', f'unix://{connection.endpoint}']
            compose = [*docker, 'compose', '--ansi', 'never', '--project-name', project]
            (root / 'compose.yaml').write_text(json.dumps({'services': {'probe': {
                'image': image, 'container_name': project, 'network_mode': 'none',
                'command': ['/bin/sleep', '110'],
            }}}))

            def verify():
                peer = connection.peer(timeout=remaining_case_timeout(5))
                try:
                    peer.connect()
                finally:
                    peer.close()

            def call(args, *, input=None):
                verify()
                result = session.run_host(args, cwd=root, env=env, input=input,
                                          stdin=subprocess.PIPE if input is not None else subprocess.DEVNULL,
                                          timeout=15)
                verify()
                return result

            def checked(args):
                result = call(args)
                self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
                return result.stdout

            before = call([*docker, 'version', '--format', '{{.Client.APIVersion}} {{.Server.APIVersion}}'])
            self.assertEqual(before.returncode, 0, before.stderr)
            self.assertRegex(before.stdout, rb'^1\.\d+ 1\.\d+\n$')
            negotiated, server_max = before.stdout.decode().split()
            session.runtime_measurements['api'] = {'negotiated': negotiated, 'server_max': server_max}
            try:
                checked([*compose, 'up', '--detach', '--pull', 'never'])
                clients = []
                for kind, base in (('docker', [*docker, 'exec', '-it', project]),
                                   ('compose', [*compose, 'exec', 'probe'])):
                    with self.subTest(client=kind):
                        self.check_terminal(base, env, root, verify)
                        self.check_disconnect(base, docker, project, kind, env, root, verify, call)
                        clients.append(kind)

                alias = checked([*docker, 'container', 'exec', project, '/bin/busybox', 'printf', 'alias'])
                self.assertEqual(alias, b'alias')
                result = call([*compose, 'exec', '-T', 'probe', '/bin/sh', '-c',
                               'test ! -t 0 && test ! -t 1 && test ! -t 2 || exit 41; '
                               'cat; printf eof; printf separate >&2; exit 19'], input=b'input\n')
                self.assertEqual((result.returncode, result.stdout, result.stderr),
                                 (19, b'input\neof', b'separate'))
            finally:
                checked([*compose, 'down', '--timeout', '0'])
        session.record({'clients': hashes, 'tty_inputs': clients,
                        'terminal_sizes': [[24, 80], [37, 119]], 'ctrl_c_exit': 130,
                        'disconnected_exec_survived_and_reaped': clients, 'pipe_exit': 19, 'stdin_eof': True,
                        'pipe_stdout': 'input\neof', 'pipe_stderr': 'separate', 'container_exec_alias': True})

    def check_terminal(self, args, env, root, verify):
        verify()
        with terminal([*args, '/bin/sh', '-c', r'''
            test -t 0 && test -t 1 && test -t 2 || exit 40
            stty -echo || exit 41
            printf 'ready:%s\n' "$(stty size)"
            IFS= read -r line || exit 42
            printf 'input:%s\n' "$line"
            while [ "$(stty size)" != '37 119' ]; do sleep 0.05; done
            printf 'resized:%s\n' "$(stty size)"
            exec sleep 45
        '''], env, root) as tty:
            tty.read_until(b'ready:24 80\r\n')
            os.write(tty.fd, b'conjet-probe\n')
            tty.read_until(b'input:conjet-probe\r\n')
            resize(tty.fd, 37, 119)
            os.killpg(tty.process.pid, signal.SIGWINCH)
            tty.read_until(b'resized:37 119\r\n')
            os.write(tty.fd, b'\x03')
            self.assertEqual(tty.process.wait(timeout=remaining_case_timeout(8)), 130, tty.output)
        verify()

    def check_disconnect(self, args, docker, project, kind, env, root, verify, call):
        verify()
        witness = '/tmp/conjet-disconnect-' + kind
        with terminal([*args, '/bin/sh', '-c',
                       'printf "pid:%s\\n" "$$"; sleep 4; printf complete >"$1"',
                       'fixture', witness], env, root) as tty:
            tty.read_until(b'pid:')
            tty.read_until(b'\r\n')
            line, = [line for line in tty.output.splitlines() if line.startswith(b'pid:')]
            pid = line.partition(b':')[2].decode()
            self.assertTrue(pid.isascii() and pid.isdecimal() and int(pid) > 1, line)
            self.assertEqual(kill_group(tty.process), -signal.SIGKILL)

        def observe():
            result = call([*docker, 'exec', project, '/bin/sh', '-c',
                           'if kill -0 "$1" 2>/dev/null; then printf alive; '
                           'else cat "$2"; fi', 'probe', pid, witness])
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout

        self.assertEqual(observe(), b'alive')
        deadline = time.monotonic() + remaining_case_timeout(8)
        while (state := observe()) != b'complete':
            self.assertEqual(state, b'alive')
            self.assertLess(time.monotonic(), deadline, 'guest exec still exists after its command exited')
            time.sleep(0.1)
