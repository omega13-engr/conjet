"""Isolated CLI smoke cases. These do not confer Docker comparison credit."""

import json
import re
import runpy
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from . import cleanup_cli
from .identity import SCRATCH
from .native_cold import METADATA_CASES, run_case
from .run import CaseSession
from .workloads import ALPINE

SMOKE_CASES = ('native-run', 'container-lifecycle', 'volume-network', 'compose-amd64')
CLI_CASES = (*SMOKE_CASES, 'container-ops', 'image-ops', 'compose-project', 'buildx-bake', 'context-ops',
             *METADATA_CASES, 'stop-timeout', *cleanup_cli.CASES)


def metadata_seconds(progress: str, base: str) -> float | None:
    """Read BuildKit's plain progress time for this base, ignoring interleaved steps."""
    marker = f'load metadata for docker.io/library/{base}'
    step = None
    for line in progress.splitlines():
        number, _, detail = line.strip().partition(' ')
        if detail.endswith('] ' + marker) and re.fullmatch(r'#\d+', number):
            step = number
        elif number == step:
            done = re.fullmatch(r'DONE (\d+(?:\.\d+)?)s', detail)
            if done:
                return float(done[1])
    return None


def run(app, clients):
    launch = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'native-fresh-buildx.py'))
    results = {}
    with TemporaryDirectory(dir=SCRATCH, prefix='cli-results-') as directory:
        for profile in SMOKE_CASES:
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
        try:
            result = session.run_host(args, env=env, text=True, cwd=context,
                                      timeout=work_deadline - time.monotonic())
        except subprocess.TimeoutExpired as error:
            if profile not in METADATA_CASES:
                raise
            # These isolated Dockerfiles contain only a public FROM and a LABEL.
            # Keep the final BuildKit progress lines when the CLI is cancelled.
            progress = '\n'.join(
                tail.decode(errors='replace') if isinstance(tail, bytes) else tail
                for tail in (stream[-1024:] for stream in (error.stdout, error.stderr) if stream)
            )
            raise TimeoutError(f'CLI deadline during {args[:6]}: {progress}') from error
        except TimeoutError as error:
            raise TimeoutError(f'CLI deadline during {args[:6]}') from error
        if result.returncode:
            raise RuntimeError(f'{args[:6]} exited {result.returncode}: {result.stderr[-1500:]}')
        return result

    if profile in cleanup_cli.CASES:
        cleanup_cli.exercise(profile, command, context, connection.endpoint)
        passed = True
    elif profile == 'native-run':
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
    elif profile == 'stop-timeout':
        command('docker', 'run', '--detach', '--network=none', '--name=stop-probe',
                '--pull=never', '--stop-timeout=0', ALPINE, 'sleep', '60')
        command('docker', 'restart', 'stop-probe')
        command('docker', 'stop', 'stop-probe')
        observed = command('docker', 'inspect', '--format={{.Config.StopTimeout}} {{.State.ExitCode}}',
                           'stop-probe')
        command('docker', 'rm', 'stop-probe')
        passed = observed.stdout.strip() == '0 137'
    elif profile == 'container-ops':
        command('docker', 'container', 'run', '--detach', '--name=probe', '--pull=never',
                '--network=none', ALPINE, 'sleep', '30')
        command('docker', 'container', 'rename', 'probe', 'renamed')
        command('docker', 'container', 'exec', '--env=MSG=exec-ok', 'renamed',
                'sh', '-ec', 'echo "$MSG" >/tmp/marker')
        command('docker', 'container', 'cp', 'renamed:/tmp/marker', 'marker')
        state = command('docker', 'inspect', '--type=container', '--format={{.State.Running}}', 'renamed')
        command('docker', 'container', 'stop', '--timeout=1', 'renamed')
        command('docker', 'container', 'rm', 'renamed')
        passed = state.stdout.strip() == 'true' and (context / 'marker').read_text().strip() == 'exec-ok'
    elif profile == 'image-ops':
        command('docker', 'image', 'tag', ALPINE, 'probe:local')
        listed = command('docker', 'image', 'ls', '--quiet', '--no-trunc', 'probe:local')
        inspected = command('docker', 'image', 'inspect', '--format={{.Id}}', 'probe:local')
        command('docker', 'image', 'history', '--no-trunc', 'probe:local')
        command('docker', 'image', 'rm', 'probe:local')
        passed = bool(listed.stdout.strip()) and listed.stdout.strip() == inspected.stdout.strip()
    elif profile == 'compose-project':
        (context / 'compose.yaml').write_text(
            f'services:\n  probe:\n    image: {ALPINE}\n    network_mode: none\n'
            '    command: ["sleep", "30"]\n    pull_policy: never\n')
        compose = ['docker', 'compose', '--project-name=cli-probe', '--file=compose.yaml']
        services = command(*compose, 'config', '--services')
        command(*compose, 'up', '--detach', '--no-build', '--pull=never')
        running = command(*compose, 'ps', '--services', '--status=running')
        output = command(*compose, 'exec', '-T', 'probe', 'echo', 'compose-ok')
        command(*compose, 'logs', '--no-color', '--tail=1')
        command(*compose, 'down', '--volumes', '--timeout=1')
        passed = (services.stdout.strip() == running.stdout.strip() == 'probe'
                  and output.stdout.strip() == 'compose-ok')
    elif profile == 'buildx-bake':
        (context / 'Dockerfile').write_text('FROM scratch\nCOPY marker /marker\n')
        (context / 'marker').write_text('export-ok')
        (context / 'compose.yaml').write_text('services:\n  probe:\n    build: .\n')
        command('docker', 'buildx', 'inspect', 'default')
        command('docker', 'buildx', 'bake', '--builder=default', '--file=compose.yaml',
                '--progress=plain', '--set', 'probe.output=type=local,dest=out', 'probe')
        passed = (context / 'out/marker').read_text() == 'export-ok'
    elif profile == 'context-ops':
        command('docker', 'context', 'create', 'probe', '--docker', 'host=' + env['DOCKER_HOST'])
        listed = command('docker', 'context', 'ls', '--format={{.Name}}')
        host = command('docker', 'context', 'inspect', '--format={{.Endpoints.docker.Host}}', 'probe')
        command('docker', 'context', 'rm', 'probe')
        passed = 'probe' in listed.stdout.splitlines() and host.stdout.strip() == env['DOCKER_HOST']
    elif profile == 'ubuntu-metadata':
        # Force resolution of the user's multi-platform base without running apt.
        base = 'ubuntu:24.04@sha256:9a04f13b3f80ef056361e30868593b1cfd2279fe19e4081cb93a90bf56819d6a'
        (context / 'Dockerfile').write_text(f'FROM {base}\nLABEL conjet.probe=metadata\n')
        output = command('docker', 'buildx', 'build', '--builder=default', '--progress=plain',
                         '--platform=linux/amd64', '--pull', '--output=type=cacheonly', '.')
        passed = 'load metadata for docker.io/library/' + base in output.stdout + output.stderr
    elif profile in ('docker-build-metadata', 'compose-build-metadata'):
        # Exercise mutable tag resolution and the actual exported image through
        # both entry points, separately from the pinned Buildx metadata check.
        base = 'alpine:3.20'
        (context / 'Dockerfile').write_text(f'FROM {base}\nLABEL conjet.probe=metadata\n')
        image = 'conjet-metadata:local'
        if profile == 'docker-build-metadata':
            output = command('docker', 'build', '--progress=plain', '--pull', '-t', image, '.')
        else:
            (context / 'compose.yaml').write_text(
                f'services:\n  probe:\n    build: .\n    image: {image}\n')
            output = command('docker', 'compose', '--progress=plain', 'build', '--pull')
        label = command('docker', 'image', 'inspect', '--format',
                        '{{index .Config.Labels "conjet.probe"}}', image)
        passed = ('load metadata for docker.io/library/' + base in output.stdout + output.stderr
                  and label.stdout.strip() == 'metadata')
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
    if profile in METADATA_CASES:
        row['buildkit_metadata_seconds'] = metadata_seconds(output.stdout + '\n' + output.stderr, base)
    return {'endpoint_verified_after': True, 'cases': {profile: row}}
