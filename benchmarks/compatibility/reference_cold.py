"""Bounded single-case Docker reference using a private foreground Lima VM."""

from contextlib import ExitStack, contextmanager, nullcontext, suppress
import ctypes
import errno
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import signal
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import time

from .cases import registry_tls_certs
from .deadline import CASE_WALL_SECONDS
from .identity import DockerConnection, SCRATCH, production_sockets, sha256
from .native_cold import (
    API_CASES, IMAGE_CASES, RESTART_CASES, TLS_AUTH_CASES, TLS_BASIC_CASES, TLS_ISSUER_CASES,
    TLS_INDEX_CASES, TLS_REFRESH_CASE, session_members,
)
from .offline_alpine import archive_for, load_archive
from .registry_tls_lane import activated, auth_endpoints, index_endpoints
from .run import CaseSession, CleanupDeadline, preparation_deadline, record_lane, remaining_case_timeout
from .workloads import ensure_alpine


DISK_SHA512 = ('f42866fe22b4baf9f0ed4f81d620064f2a4b86b18b92bfe3aaaa40babf6819d39'
               'cbf0caaaad13f4ae3e7c9f82cbd78b0c8cabadd8bc737ce13578e61fa86970c')
BOOT_DISK_DIGEST = '9dae321a76e058452c7f96e4b24c8fa3ce08a20ba1e6150ea8e93aefa2c97a32'
ARCHIVE_SHA256 = 'a38c8a9ef6d17bce07499bfd3a3688542274769dc3b4f75c06ea2705fe65053e'
LIMA_SHA256 = 'f0b05d09511621106bae7e447ff7aed4705f40f8d71784a844a1258d3c14426c'
ENGINE_SHA256 = '0b6d78f6bb3779602834e8d0e79f7beaef60e7474a81345531758d73358645ee'
KERNEL_SHA256 = '6683b5fae5944edbf72168c20ec9fa0ad0d7a025adf34cf676cbcf41e2b84fb3'
KERNEL_RELEASE = '6.1.0-54-cloud-arm64'
SSH = Path('/usr/bin/ssh')
DOCKER_SOCKET = '/run/conjet-docker.sock'
PID_FILE = '/run/conjet-reference-dockerd.pid'
CONTAINERD_PID = '/run/conjet-reference-containerd.pid'
CONTAINERD_SOCKET = '/run/conjet-reference-containerd/containerd.sock'
REFERENCE_CASES = API_CASES | IMAGE_CASES | TLS_AUTH_CASES
SEED_LABEL = 'CJREFDOCKER'
SEED_MOUNT = '/mnt/lima-engine'
SEED_BINARIES = {
    'containerd': '41b08cf35ac6eb46a990fc0d07ee5c959744a62cc8c4721da9c01fb9318eb51d',
    'containerd-shim-runc-v2': '54c4d739071199334f373324f578bb63b89810f567cb138802181e40c91a2f71',
    'ctr': 'a6369ddbce84e1726cf8f4730ca2aed74c9c895c03a4f5b997516b9079d295e9',
    'docker': '18ef622cfd90a2790d6eb391e5ec191fe02c80035902b8d14ef1a8e87a9eee7c',
    'docker-init': 'ec361e88a6b6c5fb2a8766e67d4c9e0e3639e044b679d221c1ddfe2f6e65d1cd',
    'docker-proxy': '034998e1f85079f75ef620d133899631146cf6839bac0127e06fc55fee9fbe9f',
    'dockerd': ENGINE_SHA256,
    'runc': 'a10943ce47bc222424a675b90a215ca9fbba240c1043b4bbbf230ad6ba52f3de',
}


def build_engine_seed(archive, output):
    if not SCRATCH.parents[1].is_mount():
        raise RuntimeError('ExternalSSD is not mounted')
    for path in (archive, output):
        if path.resolve() != path or not path.is_relative_to(SCRATCH):
            raise ValueError('use canonical paths under ExternalSSD')
    if output.exists() or sha256(archive) != ARCHIVE_SHA256:
        raise ValueError('seed requires the pinned archive and a new output')
    with TemporaryDirectory(dir=SCRATCH, prefix='cr-seed-') as temporary:
        root = Path(temporary)
        files = root / 'files'
        files.mkdir()
        with tarfile.open(archive) as distribution:
            for binary, expected in SEED_BINARIES.items():
                entry = distribution.getmember(f'docker/{binary}')
                if not entry.isfile():
                    raise ValueError(f'expected a regular Docker binary: {binary}')
                path = files / binary
                with distribution.extractfile(entry) as source, path.open('xb') as target:
                    shutil.copyfileobj(source, target)
                if sha256(path) != expected:
                    raise ValueError(f'Docker binary digest changed: {binary}')
                path.chmod(0o555)
        image = root / 'engine.raw'
        subprocess.run(['/opt/homebrew/opt/e2fsprogs/sbin/mke2fs', '-q', '-t', 'ext4', '-L', SEED_LABEL,
                        '-d', files, image, '256M'], check=True)
        image.chmod(0o400)
        os.link(image, output)


