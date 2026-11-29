"""Private memory sources for Core differential diagnostics."""

import json
from pathlib import Path
import runpy
import subprocess

try:
    from compatibility.identity import socket_stat
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from identity import socket_stat


def native_sampler(connection):
    """Use the installed VM's telemetry without sending synthetic Docker work."""
    root = connection.root
    run_dir = root / 'h' / 'run'
    boot_log = root / 'h' / 'logs' / 'native-boot.jsonl'
    if boot_log.resolve(strict=True) != boot_log:
        raise RuntimeError('unexpected private boot log path')
    with boot_log.open('rb') as source:
        first = source.readline(64 * 1024 + 1)
    if not first.endswith(b'\n') or len(first) > 64 * 1024:
        raise RuntimeError('private boot log has no bounded ready record')
    ready = json.loads(first)
    session, pid = Path(ready['session']), ready['pid']
    if (type(pid) is not int or pid <= 1 or session.parent != run_dir
            or session.resolve(strict=True) != session):
        raise RuntimeError('unexpected private VM session identity')
    executable = subprocess.run(['/bin/ps', '-p', str(pid), '-o', 'comm='],
                                capture_output=True, text=True, timeout=5, check=True)
    if Path(executable.stdout.strip()).resolve(strict=True) != Path(connection.identity.peer_path):
        raise RuntimeError('VM telemetry does not belong to the installed executable')
    probe = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'native-core-memory.py'))
    metrics, control = session / 'memory.sock', session / 'memory-control.sock'

    def sample():
        for path in (metrics, control):
            socket_stat(path, root, connection.forbidden)
        snapshot = probe['controller_snapshot'](session, pid)
        target = probe['MATCHED']['TOOLS']['UnixHTTP'](metrics, pid)
        try:
            guest = probe['MATCHED']['TOOLS']['api'](target, 'GET', '/conjet-memory-metrics', (200,))
        finally:
            target.close()
        if (not guest['mem_available_known'] or not guest['global_psi_telemetry_complete']
                or not guest['service_cgroup_telemetry_complete']):
            raise RuntimeError('incomplete Core telemetry for database workload')
        return {'controller': snapshot, 'guest': guest}

    return sample


def linux_counters(meminfo, pressure, vmstat):
    """Normalize unit conventions while preserving raw Linux policy readings."""
    info = {line.partition(':')[0]: line.partition(':')[2].split()
            for line in meminfo.splitlines()}
    core = {line.split()[0]: int(line.split()[1]) for line in vmstat.splitlines()}
    psi = {}
    for line in pressure.splitlines():
        name, *fields = line.split()
        psi[name] = {key: float(value) if key.startswith('avg') else int(value)
                     for key, value in (field.split('=', 1) for field in fields)}
    result = {}
    for label in ('MemTotal', 'MemAvailable', 'Cached', 'SwapTotal', 'SwapFree'):
        number, unit = info[label]
        if unit != 'kB':
            raise ValueError('unexpected Linux memory unit')
        result[label] = int(number) * 1024
    result.update({'psi': psi, 'major_faults': core['pgmajfault'],
                   'page_in_kib': core['pgpgin'], 'page_out_kib': core['pgpgout'],
                   'oom_kills': core.get('oom_kill', 0)})
    return result
