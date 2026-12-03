"""Bounded, sampled host process-tree resource observations for startup fixtures."""
import ctypes
import functools
import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time


def cpu_seconds(value):
    days, separator, clock = value.partition('-')
    total = int(days) * 86400 if separator else 0
    parts = (clock if separator else days).split(':')
    return total + sum(float(part) * 60 ** position for position, part in enumerate(reversed(parts)))


def owned_rows(text, root):
    rows = {}
    for line in text.splitlines():
        pid, parent, rss, cpu = line.split(maxsplit=4)[:4]
        rows[int(pid)] = (int(parent), int(rss) * 1024, cpu_seconds(cpu))
    owned = {root} if isinstance(root, int) else set(root)
    while True:
        expanded = owned | {pid for pid, (parent, _, _) in rows.items() if parent in owned}
        if expanded == owned:
            return {pid: rows[pid][1:] for pid in owned if pid in rows}
        owned = expanded


class RUsageV0(ctypes.Structure):
    # Darwin SDK sys/resource.h, rusage_info_v0; libproc.h proc_pid_rusage.
    _fields_ = [('uuid', ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64) for name in (
            'user_time', 'system_time', 'pkg_idle_wkups', 'interrupt_wkups',
            'pageins', 'wired_size', 'resident_size', 'phys_footprint',
            'proc_start_abstime', 'proc_exit_abstime')]


@functools.cache
def rusage_function():
    if sys.platform != 'darwin':
        raise OSError('physical footprint sampler requires Darwin')
    function = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True).proc_pid_rusage
    function.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    function.restype = ctypes.c_int
    return function


def process_usage(pid):
    usage = RUsageV0()
    if rusage_function()(pid, 0, ctypes.byref(usage)) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    return {'physical_footprint_bytes': usage.phys_footprint,
            'rusage_resident_bytes': usage.resident_size,
            'process_start_abstime': usage.proc_start_abstime}


def memory_rows(rows, commands, usage=process_usage):
    observed = []
    for pid, (rss, cpu) in sorted(rows.items()):
        record = {'pid': pid, 'command': commands.get(pid, 'unknown'),
                  'rss_bytes': rss, 'cpu_seconds': cpu}
        try:
            record.update(usage(pid))
        except OSError as error:
            record.update(physical_footprint_bytes=None, rusage_resident_bytes=None,
                          process_start_abstime=None, footprint_error=error.errno)
        observed.append(record)
    return observed


def footprint_sum(rows):
    if not rows or any(row['physical_footprint_bytes'] is None for row in rows):
        return None
    return sum(row['physical_footprint_bytes'] for row in rows)


def native_memory(probe, *, full=False):
    session, pid = probe
    end = time.monotonic() + 0.2
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as channel:
        def timeout():
            left = end - time.monotonic()
            if left <= 0:
                raise TimeoutError('native memory sample deadline')
            channel.settimeout(left)
        timeout()
        channel.connect(str(session / 'memory-control.sock'))
        if channel.getsockopt(0, 2) != pid:
            raise RuntimeError('native memory observer peer changed')
        timeout()
        channel.sendall(b'{"command":"metrics"}\n')
        payload = bytearray()
        while b'\n' not in payload:
            timeout()
            chunk = channel.recv(min(4096, 65536 - len(payload)))
            if not chunk:
                raise ValueError('native memory sample incomplete or oversized')
            payload.extend(chunk)
        metrics = json.loads(payload.split(b'\n', 1)[0])
        if not metrics.get('ok'):
            raise ValueError('native memory observer rejected')
        if full:
            return metrics
        return {'pid': pid, 'host_memory': metrics['host_memory'],
                'configured_mib': metrics['configured_mib'], 'target_mib': metrics['target_mib']}


