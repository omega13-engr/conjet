"""Run the published appliance-to-native upgrade and rollback on a disposable profile."""

from contextlib import contextmanager
import hashlib
import io
import json
from pathlib import Path
import os
import shutil
import signal
import stat
import socket
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import time
import tomllib

from .identity import DockerConnection, SCRATCH, production_sockets, sha256 as digest
from .run import preparation_deadline, remaining_case_timeout

TOOLS = Path('Contents/Resources/ConjetTools')
CORE = TOOLS / 'ConjetCoreVMM/Conjet Core'
RELEASE_FILES = {
    'conjet-3.0.0-macos-arm64.dmg': 'abd9d29724920f957a13ac5277b2458637ee6ad89b66e45004b30c96b29b1eb6',
    'conjet-linux-6.12.86-aarch64-Image': 'efc2fc2150594bcd481b81ee24fe3f2c96360ea7507b4e71a28bbcf077b379b1',
    'conjet-ubuntu-24.04-rootfs-aarch64-docker.raw.gz': '8f8f22e6f57a4c08ead9c7ede95c012b609c6177ca275463e67c4a9372570cc2',
    'installed/Conjet.app/Contents/MacOS/Conjet': 'f2cc9ca4fd3ed0b7de44bafc52d35fc886644b58405e7ffbfa9b4546d084a854',
    str(Path('installed/Conjet.app') / TOOLS / 'conjet'):
        'b2099e983b8df3a3fb4776b4d4455ec3065d6dc05c7a5c9cd06edb4a9e904095',
    str(Path('installed/Conjet.app') / TOOLS / 'conjetd'):
        '0b704e2ff749e68369dd75cbf4a6d9fc2ad83ca5b1c03a054692140c8086657e',
    str(Path('installed/Conjet.app') / CORE):
        '6238cc495e1d2cdca888074a83dcc59a52b4a1f2feb4e7ec50c67abb5c316a4e',
}
EPOCHS = (
    'published-original', 'candidate-appliance', 'candidate-native',
    'candidate-native-reopened', 'candidate-reset-appliance-selection', 'published-rollback',
)
SWITCHED = {'candidate-native', 'candidate-reset-appliance-selection'}


def make_archive(candidate, target):
    boot = candidate / CORE.parent / 'NativeCore'
    layout = boot / 'BootOCI/blobs/sha256'
    manifest = (boot / 'boot-image').read_text().strip().rsplit('@sha256:', 1)[1]

    def payload(checksum):
        filename = checksum.removeprefix('sha256:')
        assert len(filename) == 64
        data = (layout / filename).read_bytes()
        assert hashlib.sha256(data).hexdigest() == filename
        return data

    image = json.loads(payload(manifest))
    config_digest = image['config']['digest']
    config = payload(config_digest)
    assert json.loads(config)['architecture'] == 'arm64'
    with tarfile.open(target, 'x', format=tarfile.USTAR_FORMAT) as archive:
        def add(name, data):
            member = tarfile.TarInfo(name)
            member.size = len(data)
            archive.addfile(member, io.BytesIO(data))

        config_file = config_digest.removeprefix('sha256:') + '.json'
        add(config_file, config)
        layers = []
        for index, descriptor in enumerate(image['layers']):
            data = payload(descriptor['digest'])
            name = f'layer-{index}.tar'
            add(name, data)
            layers.append(name)
        add('manifest.json', json.dumps([{'Config': config_file,
                                          'RepoTags': ['conjet-rollback-fixture:local'],
                                          'Layers': layers}]).encode())
    return config_digest


def wait(check, duration, label):
    deadline = time.monotonic() + remaining_case_timeout(duration)
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.05)
    raise RuntimeError(label + ' did not reach ready state')


def remove_stale_published_socket(path, profile):
    if path.parent != profile / 'run' or path.parent.resolve(strict=True) != path.parent:
        raise RuntimeError('stale socket is outside the isolated published profile')
    try:
        before = path.lstat()
    except FileNotFoundError:
        return False
    if not stat.S_ISSOCK(before.st_mode) or before.st_uid != os.geteuid() or before.st_nlink != 1:
        raise RuntimeError('stale socket is not an owned Unix endpoint')
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
        probe.settimeout(0.5)
        try:
            probe.connect(str(path))
        except ConnectionRefusedError:
            pass
        else:
            raise RuntimeError('published socket still has a listener')
    after = path.lstat()
    if (after.st_dev, after.st_ino) != (before.st_dev, before.st_ino):
        raise RuntimeError('published socket identity changed')
    path.unlink()
    return True


