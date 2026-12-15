"""Build the pinned Testcontainers clients from checked-out sources for a private lane."""
import importlib.metadata
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

try:
    from compatibility.identity import private_directory
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from identity import private_directory


SOURCES = Path(__file__).resolve().parents[1] / 'clients' / 'dc074'
RUNNER_ENV = 'CONJET_COMPAT_TESTCONTAINERS_SDK_ROOT'


def probe_timeout(session, limit):
    # Leave time to kill and wait for all groups before the runner's work alarm.
    remaining = session.remaining_timeout(limit + 0.25) - 0.25
    if remaining <= 0:
        raise TimeoutError('no SDK probe time left before cleanup')
    return remaining


def start_probe(stack, session, command, home, env):
    """Register cancellation before allowing the case alarm to interrupt launch."""
    def reap(process):
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=session.remaining_timeout(1))

    # Separate files avoid filling an unattended pipe during the other builds.
    stdout = stack.enter_context((home / 'stdout').open('w+'))
    stderr = stack.enter_context((home / 'stderr').open('w+'))
    deadline = time.monotonic() + probe_timeout(session, 45)
    mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGALRM})
    try:
        process = subprocess.Popen(command, cwd=home, env=env, stdout=stdout, stderr=stderr,
                                   start_new_session=True)
        stack.callback(reap, process)
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, mask)

    def finish():
        status = process.wait(timeout=max(0, deadline - time.monotonic()))
        stdout.seek(0)
        stderr.seek(0)
        return subprocess.CompletedProcess(command, status, stdout.read(), stderr.read())

    return finish


def clients(test, scratch):
    """Each SDK gets explicit runtime inputs. Network access is confined by the caller."""
    sdk = private_directory(Path(os.environ[RUNNER_ENV]).resolve(strict=True))
    jvm = Path('/usr/bin/java')
    jcp = (sdk / 'java/classpath').read_text().strip()
    jars = [Path(item).resolve(strict=True) for item in jcp.split(os.pathsep)]
    test.assertTrue(jars and all(item.is_relative_to(sdk / 'java-repository') and item.suffix == '.jar'
                                 for item in jars))
    test.assertIn('testcontainers-2.0.2.jar', [item.name for item in jars])
    yield 'java', '2.0.2', [jvm, '-Dapi.version=1.44', '-Duser.home=' + str(scratch / 'java'),
                           '-Djava.io.tmpdir=' + str(scratch / 'java'), '--class-path', jcp,
                           SOURCES / 'NetworkProbe.java'], {}

    node = shutil.which('node')
    test.assertIsNotNone(node)
    package = Path(os.environ['CONJET_COMPAT_TESTCONTAINERS_PACKAGE']).resolve(strict=True)
    test.assertTrue(package.is_relative_to(sdk.parent))
    test.assertEqual(json.loads(package.read_text())['version'], '12.2.2')
    yield 'node', '12.2.2', [node, SOURCES / 'network-probe.cjs', package], {}

    target = sdk / 'python'
    distributions = {dist.metadata['Name']: dist.version
                     for dist in importlib.metadata.distributions(path=[str(target)])}
    test.assertEqual(distributions.get('testcontainers'), '4.13.2')
    test.assertEqual(distributions.get('docker'), '7.1.0')
    yield 'python', '4.13.2', [sys.executable, '-B', SOURCES / 'network_probe.py'], {'PYTHONPATH': str(target)}

    def build(command, root, env):
        result = test.compatibility.run_host(command, cwd=root, env={
            'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(scratch),
            'TMPDIR': str(scratch), **env,
        }, text=True, timeout=probe_timeout(test.compatibility, 120))
        test.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    go = scratch / 'go'
    go.mkdir()
    for name in ('go.mod', 'go.sum', 'main.go'):
        shutil.copyfile(SOURCES / name, go / name)
    binary = go / 'network-probe'
    build(['/opt/homebrew/bin/go', 'build', '-p=2', '-mod=readonly', '-trimpath', '-o', binary, '.'], go, {
        'CGO_ENABLED': '0', 'GOTOOLCHAIN': 'local', 'GOPROXY': 'off', 'GOSUMDB': 'off',
        'GOPATH': str(sdk / 'go-path'), 'GOCACHE': str(sdk / 'go-cache'),
    })
    yield 'go', '0.40.0', [binary], {}

    csharp = scratch / 'dotnet'
    csharp.mkdir()
    for name in ('NetworkProbe.csproj', 'packages.lock.json', 'Program.cs'):
        shutil.copyfile(SOURCES / name, csharp / name)
    runner = sdk / 'dotnet/dotnet'
    env = {'DOTNET_CLI_HOME': str(scratch), 'DOTNET_CLI_TELEMETRY_OPTOUT': '1',
           'DOTNET_NOLOGO': '1', 'DOTNET_MULTILEVEL_LOOKUP': '0',
           'DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE': 'true',
           'DOTNET_CLI_USE_MSBUILD_SERVER': '0',
           'NUGET_PACKAGES': str(sdk / 'nuget')}
    build([runner, 'build', '--configuration', 'Release', '-p:RestoreSources=' + str(sdk / 'nuget'),
           '-p:RestoreLockedMode=true', '-p:NuGetAudit=false',
           '--disable-build-servers', '-p:UseSharedCompilation=false'], csharp, env)
    yield 'dotnet', '4.9.0', [runner, csharp / 'bin/Release/net8.0/NetworkProbe.dll'], env
