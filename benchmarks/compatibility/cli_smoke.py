"""Offline CLI smoke cases. These do not confer Docker comparison credit."""

import json
import runpy
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from .identity import SCRATCH
from .native_cold import run_case
from .run import CaseSession
from .workloads import ALPINE


def run(app, clients):
    launch = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'native-fresh-buildx.py'))
    results = {}
    with TemporaryDirectory(dir=SCRATCH, prefix='cli-results-') as directory:
        for profile in ('native-run', 'container-lifecycle', 'volume-network', 'compose-amd64'):
            args = SimpleNamespace(app=app, compatibility_profile=profile,
                                   evidence=Path(directory) / f'{profile}.json',
                                   **{key: Path(value[0]) for key, value in clients.items()})
            run_case(args, launch['LAUNCH'], launch['production'], fixture=fixture)
            report = json.loads(args.evidence.read_text())
            results[profile] = report
            if not report['runtime_cleanup'] or not report.get('production_unchanged'):
                break
    return results


def fixture(profile, connection, core, identity, *, work_deadline, **options):
    started = time.monotonic()
    session = CaseSession(connection)
    root = connection.root
    context = root / 'probe'
    context.mkdir()
    env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(root),
           'TMPDIR': str(root / 'tmp'), 'DOCKER_CONFIG': str(root / 'docker'),
           'DOCKER_HOST': 'unix://' + str(connection.endpoint)}

    commands = []

    def command(*args):
        commands.append([str(arg) for arg in args])
        connection.connect()
        connection.close()
        result = session.run_host(args, env=env, text=True, cwd=context,
                                  timeout=work_deadline - time.monotonic())
        if result.returncode:
            raise RuntimeError(f'{args[:3]} exited {result.returncode}: {result.stderr[-1500:]}')
        return result

    if profile == 'native-run':
        output = command('docker', 'run', '--rm', '--pull=never', '--network=none',
                         '--platform=linux/arm64', '--env', 'PROBE=native-ok',
                         '--workdir=/tmp', '--user=0:0', '--label', 'conjet.probe=yes',
                         '--cpus=1', '--memory=64m', '--pids-limit=32',
                         '--entrypoint=/bin/sh', ALPINE, '-ec', 'test "$PWD" = /tmp; echo "$PROBE"')
        passed = output.stdout.strip() == 'native-ok'
    elif profile == 'container-lifecycle':
        command('docker', 'version', '--format={{.Server.Version}}')
        created = command('docker', 'create', '--name=probe', '--pull=never', '--network=none',
                          '--label=conjet.probe=yes', ALPINE, 'echo', 'lifecycle-ok')
        command('docker', 'start', 'probe')
        status = command('docker', 'wait', 'probe')
        logs = command('docker', 'logs', '--tail=1', 'probe')
        listing = command('docker', 'ps', '--all', '--quiet', '--no-trunc',
                          '--filter=label=conjet.probe=yes')
        command('docker', 'rm', 'probe')
        passed = (status.stdout.strip() == '0' and logs.stdout.strip() == 'lifecycle-ok'
                  and len(created.stdout.strip()) == 64 and listing.stdout.strip() == created.stdout.strip())
    elif profile == 'volume-network':
        command('docker', 'network', 'create', '--driver=bridge', 'probe-net')
        command('docker', 'volume', 'create', '--driver=local', 'probe-data')
        mounted = ['docker', 'run', '--rm', '--pull=never', '--network=probe-net',
                   '--mount=type=volume,src=probe-data,dst=/data', ALPINE]
        command(*mounted, 'sh', '-ec', 'echo volume-ok >/data/marker')
        readback = command(*mounted, 'cat', '/data/marker')
        command('docker', 'volume', 'rm', 'probe-data')
        command('docker', 'network', 'rm', 'probe-net')
        passed = readback.stdout.strip() == 'volume-ok'
    elif profile == 'compose-amd64':
        # A static Linux executable keeps the emulator regression independent of Hub.
        # Build with the same LLVM and Rust toolchain used for the guest.
        (context / 'probe.s').write_text(
            '.globl _start\n_start:\n mov $1,%rax\n mov $1,%rdi\n lea msg(%rip),%rsi\n'
            ' mov $9,%rdx\n syscall\n mov $60,%rax\n xor %edi,%edi\n syscall\nmsg: .ascii "amd64-ok!"\n')
        command('/opt/homebrew/opt/llvm/bin/clang', '--target=x86_64-linux-musl',
                '-c', 'probe.s', '-o', 'probe.o')
        sysroot = Path.home() / '.rustup/toolchains/stable-aarch64-apple-darwin'
        command(sysroot / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld', '-flavor', 'gnu',
                '-static', 'probe.o', '-o', 'probe')
        (context / 'Dockerfile').write_text('FROM scratch\nCOPY probe /probe\nRUN ["/probe"]\n')
        (context / 'compose.yaml').write_text(
            'services:\n  smoke:\n    platform: linux/amd64\n    image: native-smoke:local\n    build: .\n')
        output = command('docker', 'compose', '--progress=plain', 'build')
        arch = command('docker', 'image', 'inspect', '--format={{.Architecture}}', 'native-smoke:local')
        passed = 'amd64-ok!' in output.stdout + output.stderr and arch.stdout.strip() == 'amd64'
    else:
        raise ValueError('unexpected CLI smoke case')
    connection.connect()
    connection.close()
    row = {'elapsed_seconds': time.monotonic() - started, 'passed': passed, 'commands': commands}
    return {'endpoint_verified_after': True, 'cases': {profile: row}}