def qualify(root, report, baseline, candidate, docker, launch, peer_pid):
    old = root / 'o' / 'Conjet.app'
    new = root / 'n' / 'Conjet.app'
    for installed, staged in ((baseline / 'installed/Conjet.app', old), (candidate, new)):
        shutil.copytree(installed, staged, symlinks=True)
        subprocess.run(['/usr/bin/codesign', '--verify', '--deep', '--strict', staged], check=True,
                       capture_output=True, timeout=remaining_case_timeout(10))
    home, config, temp = (root / part for part in ('h', 'd', 't'))
    for path in (home, config, temp):
        path.mkdir(mode=0o700)
    endpoint, control = home / 'run/docker.sock', home / 'run/conjetd.sock'
    env = {'HOME': str(home), 'CONJET_HOME': str(home), 'DOCKER_CONFIG': str(config),
           'DOCKER_HOST': 'unix://' + str(endpoint), 'TMPDIR': str(temp),
           'CONJET_DISABLE_MENU_BAR_APP': '1', 'CONJET_DISABLE_BACKGROUND_SERVICE_REGISTRATION': '1',
           'PATH': '/opt/homebrew/bin:/usr/bin:/bin'}
    settings = home / 'config.toml'
    settings.write_text('[vm]\nruntime = "docker"\nbackend = "hvf-experimental"\n'
                        'cpus = 2\nmemory_mib = 4096\ndisk_gib = 16\n'
                        'enable_host_mounts = false\nenable_removable_host_mounts = false\n'
                        '[ssh]\nenabled = false\nallow_tcp_fallback = false\n'
                        '[network]\negress_mode = "host"\n')
    report['engine_epochs'] = []
    report['cli_events'] = []
    report['epoch_cleanup'] = []

    def cli(app, label, *args, timeout=120):
        result = subprocess.run([app / TOOLS / 'conjet', *args], cwd=root, env=env,
                                text=True, capture_output=True, timeout=remaining_case_timeout(timeout))
        row = {'label': label, 'code': result.returncode, 'stdout': result.stdout[-4096:],
               'stderr': result.stderr[-4096:]}
        report['cli_events'].append(row)
        if result.returncode:
            raise RuntimeError(label + ': ' + result.stderr[-512:])
        return result.stdout

    cli(old, 'import-published-appliance', 'vm', 'fetch-conjet-core', '--image',
        baseline / 'conjet-ubuntu-24.04-rootfs-aarch64-docker.raw.gz', '--kernel',
        baseline / 'conjet-linux-6.12.86-aarch64-Image', '--name', 'owned-rollback', '--json')
    manifest = json.loads((home / 'state/vm/manifest.json').read_text())
    legacy_disks = [Path(manifest[key]).resolve(strict=True) for key in ('rootDiskPath', 'dataDiskPath')]
    assert all(path.parent == home / 'state/vm' for path in legacy_disks)
    native_disk = home / 'run/native-data/volume.raw'
    image_tar = root / 'probe.tar'
    image_digest = make_archive(new, image_tar)
    image_tag = 'conjet-rollback-fixture:local'
    forbidden = production_sockets(docker)
    volume = 'conjet-upgrade-state'
    appliance_payload = 'owned-release-appliance-rollback-proof'
    native_payload = 'owned-release-native-rollback-proof'

    @contextmanager
    def epoch(app, label, runtime):
        assert not control.exists() and not endpoint.exists()
        server = app / TOOLS / 'conjetd'
        before_start = tomllib.loads(settings.read_text())
        assert before_start['ssh']['enabled'] is False
        assert before_start['vm']['enable_host_mounts'] is False
        switches = before_start['vm']['runtime'] != runtime
        process = None
        daemon_pid = None
        running = False

        def owned_daemon():
            if not control.is_socket():
                return None
            try:
                found = peer_pid(control)
            except OSError:
                return None
            return found if launch['processes']().get(found) == server else None

        try:
            if not switches:
                with (root / (label + '.daemon.log')).open('x') as log:
                    process = subprocess.Popen([server, '--serve'], cwd=root, env=env, stdout=log, stderr=log)
                daemon_pid = wait(owned_daemon, 15, 'private Conjet daemon')
                assert daemon_pid == process.pid
                launch['daemon_request'](control, daemon_pid, 'ping')
            # Runtime selection must occur before starting any daemon. For
            # these two epochs the installed CLI starts its own private child.
            cli(app, label, 'start', '--runtime', runtime, '--wait', 'docker', '--json', timeout=360)
            daemon_pid = wait(owned_daemon, 15, 'CLI-owned private Conjet daemon')
            launch['daemon_request'](control, daemon_pid, 'ping')
            after_start = tomllib.loads(settings.read_text())
            assert after_start['vm']['runtime'] == runtime
            assert after_start['ssh']['enabled'] is False
            running = True
            wait(lambda: endpoint.is_socket(), 30, 'private Docker endpoint')
            pid = peer_pid(endpoint)
            location = app / CORE
            connection = DockerConnection(endpoint, root, forbidden, pid)
            identity = connection.capture(location)
            assert ((identity['version'].get('platform') == 'Conjet Native OCI')
                    == (runtime == 'native-docker'))
            report['engine_epochs'].append({'label': label, 'runtime': runtime, 'identity': identity,
                                            'runtime_selected_by_stopped_cli': switches,
                                            'packaged_daemon_sha256': digest(server)})
            yield connection
        finally:
            cleanup = {'label': label, 'cli_spawned_daemon': switches}
            report['epoch_cleanup'].append(cleanup)
            try:
                daemon_pid = owned_daemon() or daemon_pid
                if daemon_pid is not None and launch['processes']().get(daemon_pid) == server:
                    try:
                        launch['daemon_request'](control, daemon_pid, 'vm-stop',
                                                 timeout=remaining_case_timeout(60))
                    except (OSError, ValueError, RuntimeError) as error:
                        if running:
                            cleanup['vm_stop_error'] = str(error)
                if switches and daemon_pid is not None and launch['processes']().get(daemon_pid) == server:
                    try:
                        launch['daemon_request'](control, daemon_pid, 'stop',
                                                 timeout=remaining_case_timeout(30))
                        cleanup['daemon_stop_acknowledged'] = True
                        try:
                            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as wake:
                                wake.settimeout(1)
                                wake.connect(str(control))
                        except (FileNotFoundError, ConnectionRefusedError):
                            pass
                        wait(lambda: launch['processes']().get(daemon_pid) != server, 10,
                             'CLI-spawned daemon exit')
                    except (OSError, ValueError, RuntimeError) as error:
                        cleanup['graceful_stop_error'] = str(error)
            finally:
                try:
                    launch['stop_owned'](process, control, server.parent, cleanup,
                                        request_timeout=remaining_case_timeout(8),
                                        wait_timeout=remaining_case_timeout(3))
                finally:
                    launch['stop_owned'](None, control, (app / CORE).parent, cleanup)
            cleanup['children_reaped'] = not any(
                path.is_relative_to(app) for path in launch['processes']().values())
            if app == old and cleanup['children_reaped'] and not any(
                key in cleanup for key in ('forced_cleanup', 'graceful_stop_error', 'vm_stop_error')
            ):
                cleanup['published_stale_sockets_removed'] = [
                    path.name for path in (control, endpoint)
                    if remove_stale_published_socket(path, home)
                ]
            leftovers = {}
            for path in (control, endpoint):
                try:
                    info = path.lstat()
                except FileNotFoundError:
                    continue
                leftovers[path.name] = {'socket': stat.S_ISSOCK(info.st_mode),
                                        'same_user': info.st_uid == os.geteuid()}
            cleanup['remaining_socket_entries'] = leftovers
            cleanup['sockets_removed'] = not leftovers
            cleanup['exit'] = process.returncode if process is not None else None
            if running and switches and not cleanup.get('daemon_stop_acknowledged'):
                raise RuntimeError(label + ' did not confirm CLI-spawned daemon shutdown')
            if not (cleanup['children_reaped'] and cleanup['sockets_removed']):
                raise RuntimeError(label + ' left a private process or socket')
            if any(key in cleanup for key in ('forced_cleanup', 'graceful_stop_error', 'vm_stop_error')):
                raise RuntimeError(label + ' did not shut down cleanly')

    def docker_command(connection, *args, timeout=45):
        connection.connect()
        connection.close()
        result = subprocess.run([docker, '--config', config, '--host', 'unix://' + str(endpoint), *args],
                                env=env, cwd=root, capture_output=True, text=True,
                                timeout=remaining_case_timeout(timeout))
        connection.connect()
        connection.close()
        if result.returncode != 0:
            raise RuntimeError(result.stderr[-1024:])
        return result.stdout

    def seed_image(connection):
        docker_command(connection, 'image', 'load', '--input', image_tar)
        model, = json.loads(docker_command(connection, 'image', 'inspect', image_tag))
        assert model['Id'] == image_digest

    def write(connection, payload):
        docker_command(connection, 'volume', 'create', volume)
        docker_command(connection, 'run', '--rm', '--network', 'none', '-v', f'{volume}:/data',
                       image_tag, '/bin/sh', '-ec', 'printf "%s\\n" "$1" >/data/proof', 'fixture', payload)

    def verify(connection, payload):
        result = docker_command(connection, 'run', '--rm', '--network', 'none', '-v', f'{volume}:/data',
                                image_tag, '/bin/cat', '/data/proof')
        assert result == payload + '\n'
        return hashlib.sha256(result.encode()).hexdigest()

    outcomes = {}
    with epoch(old, 'published-original', 'docker') as connection:
        seed_image(connection)
        write(connection, appliance_payload)
        outcomes['published_original'] = verify(connection, appliance_payload)
    with epoch(new, 'candidate-appliance', 'docker') as connection:
        outcomes['candidate_appliance'] = verify(connection, appliance_payload)
    before_native = {path.name: digest(path) for path in legacy_disks}
    with epoch(new, 'candidate-native', 'native-docker') as connection:
        seed_image(connection)
        write(connection, native_payload)
        outcomes['candidate_native'] = verify(connection, native_payload)
    assert before_native == {path.name: digest(path) for path in legacy_disks}
    with epoch(new, 'candidate-native-reopened', 'native-docker') as connection:
        outcomes['candidate_native_reopened'] = verify(connection, native_payload)
    assert before_native == {path.name: digest(path) for path in legacy_disks}
    before_rollback = digest(native_disk)
    with epoch(new, 'candidate-reset-appliance-selection', 'docker') as connection:
        outcomes['candidate_selected_appliance'] = verify(connection, appliance_payload)
    with epoch(old, 'published-rollback', 'docker') as connection:
        outcomes['published_rollback'] = verify(connection, appliance_payload)
    assert before_rollback == digest(native_disk)
    assert outcomes['candidate_native'] == outcomes['candidate_native_reopened']
    assert outcomes['published_original'] == outcomes['candidate_appliance']
    assert outcomes['published_original'] == outcomes['candidate_selected_appliance']
    assert outcomes['published_original'] == outcomes['published_rollback']
    assert outcomes['published_original'] != outcomes['candidate_native']
    report['volume_fingerprints'] = outcomes
    report['inactive_appliance_disks_sha256'] = before_native
    report['inactive_native_disk_sha256'] = before_rollback
    owners = launch['processes']()
    assert not any(path.is_relative_to(root) for path in owners.values())


