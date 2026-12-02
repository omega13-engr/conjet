#!/usr/bin/env python3
"""Run the matched startup workload in one fresh, foreground Kiri fixture."""
import argparse
import hashlib
import json
import os
import runpy
import shutil
import signal
import socket
import subprocess
import tempfile
import time
from pathlib import Path

from compatibility.first_use_startup import measure
from compatibility.run import preparation_deadline, remaining_case_timeout

REPO = Path(__file__).resolve().parents[1]
SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')


def virtual_machines():
    rows = subprocess.run(['/bin/ps', '-axo', 'pid=,comm='], check=True,
                          capture_output=True, text=True, timeout=remaining_case_timeout(2))
    return {int(line.split(maxsplit=1)[0]) for line in rows.stdout.splitlines()
            if line.endswith('/com.apple.Virtualization.VirtualMachine')}


def main(argv=None, *, comparison=None, case_budget=180, memory_mib=4096,
         deadline_factory=preparation_deadline):
    if case_budget not in (180, 600) or memory_mib not in (2048, 4096):
        raise ValueError("unsupported comparison budget/capacity")
    if comparison is None and (case_budget != 180 or memory_mib != 4096):
        raise ValueError("extended settings require an explicit comparison callback")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', type=Path, required=True)
    parser.add_argument('--project', type=Path, required=True)
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--warm-samples', type=int, choices=range(11), required=True)
    args = parser.parse_args(argv)
    output = args.output.resolve()
    if not output.is_relative_to(SCRATCH) or output.exists():
        parser.error('output must be a new file under ExternalSSD scratch')
    started = time.monotonic()
    result = {'passed': False, 'wall_budget_seconds': case_budget}
    helper = runpy.run_path(str(REPO / 'build-support/run-kiri-speedup.py'))
    before = helper['production_snapshot']()
    proc = None
    try:
        with (deadline_factory(case_budget, 20, started=started) as cleanup,
              tempfile.TemporaryDirectory(prefix='kiri-layer-', dir=SCRATCH) as temporary):
            root = Path(temporary)
            executable = args.app.resolve() / 'Contents/MacOS/kiri'
            expected = json.loads((REPO / 'benchmarks/scenarios/docker-comparison-v1.json').read_text())
            with executable.open('rb') as stream:
                checksum = hashlib.file_digest(stream, 'sha256').hexdigest()
            if checksum != expected['participants']['kiri']['executable_sha256']:
                raise AssertionError('Kiri binary differs from the pinned participant')
            result['executable_sha256'] = checksum
            names = subprocess.run(['/bin/ps', '-axo', 'comm='], check=True,
                                   capture_output=True, text=True, timeout=2).stdout.splitlines()
            if any(Path(name.strip()).name == 'kiri' for name in names):
                raise RuntimeError('another Kiri process is already running')
            for name in ['home', 'data', 'config', 'tmp']:
                (root / name).mkdir(mode=0o700)
            plugins = root / 'config/cli-plugins'
            plugins.mkdir(mode=0o700)
            clients = runpy.run_path(str(REPO / 'benchmarks/docker-comparison.py'))['client_paths']()
            for name in ['compose', 'buildx']:
                (plugins / ('docker-' + name)).symlink_to(clients[name])
            endpoint = root / 'docker.sock'
            env = {key: value for key, value in os.environ.items()
                   if not key.startswith(('KIRI_', 'DOCKER_', 'CONJET_', 'BUILDX_'))}
            env.update(HOME=str(root / 'home'), TMPDIR=str(root / 'tmp'),
                       KIRI_DATA_DIR=str(root / 'data'), KIRI_SOCKET=str(endpoint),
                       KIRI_NO_FINDER='1', KIRI_CPUS='2', KIRI_MEMORY_MIB=str(memory_mib),
                       KIRI_HTTP_PORT='18080', KIRI_HTTPS_PORT='18443',
                       DOCKER_CONFIG=str(root / 'config'))
            for port in (18080, 18443, 63000, 63001, 65432):
                with socket.socket() as check:
                    check.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                    check.bind(('0.0.0.0', port))
            try:
                previous_vms = virtual_machines()
                with (root / 'daemon.log').open('w') as log:
                    proc = subprocess.Popen([executable, 'daemon'], env=env,
                                            stdout=log, stderr=log, start_new_session=True)
                while not endpoint.is_socket():
                    remaining_case_timeout(1)
                    if proc.poll() is not None:
                        raise RuntimeError('Kiri exited before publishing its private socket')
                    time.sleep(0.05)
                result['startup_comparison'] = {}
                engine = {'name': 'kiri', 'endpoint': endpoint, 'config': root / 'config',
                          'peer_pid': proc.pid, 'vm_baseline': previous_vms}
                if comparison is None:
                    measure(engine, args.project.resolve(), args.archive.resolve(),
                            args.warm_samples, result['startup_comparison'])
                else:
                    comparison(engine, result['startup_comparison'])
                observed = result['startup_comparison']['host_resources']['separate_vm_pids']
                if len(observed) != 1:
                    raise AssertionError('cannot uniquely attribute the Kiri VM service')
                result['resource_attribution'] = {
                    'method': 'single new Virtualization XPC service during isolated daemon lifetime',
                    'daemon_pid': proc.pid, 'vm_pids': observed,
                }
                result['passed'] = result['startup_comparison']['passed']
            finally:
                cleanup()
                if proc is not None:
                    if proc.poll() is None:
                        proc.terminate()
                        try:
                            proc.wait(timeout=remaining_case_timeout(8))
                        except subprocess.TimeoutExpired:
                            os.killpg(proc.pid, signal.SIGKILL)
                            proc.wait(timeout=remaining_case_timeout(2))
                            result['forced_kill'] = True
                    try:
                        os.killpg(proc.pid, 0)
                    except ProcessLookupError:
                        result['children_reaped'] = True
                    else:
                        os.killpg(proc.pid, signal.SIGKILL)
                        result['children_reaped'] = False
                    result['socket_removed'] = not endpoint.exists()
                    released_by = time.monotonic() + remaining_case_timeout(2)
                    while virtual_machines() - previous_vms and time.monotonic() < released_by:
                        time.sleep(0.05)
                    result['vm_service_reaped'] = not (virtual_machines() - previous_vms)
                if (root / 'daemon.log').exists():
                    shutil.copyfile(root / 'daemon.log', output.with_suffix('.daemon.log'))
    except (OSError, ValueError, RuntimeError, AssertionError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        result['passed'] = False
        result['error'] = str(error)
    finally:
        result['production_unchanged'] = helper['production_snapshot']() == before
        result['elapsed_seconds'] = time.monotonic() - started
        result['passed'] &= (result['production_unchanged'] and result.get('children_reaped', False)
                             and result.get('socket_removed', False) and not result.get('forced_kill')
                             and result.get('vm_service_reaped', False)
                             and result['elapsed_seconds'] <= case_budget)
        output.write_text(json.dumps(result, indent=2) + '\n')
    return 0 if result['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
