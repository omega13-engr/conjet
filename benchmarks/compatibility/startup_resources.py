"""Bounded, sampled host process-tree resource observations for startup fixtures."""
import os
import signal
import subprocess
import threading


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


class Sampler:
    def __init__(self, root, result, vm_baseline=None):
        self.root, self.result = root, result
        self.vm_baseline = vm_baseline
        self.vm_pids = set()
        self.stopped = threading.Event()
        self.last, self.baseline = {}, {}
        self.peak = self.samples = self.errors = 0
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
            self.peak = max(self.peak, sum(row[0] for row in rows.values()))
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
        }