def run_upgrade(baseline, candidate, docker, launch, report, *, started):
    """Run before native startup, leaving at least 60s of DC-079's 300s budget."""
    if not SCRATCH.parents[1].is_mount():
        raise RuntimeError('ExternalSSD is not mounted')
    if signal.getitimer(signal.ITIMER_REAL)[0]:
        raise RuntimeError('cannot nest upgrade rehearsal inside another deadline')

    def interrupt(signum, _frame):
        raise KeyboardInterrupt(signal.Signals(signum).name)

    previous = signal.signal(signal.SIGTERM, interrupt)
    try:
        with preparation_deadline(240, cleanup_reserve=35, started=started):
            return rehearse(baseline, candidate, docker, launch['LAUNCH'], launch['peer_pid'],
                            launch['production'], report)
    finally:
        signal.signal(signal.SIGTERM, previous)


def source_hashes(directory, files):
    result = {}
    for name, relative in files.items():
        path = directory / relative
        if path.resolve(strict=True) != path:
            raise ValueError(f'noncanonical upgrade input: {path}')
        result[name] = digest(path)
    return result


def rehearse(baseline, candidate, docker, launch, peer_pid, production, report):
    witness = {'passed': False, 'temporary_removed': False, 'inputs_unchanged': False}
    report['upgrade_rehearsal'] = witness
    before = production()
    root = None
    release_files = {name: name for name in RELEASE_FILES}
    candidate_files = {
        'app': 'Contents/MacOS/Conjet',
        'cli': TOOLS / 'conjet',
        'daemon': TOOLS / 'conjetd',
        'core': CORE,
        'guest': CORE.parent / 'conjet-launchd-linux-arm64',
    }
    try:
        if not baseline.is_relative_to(SCRATCH) or baseline.resolve(strict=True) != baseline:
            raise ValueError('upgrade baseline must be a canonical ExternalSSD path')
        # qualify() starts only binaries in its two disposable app copies.
        if candidate != Path('/Applications/Conjet.app') and not candidate.is_relative_to(SCRATCH):
            raise ValueError('expected the installed app or an ExternalSSD candidate')
        witness['release_sha256'] = source_hashes(baseline, release_files)
        for relative, expected in RELEASE_FILES.items():
            if witness['release_sha256'][relative] != expected:
                raise ValueError('published Conjet release input differs: ' + relative)
        witness['candidate_sha256'] = source_hashes(candidate, candidate_files)
        with TemporaryDirectory(dir=SCRATCH, prefix='c79-') as scratch:
            root = Path(scratch)
            try:
                qualify(root, witness, baseline, candidate, docker, launch, peer_pid)
            finally:
                witness['children_reaped'] = not any(
                    path.is_relative_to(root) for path in launch['processes']().values())
                witness['daemon_log_tails'] = {
                    file.name: file.read_text(errors='replace')[-8192:]
                    for file in root.glob('*.daemon.log')
                }
    except (Exception, KeyboardInterrupt) as error:
        witness['error'] = f'{type(error).__name__}: {error}'
        raise
    finally:
        witness['temporary_removed'] = root is not None and not root.exists()
        witness['production_unchanged'] = production() == before
        if root is not None:
            witness['inputs_unchanged'] = (
                source_hashes(baseline, release_files) == witness['release_sha256']
                and source_hashes(candidate, candidate_files) == witness['candidate_sha256']
            )
    witness['passed'] = (witness['children_reaped'] and witness['temporary_removed']
                         and witness['production_unchanged'] and witness['inputs_unchanged'])
    if not witness['passed']:
        raise RuntimeError('rollback cleanup, source or production verification failed')
    return witness


