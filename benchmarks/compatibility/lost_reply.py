"""Narrow fault injection for one disposable workload's exec reply."""

from contextlib import contextmanager
import json
from pathlib import Path
import re
import runpy
import subprocess
import time

from .identity import socket_stat


def reference_probe(guest, remote_dir, report):
    @contextmanager
    def suspend(session, identifier, workload, command):
        session.connection.connect()
        session.connection.close()
        assert session.connection.server_version['platform'] == 'Docker Engine - Community'
        assert re.fullmatch(r'[0-9a-f]{64}', identifier)
        assert type(workload) is int and workload > 1
        assert command == ['/bin/echo', 'conjet-owned-daemon-reply']

        def proc_status(pid):
            data = guest('sudo', '-n', 'cat', f'/proc/{pid}/status', timeout=5)
            return dict(line.split(':', 1) for line in data.splitlines() if ':' in line)

        expected_executable = f'{remote_dir}/docker/containerd-shim-runc-v2'
        shim = proc_status(workload)['PPid'].strip()
        assert shim.isdecimal() and int(shim) > 1
        assert guest('sudo', '-n', 'readlink', f'/proc/{shim}/exe', timeout=5) == expected_executable
        cmdline = guest('sudo', '-n', 'cat', f'/proc/{shim}/cmdline', timeout=5).rstrip('\0').split('\0')
        assert '-id' in cmdline and cmdline[cmdline.index('-id') + 1] == identifier
        assert '-namespace' in cmdline and cmdline[cmdline.index('-namespace') + 1] == 'moby'
        before = guest('sudo', '-n', 'cat', f'/proc/{shim}/stat', timeout=5).rsplit(') ', 1)[1].split()[19]

        def same_shim():
            stat = guest('sudo', '-n', 'cat', f'/proc/{shim}/stat', timeout=5).rsplit(') ', 1)[1].split()
            assert stat[19] == before
            return stat[0]

        def state_is(stopped):
            deadline = time.monotonic() + 4
            while (same_shim() == 'T') != stopped:
                if time.monotonic() >= deadline:
                    raise RuntimeError('guest shim did not change its operating state')
                time.sleep(0.05)

        guest('sudo', '-n', 'kill', '-STOP', shim, timeout=5)
        try:
            state_is(True)
            report['lost_guest_reply_fixture'] = {'verified_workload_shim_stopped': True}
            yield
        finally:
            assert same_shim() == 'T'
            guest('sudo', '-n', 'kill', '-CONT', shim, timeout=5)
            state_is(False)
            report['lost_guest_reply_fixture']['verified_workload_shim_resumed'] = True

    return suspend



def configure_native(env):
    if 'CONJET_NATIVE_QUALIFICATION' in env:
        env['CONJET_NATIVE_COMPAT_LOST_EXEC_REPLY'] = '1'
    else:
        env['CONJET_NATIVE_QUALIFICATION'] = 'compatibility-reply-loss'

def native_probe(program, report):
    native = runpy.run_path(str(program.with_name('native-oci-live-install.py')))

    @contextmanager
    def suppress(session, identifier, _workload, command):
        docker = session.connection
        docker.connect()
        docker.close()
        assert docker.server_version['platform'] == 'Conjet Native OCI'
        assert re.fullmatch(r'[0-9a-f]{64}', identifier)
        assert command == ['/bin/echo', 'conjet-owned-daemon-reply']
        root = docker.root
        record = root / 'h/logs/native-boot.jsonl'
        assert record.resolve(strict=True) == record
        with record.open('rb') as source:
            data = source.readline(64 * 1024 + 1)
        assert data.endswith(b'\n') and len(data) <= 64 * 1024
        ready = json.loads(data)
        location, pid = Path(ready['session']), ready['pid']
        assert type(pid) is int and pid > 1 and location.parent == root / 'h/run'
        assert location.resolve(strict=True) == location
        child = subprocess.run(['/bin/ps', '-p', str(pid), '-o', 'comm='],
                               capture_output=True, text=True, timeout=5, check=True).stdout.strip()
        assert Path(child).resolve(strict=True) == Path(docker.identity.peer_path)

        def observed():
            socket_stat(location / 'native-launch.sock', root, docker.forbidden)
            with native['channel'](location, pid) as (channel, _boot):
                return native['inspect'](channel)['lost_exec_reply_observed']

        assert observed() is False
        yield
        assert observed() is True
        report['lost_guest_reply_fixture'] = {'missed_reply_proved_by_identified_guest': True,
                                              'fixture_consumed_once': True}

    return suppress