def boot_disk_digest(path):
    # Hash logical nonzero blocks with their offsets. The identity is stable
    # across APFS clones and avoids reading the empty 16 GiB capacity.
    block_size = 1024 * 1024
    with path.open('rb') as disk:
        fd = disk.fileno()
        size = os.fstat(fd).st_size
        result = hashlib.sha256(size.to_bytes(8, 'big'))
        zero = bytes(block_size)
        offset = 0
        while offset < size:
            try:
                data = os.lseek(fd, offset, os.SEEK_DATA)
            except OSError as error:
                if error.errno == errno.ENXIO:
                    break
                raise
            offset = (data // block_size) * block_size
            raw = os.pread(fd, block_size, offset)
            if raw != zero[:len(raw)]:
                result.update(offset.to_bytes(8, 'big'))
                result.update(hashlib.sha256(raw).digest())
            offset += block_size
    return result.hexdigest()


def build_boot_disk(source, output):
    if not SCRATCH.parents[1].is_mount():
        raise RuntimeError('ExternalSSD is not mounted')
    for path in (source, output):
        if path.resolve() != path or not path.is_relative_to(SCRATCH):
            raise ValueError('use canonical paths under ExternalSSD')
    with source.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha512').hexdigest() != DISK_SHA512:
            raise ValueError('boot disk requires the pinned Debian qcow2 image')
    if output.exists():
        raise ValueError('choose a new boot disk output')
    with TemporaryDirectory(dir=SCRATCH, prefix='cr-image-') as temporary:
        raw = Path(temporary) / 'boot.raw'
        qemu = '/opt/homebrew/bin/qemu-img'
        subprocess.run([qemu, 'convert', '-S', '4k', '-f', 'qcow2', '-O', 'raw', source, raw], check=True)
        os.truncate(raw, 16 * 1024**3)
        subprocess.run([qemu, 'compare', '-q', '-f', 'qcow2', '-F', 'raw', source, raw], check=True)
        identity = boot_disk_digest(raw)
        raw.chmod(0o400)
        os.link(raw, output)
    return identity


def reference_config(disk, cpus):
    return f'''images:
- location: {json.dumps(str(disk))}
  arch: aarch64
  digest: "sha512:{DISK_SHA512}"
arch: aarch64
vmType: vz
plain: true
cpus: {cpus}
memory: 4GiB
disk: 16GiB
mounts: []
additionalDisks:
- name: engine
  format: false
  mount: false
ssh:
  loadDotSSHPubKeys: false
'''


def prepare_seed():
    # Check each executable on the read-only disk before its initial use.
    checksums = '\n'.join(f'{digest}  {SEED_MOUNT}/{name}' for name, digest in SEED_BINARIES.items())
    return f'''sudo -n mkdir -p {SEED_MOUNT}
sudo -n mount -o ro,noload LABEL={SEED_LABEL} {SEED_MOUNT}
cat <<'CHECKSUMS' | sha256sum -c --status
{checksums}
CHECKSUMS
printf "seed-binaries-verified true\\n"
'''


def remote_containerd():
    return f'''set -eu
umask 077
{prepare_seed()}sudo -n env PATH={SEED_MOUNT}:/usr/sbin:/usr/bin:/sbin:/bin sh -eu -c '
    containerd --address {CONTAINERD_SOCKET} --state /run/conjet-reference-containerd \\
        --root /var/lib/conjet-reference/containerd >&2 &
    child=$!
    trap "kill -TERM $child 2>/dev/null || true; wait $child || true" EXIT HUP INT TERM
    printf "%s\\n" "$child" > {CONTAINERD_PID}
    while [ ! -S {CONTAINERD_SOCKET} ]; do kill -0 "$child"; sleep 0.025; done
    test "$(readlink "/proc/$child/exe")" = {SEED_MOUNT}/containerd
    printf "containerd-pid %s\\n" "$child"
    wait "$child"
'
'''


def remote_start(*, restarting=False, external_containerd=False, registry_only=False):
    if restarting or external_containerd:
        prepare = f'''case "$(findmnt -rn -o OPTIONS --mountpoint {SEED_MOUNT})" in
    ro|ro,*) ;;
    *) exit 1 ;;
esac
'''
    else:
        prepare = prepare_seed()
    if external_containerd:
        prepare += f'''backend=$(sudo -n cat {CONTAINERD_PID})
case "$backend" in (*[!0-9]*|""|0|1) exit 1;; esac
test "$(sudo -n readlink "/proc/$backend/exe")" = {SEED_MOUNT}/containerd
printf "containerd-pid %s\\n" "$backend"
'''
    backend_arg = f' --containerd {CONTAINERD_SOCKET}' if external_containerd else ''
    network_arg = ' --bridge=none' if registry_only else ''
    # The seed verification already checked dockerd's digest. Its mount is
    # read-only and, when supplied by the companion, proved before launching.
    hashes = '' if restarting else f'''
    printf "kernel-sha256 %s\\n" "$(sha256sum "/boot/vmlinuz-$kernel" | cut -d " " -f 1)"
    printf "engine-sha256 %s\\n" "{ENGINE_SHA256}"'''
    return f'''set -eu
umask 077
{prepare}group=$(id -gn)
sudo -n env PATH={SEED_MOUNT}:/usr/sbin:/usr/bin:/sbin:/bin sh -eu -c '
    kernel=$(uname -r)
    printf "kernel-release %s\\n" "$kernel"{hashes}
    printf "guest-boot-id %s\\n" "$(cat /proc/sys/kernel/random/boot_id)"
    printf "seed-device %s\\n" "$(findmnt -rn -o MAJ:MIN --mountpoint {SEED_MOUNT})"
    dockerd --host unix://{DOCKER_SOCKET} --group "$1" \\
        --data-root /var/lib/conjet-reference/docker --exec-root /run/conjet-reference \\
        --pidfile {PID_FILE}{backend_arg}{network_arg} >&2 &
    child=$!
    trap "kill -TERM $child 2>/dev/null || true; wait $child || true" EXIT HUP INT TERM
    while [ ! -S {DOCKER_SOCKET} ]; do kill -0 "$child"; sleep 0.025; done
    test "$child" = "$(cat {PID_FILE})"
    test "$(readlink "/proc/$child/exe")" = {SEED_MOUNT}/dockerd
    printf "engine-pid %s\\n" "$child"
    printf "socket-owner %s\\n" "$(stat -c %u {DOCKER_SOCKET})"
    wait "$child"
' sh "$group"
'''


class OwnedProcesses:
    def __init__(self, root, env):
        self.root = root
        self.env = env
        self.processes = []

    def spawn(self, argv, **streams):
        blocked = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGALRM})
        try:
            process = subprocess.Popen(argv, env=self.env, cwd=self.root,
                                       start_new_session=True, **streams)
            self.processes.append(process)
            return process
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)

    def run(self, argv, timeout):
        process = self.spawn(argv, stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return process.wait(timeout=remaining_case_timeout(timeout))

    def live(self):
        for process in self.processes:
            process.poll()
        sessions = {process.pid for process in self.processes}
        return session_members(sessions)

    def reap(self, master, remembered_master):
        # Stop the VM's sessions before signaling the SSH mux process, which
        # ControlPersist may have moved into another session.
        for action in (signal.SIGSTOP, signal.SIGKILL):
            for pid in self.live():
                with suppress(ProcessLookupError):
                    os.kill(pid, action)
        for process in self.processes:
            process.wait(timeout=remaining_case_timeout(0.3))
        remembered_master.update(mux_processes(master))
        for pid, identity in remembered_master.items():
            if ssh_identity(pid) == identity:
                with suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
        while (self.live() or mux_processes(master)
               or any(ssh_identity(pid) == identity for pid, identity in remembered_master.items())):
            if remaining_case_timeout(1) <= 0.005:
                raise CleanupDeadline('reference VM still has owned host processes')
            time.sleep(0.005)


def ssh_identity(pid):
    # OpenSSH can rewrite argv (including what ps reports as comm). Resolve
    # the executable independently and bind a recheck to the process birth.
    path = ctypes.create_string_buffer(4096)
    libproc = ctypes.CDLL('/usr/lib/libproc.dylib')
    if libproc.proc_pidpath(pid, path, len(path)) <= 0 or path.value != b'/usr/bin/ssh':
        return None
    result = subprocess.run(['/bin/ps', '-p', str(pid), '-o', 'uid=,lstart='],
                            capture_output=True, text=True,
                            timeout=remaining_case_timeout(0.5))
    fields = result.stdout.split()
    if result.returncode == 0 and len(fields) == 6 and int(fields[0]) == os.geteuid():
        return tuple(fields)
    return None


def mux_processes(master):
    # LOCAL_PEERPID may identify the SSH process that bound the socket before
    # OpenSSH forked its persistent master. Resolve live holders by the exact
    # private socket pathname instead.
    result = subprocess.run(['/usr/sbin/lsof', '-n', '-w', '-a', '-U', '-c', 'ssh', '-Fpn'],
                            capture_output=True, text=True, timeout=remaining_case_timeout(0.5))
    if result.returncode not in (0, 1):
        raise RuntimeError('could not locate the private SSH mux process')
    matches = {}
    name = re.compile(rf'n{re.escape(str(master))}(?:\.[0-9A-Za-z]{{16}})?')
    pid = None
    for field in result.stdout.splitlines():
        if field.startswith('p') and field[1:].isdigit():
            pid = int(field[1:])
        elif pid is not None and name.fullmatch(field):
            identity = ssh_identity(pid)
            if identity is not None:
                matches[pid] = identity
    return matches


def wait_for(process, witness, work_end):
    while not witness():
        if process.poll() is not None:
            raise RuntimeError(f'reference process exited early ({process.returncode})')
        available = work_end - time.monotonic()
        if available <= 0:
            raise TimeoutError('reference preparation exhausted the work budget')
        time.sleep(min(0.025, available))


def ssh_arguments(config):
    return [SSH, '-F', config, '-o', 'BatchMode=yes', '-o', 'ControlMaster=no',
            '-o', 'ControlPath=none', '-o', 'ControlPersist=no',
            '-o', 'ExitOnForwardFailure=yes', '-o', 'ConnectTimeout=1', '-o', 'Compression=no']


def wait_for_ssh(owned, host, ssh_config, work_end):
    wait_for(host, ssh_config.is_file, work_end)
    # The config is created before the SSH server starts. Provision as soon
    # as the guest can authenticate its case-owned key.
    while owned.run([*ssh_arguments(ssh_config), '-n', '-T', 'lima-r', 'true'], 1.25):
        if host.poll() is not None or time.monotonic() >= work_end:
            raise TimeoutError('reference SSH endpoint did not become ready')
        time.sleep(0.05)


def stage_instance(args, root, report):
    instance = root / 'l/r'
    instance.mkdir(mode=0o700)
    # Start with only the pinned disk and Lima config. Lima generates SSH
    # keys, the EFI identifier and cloud-init for this run.
    config = instance / 'lima.yaml'
    config.write_text(reference_config(args.disk, args.cpus))
    report['lima_config_sha256'] = sha256(config)
    (instance / 'lima-version').write_text('2.3.0')
    seed = root / 'l/_disks/engine/datadisk'
    seed.parent.mkdir(parents=True, mode=0o700)
    for source, dest in ((args.boot_disk, instance / 'disk'), (args.engine_seed, seed)):
        subprocess.run(['/bin/cp', '-c', source, dest], check=True,
                       timeout=remaining_case_timeout(0.75))
        dest.chmod(0o600)
    report['boot_disk_digest'] = boot_disk_digest(instance / 'disk')
    if report['boot_disk_digest'] != BOOT_DISK_DIGEST:
        raise RuntimeError('prepared boot disk differs from the pinned Debian image')
    report['seed_sha256'] = sha256(seed)


def start_reference_engine(owned, ssh_config, endpoint, proof, log, *, restarting=False,
                           external_containerd=False, registry_only=False):
    with proof.open('x') as identity:
        process = owned.spawn([
            *ssh_arguments(ssh_config), '-T', '-L', f'{endpoint}:{DOCKER_SOCKET}',
            'lima-r', remote_start(restarting=restarting, external_containerd=external_containerd,
                                   registry_only=registry_only),
        ], stdin=subprocess.DEVNULL, stdout=identity, stderr=log)
    # Keep the caller's handle before the potentially interruptible witness.
    return process


def engine_connection(engine, endpoint, owned, forbidden, proof, work_end):
    wait_for(engine, lambda: endpoint.is_socket() and 'socket-owner ' in proof.read_text(), work_end)
    return DockerConnection(endpoint, owned.root, forbidden, engine.pid)


def reference_auth_fixture(owned, ssh_config, work_end, report, log_path, *, basic=False,
                           separate_issuer=False, identity_refresh=False, certificates=None, index=False):
    @contextmanager
    def provision(session, image, *, auth=False):
        if (not auth or session.connection.root != owned.root
                or session.connection.server_version['platform'] != 'Docker Engine - Community'):
            raise RuntimeError('registry auth requires the verified private reference')
        services = (index_endpoints(owned.root, image, certificates=certificates) if index else
                    auth_endpoints(owned.root, image, basic=basic, separate_issuer=separate_issuer,
                                   identity_refresh=identity_refresh, certificates=certificates))
        with services as ((registry, _), trusted, _, _):
            authorities = ((registry.authority, registry.token_authority) if separate_issuer
                           else (registry.authority,))
            forwards = []
            for authority in authorities:
                match = re.fullmatch(r'127\.0\.0\.1:([0-9]{4,5})', authority)
                if match is None or not 1024 <= int(match[1]) <= 65535:
                    raise RuntimeError('invalid reference registry relay authority')
                forwards.extend(('-R', f'{authority}:{authority}'))
            certificate = trusted.read_bytes()
            directories = ' '.join('/etc/docker/certs.d/' + authority for authority in authorities)
            files = ' '.join('/etc/docker/certs.d/' + authority + '/ca.crt' for authority in authorities)
            command = f'''set -eu
for directory in {directories}; do sudo -n test ! -e "$directory"; done
cleanup() {{
    sudo -n rm -- {files}
    sudo -n rmdir -- {directories}
    for directory in {directories}; do sudo -n test ! -e "$directory"; done
    printf 'trust-removed\\n'
}}
trap cleanup EXIT
sudo -n install -d -m 0755 {directories}
head -c {len(certificate)} | sudo -n tee {files} >/dev/null
for file in {files}; do
    printf '%s  %s\\n' {hashlib.sha256(certificate).hexdigest()} "$file" | sha256sum -c --status
done
printf 'trust-ready\\n'
cat >/dev/null
'''
            proof = owned.root / 'registry-trust.identity'
            with ExitStack() as changes:
                with proof.open('x') as identity, log_path.open('x') as log:
                    relay = owned.spawn([
                        *ssh_arguments(ssh_config), '-o', 'LogLevel=DEBUG1', '-T', *forwards, 'lima-r', command,
                    ], stdin=subprocess.PIPE, stdout=identity, stderr=log)

                def stop_relay():
                    relay.stdin.close()
                    wait_for(relay, lambda: 'trust-removed' in proof.read_text().splitlines(),
                             min(work_end, time.monotonic() + 0.5))
                    report['auth_trust_removed'] = True
                    if relay.poll() is None:
                        # Dispose of any existing forwarded keepalive connections.
                        relay.terminate()
                    relay.wait(timeout=remaining_case_timeout(0.5))

                changes.callback(stop_relay)
                relay.stdin.write(certificate)
                relay.stdin.flush()
                wait_for(relay, lambda: ('trust-ready' in proof.read_text().splitlines()
                                         and log_path.read_bytes().count(b'remote forward success for:')
                                         == len(authorities)), work_end)
                report['auth_trust_verified'] = True
                with activated(session, changes, lambda: None,
                               restart_after_cleanup=not (basic or separate_issuer or index)):
                    yield registry
        report['auth_tls_fixture'] = {
            'authorities': len(authorities), 'reference_ca_files_removed': True,
            'reverse_relay_reaped': True, 'host_servers_reaped': True,
        }
    return provision


def verify_reference(report, client, proof, *, previous=None, backend_pid=None):
    fields = dict(line.split(' ', 1) for line in proof.splitlines() if ' ' in line)
    pid = fields.get('engine-pid', '')
    if not pid.isascii() or not pid.isdecimal() or int(pid) <= 1:
        raise RuntimeError('reference proof does not identify the guest dockerd process')
    boot_id = fields.get('guest-boot-id', '')
    seed_device = fields.get('seed-device', '')
    if (not re.fullmatch(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', boot_id)
            or not re.fullmatch(r'[0-9]+:[0-9]+', seed_device)):
        raise RuntimeError('reference proof does not identify the guest and read-only seed')
    if backend_pid is not None and fields.get('containerd-pid') != str(backend_pid):
        raise RuntimeError('reference dockerd did not use the verified containerd process')
    if previous is None:
        if backend_pid is None and fields.get('seed-binaries-verified') != 'true':
            raise RuntimeError('reference startup did not verify the read-only seed binaries')
    else:
        if boot_id != previous['guest_boot_id'] or seed_device != previous['seed_device']:
            raise RuntimeError('reference engine restart changed the pinned VM or seed')
        if int(pid) == previous['engine_pid']:
            raise RuntimeError('reference restart reused the guest dockerd PID')
    hashed = previous if previous is not None else {
        'engine_sha256': fields.get('engine-sha256'),
        'kernel_sha256': fields.get('kernel-sha256'),
    }
    report.update(engine_pid=int(pid), engine_sha256=hashed['engine_sha256'],
                  kernel_sha256=hashed['kernel_sha256'], kernel_release=fields.get('kernel-release'),
                  guest_boot_id=boot_id, seed_device=seed_device, rootful=fields.get('socket-owner') == '0')
    if (report['engine_sha256'] != ENGINE_SHA256 or report['kernel_release'] != KERNEL_RELEASE
            or report['kernel_sha256'] != KERNEL_SHA256 or not report['rootful']):
        raise RuntimeError('reference Docker or kernel provenance differs from the pinned lane')
    report['identity'] = client.capture(SSH)
    version = report['identity']['version']
    expected = {'Version': '29.10.1', 'ApiVersion': '1.57', 'Os': 'linux', 'Arch': 'arm64',
                'KernelVersion': KERNEL_RELEASE, 'platform': 'Docker Engine - Community'}
    if any(version.get(key) != value for key, value in expected.items()):
        raise RuntimeError('the reference API does not identify the pinned Linux ARM64 Docker Engine')


def stop_guest_process(owned, process, ssh_config, binary, pidfile, pid=None):
    expected = f'test "$pid" = {pid} && ' if pid is not None else ''
    command = (f'pid=$(sudo -n cat {pidfile}); '
               'case "$pid" in (*[!0-9]*|""|0|1) exit 1;; esac; '
               f'{expected}test "$(sudo -n readlink "/proc/$pid/exe")" = {SEED_MOUNT}/{binary} && '
               'sudo -n kill -TERM "$pid"')
    if process.poll() is not None:
        return False
    if owned.run([*ssh_arguments(ssh_config), '-n', '-T', 'lima-r', command], 0.65):
        return False
    return process.wait(timeout=remaining_case_timeout(1.5)) == 0


def stop_reference(owned, host, engine, backend, ssh_config, master, report):
    remembered = {}
    try:
        remembered = mux_processes(master)
        # Bound graceful shutdown so it cannot consume the final process-reap budget.
        grace = remaining_case_timeout(CASE_WALL_SECONDS) - 0.55
        if grace > 0:
            with suppress(TimeoutError), CaseSession(None).operation_budget(grace):
                for process, binary, pidfile, field in (
                    (engine, 'dockerd', PID_FILE, 'engine_stopped'),
                    (backend, 'containerd', CONTAINERD_PID, 'containerd_stopped'),
                ):
                    if process is None:
                        continue
                    report[field] = False
                    with suppress(subprocess.TimeoutExpired):
                        report[field] = stop_guest_process(owned, process, ssh_config, binary, pidfile)
                if host is not None and host.poll() is None:
                    host.terminate()
                    with suppress(subprocess.TimeoutExpired):
                        host.wait(timeout=remaining_case_timeout(0.7))
    finally:
        owned.reap(master, remembered)


def run_case(args, production_snapshot):
    if not SCRATCH.parents[1].is_mount():
        raise RuntimeError('ExternalSSD is not mounted')

    def interrupt(signum, _frame):
        raise KeyboardInterrupt(signal.Signals(signum).name)

    previous = signal.signal(signal.SIGTERM, interrupt)
    try:
        return qualify(args, production_snapshot)
    finally:
        signal.signal(signal.SIGTERM, previous)


def qualify(args, production_snapshot):
    started = time.monotonic()
    separate_containerd = args.profile in RESTART_CASES
    registry_only = args.profile in TLS_AUTH_CASES
    # With a separately supervised containerd, dockerd can stop without the
    # extra wait for its managed containerd to shut down.
    cleanup_seconds = 1.75 if separate_containerd else 2.7
    work_end = started + CASE_WALL_SECONDS - cleanup_seconds
    report = {'engine': 'Docker', 'profile': args.profile, 'passed': False,
              'started': False, 'wall_budget_seconds': CASE_WALL_SECONDS}
    cleanup = report['cleanup'] = {}
    phase = 'reference inputs'
    root = None
    try:
        with preparation_deadline(CASE_WALL_SECONDS, cleanup_seconds, started=started) as enter_cleanup:
            lima = Path('/opt/homebrew/bin/limactl').resolve(strict=True)
            report['lima_sha256'] = sha256(lima)
            report['docker_archive_sha256'] = sha256(args.docker_archive)
            if report['lima_sha256'] != LIMA_SHA256 or report['docker_archive_sha256'] != ARCHIVE_SHA256:
                raise RuntimeError('reference inputs do not match the pinned Lima and Docker artifacts')
            alpine = args.profile in IMAGE_CASES
            offline_archive = archive_for(args.alpine_layout) if alpine and args.alpine_layout else None
            before = production_snapshot()
            forbidden = production_sockets(Path('/opt/homebrew/bin/docker'))
            try:
                with TemporaryDirectory(dir=SCRATCH, prefix='cr-') as temporary:
                    root = Path(temporary)
                    env = {'HOME': str(root), 'LIMA_HOME': str(root / 'l'),
                           'XDG_CACHE_HOME': str(root / 'c'), 'TMPDIR': str(root / 't'),
                           'USER': os.environ['USER'], 'LOGNAME': os.environ['LOGNAME'],
                           'PATH': '/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin'}
                    for key in ('LIMA_HOME', 'XDG_CACHE_HOME', 'TMPDIR'):
                        Path(env[key]).mkdir(mode=0o700)
                    stage_instance(args, root, report)
                    ssh_config = root / 'l/r/ssh.config'
                    master = ssh_config.with_name('ssh.sock')
                    endpoint = root / 'docker.sock'
                    owned = OwnedProcesses(root, env)
                    host = engine = backend = None
                    backend_pid = None
                    early_trust = ExitStack()
                    certificates = None
                    try:
                        phase = 'Lima boot and SSH'
                        report['lima_start_seconds'] = time.monotonic() - started
                        with args.evidence.with_suffix('.lima.log').open('x') as log:
                            host = owned.spawn([lima, '--tty=false', 'start', '--foreground', '--timeout',
                                                '11s', 'r'], stdin=subprocess.DEVNULL, stdout=log, stderr=log)
                        if registry_only and args.profile not in TLS_BASIC_CASES:
                            phase = 'registry certificate preparation'
                            certificates = nullcontext(early_trust.enter_context(registry_tls_certs.chains(root)))
                            report['registry_certificates_ready_seconds'] = time.monotonic() - started
                        phase = 'Lima boot and SSH'
                        wait_for_ssh(owned, host, ssh_config, work_end)
                        report['started'] = True
                        report['ssh_ready_seconds'] = time.monotonic() - started
                        if separate_containerd:
                            phase = 'Docker archive and containerd startup'
                            backend_proof = root / 'containerd.identity'
                            with (args.evidence.with_suffix('.containerd.log').open('x') as log,
                                  backend_proof.open('x') as identity):
                                backend = owned.spawn([*ssh_arguments(ssh_config), '-T', 'lima-r',
                                                       remote_containerd()], stdin=subprocess.DEVNULL,
                                                      stdout=identity, stderr=log)
                            wait_for(backend, lambda: 'containerd-pid ' in backend_proof.read_text(), work_end)
                            witness = dict(line.split(' ', 1) for line in backend_proof.read_text().splitlines())
                            if (witness.get('seed-binaries-verified') != 'true'
                                    or not re.fullmatch(r'[1-9][0-9]*', witness.get('containerd-pid', ''))
                                    or int(witness['containerd-pid']) <= 1):
                                raise RuntimeError('reference containerd did not verify the pinned seed')
                            backend_pid = report['containerd_pid'] = int(witness['containerd-pid'])
                            report['containerd_ready_seconds'] = time.monotonic() - started
                        phase = 'Docker archive and engine startup'
                        proof = root / 'identity'
                        engine_log = args.evidence.with_suffix('.dockerd.log')
                        with engine_log.open('x') as log:
                            engine = start_reference_engine(owned, ssh_config, endpoint, proof, log,
                                                            external_containerd=separate_containerd,
                                                            registry_only=registry_only)
                        client = engine_connection(engine, endpoint, owned, forbidden, proof, work_end)
                        report['docker_socket_ready_seconds'] = time.monotonic() - started
                        verify_reference(report, client, proof.read_text(), backend_pid=backend_pid)
                        guest_identity = report.copy()

                        def restart_engine():
                            nonlocal engine, guest_identity
                            before_pid = guest_identity['engine_pid']
                            report['restart_requested_seconds'] = time.monotonic() - started
                            if not stop_guest_process(owned, engine, ssh_config, 'dockerd', PID_FILE, before_pid):
                                raise RuntimeError('reference dockerd did not stop before restart')
                            report['initial_engine_stopped_seconds'] = time.monotonic() - started
                            if endpoint.is_socket():
                                endpoint.unlink()
                            replacement = root / f'identity-restart-{before_pid}'
                            with engine_log.open('a') as log:
                                engine = start_reference_engine(
                                    owned, ssh_config, endpoint, replacement, log, restarting=True,
                                    external_containerd=separate_containerd, registry_only=registry_only,
                                )
                            connection = engine_connection(engine, endpoint, owned, forbidden,
                                                           replacement, work_end)
                            witness = {}
                            verify_reference(witness, connection, replacement.read_text(),
                                             previous=guest_identity, backend_pid=backend_pid)
                            report['replacement_ready_seconds'] = time.monotonic() - started
                            report['engine_restart'] = {'before_pid': before_pid,
                                                        'after_pid': witness['engine_pid']}
                            report.setdefault('engine_restarts', []).append(report['engine_restart'])
                            guest_identity = witness
                            return connection

                        if offline_archive is not None:
                            phase = 'offline Alpine load'
                            load_archive(client, offline_archive, max(0.001, work_end - time.monotonic()))
                            seeded = ensure_alpine(CaseSession(client), allow_pull=False)
                            report['offline_alpine'] = {**seeded,
                                'archive_sha256': hashlib.sha256(offline_archive).hexdigest(),
                                'ready_seconds': time.monotonic() - started}
                        phase = 'API fixture'
                        auth_fixture = (reference_auth_fixture(owned, ssh_config, work_end, report,
                                                              args.evidence.with_suffix('.ssh.log'),
                                                              basic=args.profile in TLS_BASIC_CASES,
                                                              separate_issuer=args.profile in TLS_ISSUER_CASES,
                                                              identity_refresh=args.profile == TLS_REFRESH_CASE,
                                                              certificates=certificates,
                                                              index=args.profile in TLS_INDEX_CASES)
                                        if registry_only else None)
                        lane = record_lane(args.profile, client, SSH, report['identity'],
                                           seed_alpine=alpine and offline_archive is None,
                                           restart_engine=restart_engine if args.profile in RESTART_CASES else None,
                                           tls_registry=auth_fixture,
                                           work_deadline=work_end)
                        if offline_archive is not None:
                            lane['seeded_alpine'] = seeded
                        report['compatibility'] = lane
                    except (Exception, CleanupDeadline, KeyboardInterrupt) as error:
                        report['work_error'] = f'{type(error).__name__}: {error}'
                        report['timed_out'] = isinstance(error, (TimeoutError, subprocess.TimeoutExpired, CleanupDeadline))
                        raise
                    finally:
                        enter_cleanup()
                        report['started'] = bool(owned.processes)
                        proof = root / 'identity'
                        if proof.is_file():
                            report['guest_startup'] = proof.read_text().splitlines()
                        try:
                            early_trust.close()
                        finally:
                            stop_reference(owned, host, engine, backend, ssh_config, master, report)
                            cleanup['children_reaped'] = True
            finally:
                cleanup['vm_removed'] = root is None or not root.exists()
                cleanup['production_unchanged'] = production_snapshot() == before
    except (Exception, CleanupDeadline, KeyboardInterrupt) as error:
        report['error'] = f'{type(error).__name__}: {error}'
        report['timed_out'] = report.get('timed_out', False) or isinstance(
            error, (TimeoutError, subprocess.TimeoutExpired, CleanupDeadline))
        report['timeout_phase' if report['timed_out'] else 'failure_phase'] = phase

    elapsed = time.monotonic() - started
    report['elapsed_seconds'] = elapsed
    report['timed_out'] = report.get('timed_out', False) or elapsed > CASE_WALL_SECONDS
    lane = report.get('compatibility', {})
    row = lane.get('cases', {}).get(args.profile)
    if row is not None:
        row['fixture_elapsed_seconds'] = row['elapsed_seconds']
        if row.get('timed_out'):
            report['timed_out'] = True
            report.setdefault('timeout_phase', row.get('timeout_phase', 'API fixture'))
        row.update(elapsed_seconds=elapsed, wall_budget_seconds=CASE_WALL_SECONDS,
                   timed_out=report['timed_out'])
        row['passed'] &= (all(cleanup.get(key) is True for key in
                              ('vm_removed', 'children_reaped', 'production_unchanged'))
                          and report.get('engine_stopped') is True
                          and (not separate_containerd or report.get('containerd_stopped') is True)
                          and not report['timed_out'] and 'error' not in report)
        report['passed'] = row['passed'] and lane['endpoint_verified_after']
    with args.evidence.open('x') as stream:
        json.dump(report, stream, indent=2)
        stream.write('\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    import argparse

    parser = argparse.ArgumentParser(description='Prepare pinned Docker reference disk artifacts offline.')
    parser.add_argument('kind', choices=('engine', 'boot'))
    parser.add_argument('source', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    if args.kind == 'engine':
        build_engine_seed(args.source, args.output)
    else:
        print(build_boot_disk(args.source, args.output))