def verify_native_witness(session, witness):
    if not witness or not all(witness.get(key) is True for key in (
            'passed', 'children_reaped', 'temporary_removed', 'production_unchanged')):
        raise RuntimeError('the installed upgrade rehearsal did not complete')
    if witness['release_sha256'] != RELEASE_FILES:
        raise RuntimeError('the rehearsal did not use the pinned published release')
    candidate = witness['candidate_sha256']
    endpoint = session.connection.identity
    if endpoint.peer_sha256 != candidate['core']:
        raise RuntimeError('the rehearsal and active native engine are different builds')
    core = Path(endpoint.peer_path)
    tools = core.parent.parent
    actual = {'app': digest(tools.parents[1] / 'MacOS/Conjet'),
              'cli': digest(tools / 'conjet'), 'daemon': digest(tools / 'conjetd'),
              'core': endpoint.peer_sha256,
              'guest': digest(core.with_name('conjet-launchd-linux-arm64'))}
    if actual != candidate:
        raise RuntimeError('the rehearsal and active native engine are different packages')
    epochs = witness['engine_epochs']
    cleanup = witness['epoch_cleanup']
    if tuple(epoch['label'] for epoch in epochs) != EPOCHS or tuple(row['label'] for row in cleanup) != EPOCHS:
        raise RuntimeError('missing upgrade or rollback epoch')
    for epoch, row in zip(epochs, cleanup, strict=True):
        switched = row['label'] in SWITCHED
        published = row['label'].startswith('published')
        core_hash = RELEASE_FILES[str(Path('installed/Conjet.app') / CORE)] if published else candidate['core']
        daemon_hash = (RELEASE_FILES[str(Path('installed/Conjet.app') / TOOLS / 'conjetd')]
                       if published else candidate['daemon'])
        if (epoch['identity']['endpoint']['peer_sha256'] != core_hash
                or epoch['packaged_daemon_sha256'] != daemon_hash
                or row['cli_spawned_daemon'] is not switched
                or epoch['runtime_selected_by_stopped_cli'] is not switched
                or not row['sockets_removed'] or not row['children_reaped']
                or row['remaining_socket_entries'] or {'forced_cleanup', 'graceful_stop_error', 'vm_stop_error'} & row.keys()
                or (switched and (row['exit'] is not None or row.get('daemon_stop_acknowledged') is not True))
                or (not switched and row['exit'] != 0)):
            raise RuntimeError('upgrade epoch identity or cleanup verification failed: ' + row['label'])
    volumes = witness['volume_fingerprints']
    return {'appliance': volumes['published_rollback'], 'native': volumes['candidate_native_reopened']}