class Sampler:
    def __init__(self, root, result, vm_baseline=None, native_probe=None, *, max_samples=512):
        if not 1 <= max_samples <= 4096:
            raise ValueError("invalid resource sample capacity")
        self.max_samples = max_samples
        self.root, self.result = root, result
        self.vm_baseline = vm_baseline
        self.native_probe = native_probe
        self.native_memory_errors = 0
        self.vm_pids = set()
        self.stopped = threading.Event()
        self.last, self.baseline = {}, {}
        self.peak = self.samples = self.errors = 0
        self.started = time.monotonic()
        self.memory_samples, self.process_peaks = [], {}
        self.rss_peak_sample = None
        self.footprint_peak = None
        self.footprint_errors = self.memory_dropped = 0
        self.sample()
        self.baseline = dict(self.last)
        self.thread = threading.Thread(target=self.observe, name='startup-resources')
        self.thread.start()

    def sample(self):
        try:
            with subprocess.Popen(['/bin/ps', '-axo', 'pid=,ppid=,rss=,time=,comm='],
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  text=True, start_new_session=True) as proc:
                try:
                    output = proc.communicate(timeout=0.5)[0]
                except BaseException:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait(timeout=0.5)
                    raise
            roots = {self.root} if isinstance(self.root, int) else set(self.root)
            if self.vm_baseline is not None:
                current = {int(line.split()[0]) for line in output.splitlines()
                           if line.endswith('/com.apple.Virtualization.VirtualMachine')}
                added = current - self.vm_baseline
                if len(added) > 1:
                    raise ValueError('ambiguous Virtualization VM attribution')
                self.vm_pids.update(added)
                roots |= added
            rows = owned_rows(output, roots)
            commands = {int(parts[0]): os.path.basename(parts[4]) for line in output.splitlines()
                        if len(parts := line.split(maxsplit=4)) == 5}
            observed = memory_rows(rows, commands)
            footprint = footprint_sum(observed)
            self.footprint_errors += sum(row['physical_footprint_bytes'] is None for row in observed)
            sample = {'elapsed_seconds': time.monotonic() - self.started, 'processes': observed,
                      'aggregate_rss_bytes': sum(row[0] for row in rows.values()),
                      'aggregate_physical_footprint_bytes': footprint}
            if self.native_probe:
                sample['native_memory_start_seconds'] = time.monotonic() - self.started
                try:
                    sample['native_memory'] = native_memory(self.native_probe)
                except (OSError, ValueError, KeyError, RuntimeError) as error:
                    self.native_memory_errors += 1
                    sample['native_memory'] = None
                    sample['native_memory_error'] = str(error)
                sample['native_memory_end_seconds'] = time.monotonic() - self.started
            if sample['aggregate_rss_bytes'] > self.peak:
                self.peak = sample['aggregate_rss_bytes']
                self.rss_peak_sample = sample
            if footprint is not None:
                self.footprint_peak = max(self.footprint_peak or 0, footprint)
            if len(self.memory_samples) < self.max_samples:
                self.memory_samples.append(sample)
            else:
                self.memory_dropped += 1
            for row in observed:
                key = f"{row['pid']}:{row['process_start_abstime']}"
                peak = self.process_peaks.setdefault(key, dict(row))
                peak['rss_bytes'] = max(peak['rss_bytes'], row['rss_bytes'])
                peak['cpu_seconds'] = max(peak['cpu_seconds'], row['cpu_seconds'])
                if row['rusage_resident_bytes'] is not None:
                    peak['rusage_resident_bytes'] = max(peak['rusage_resident_bytes'] or 0, row['rusage_resident_bytes'])
                if row['physical_footprint_bytes'] is not None:
                    peak['physical_footprint_bytes'] = max(peak['physical_footprint_bytes'] or 0,
                                                          row['physical_footprint_bytes'])
            for pid, (_, cpu) in rows.items():
                self.last[pid] = max(self.last.get(pid, 0), cpu)
            self.samples += 1
        except (OSError, ValueError, subprocess.SubprocessError):
            self.errors += 1

    def observe(self):
        while not self.stopped.wait(0.5):
            self.sample()

    def close(self):
        self.stopped.set()
        self.thread.join(timeout=2)
        if self.thread.is_alive():
            raise RuntimeError('resource observer did not stop')
        self.sample()
        self.result['host_resources'] = {
            'scope': 'engine process tree during import and all startup samples',
            'sampled_peak_aggregate_rss_bytes': self.peak,
            'cpu_seconds': sum(cpu - self.baseline.get(pid, 0) for pid, cpu in self.last.items()),
            'samples': self.samples, 'sampling_errors': self.errors,
            'interval_seconds': 0.5,
            'separate_vm_pids': sorted(self.vm_pids),
            'sampled_peak_aggregate_physical_footprint_bytes': self.footprint_peak,
            'rss_peak_sample': self.rss_peak_sample,
            'per_process_peaks': list(self.process_peaks.values()),
            'memory_samples': self.memory_samples,
            'footprint_sampling_errors': self.footprint_errors,
            'memory_samples_dropped': self.memory_dropped,
            'native_memory_sampling_errors': self.native_memory_errors,
            'native_memory_sampling_enabled': self.native_probe is not None,
            'memory_clock': 'sampler-relative host monotonic; not aligned to runtime span origins',
            'memory_caveat': 'ps RSS and libproc footprint are sequential sampled observations. Per-process peaks are not additive; missing footprint is unknown, never zero. Per-process CPU is cumulative.',
        }
