"""Run two independent Conjet compatibility shards with full production checks."""

import argparse
from contextlib import redirect_stderr, redirect_stdout
import json
import multiprocessing
from multiprocessing.connection import wait
import os
from pathlib import Path
import re
import runpy
import signal
import sys
import time

from compatibility.identity import SCRATCH
from compatibility.run import MAX_CASE_TIMEOUT_SECONDS, selection

LAUNCHER = Path(__file__).with_name('native-fresh-buildx.py')
SOLO_CASES = frozenset({
    'DC-013', 'DC-014', 'DC-032', 'DC-033', 'DC-034', 'DC-055', 'DC-056',
    'DC-079', 'DC-080', 'DC-081', 'DC-082', 'DC-083', 'DC-084', 'DC-106',
})


def worker(arguments, log_path, rendezvous):
    completed_snapshots = 0
    try:
        # The supervisor retains this worker and reaps its private group.
        os.setsid()
        with log_path.open('x', buffering=1) as log, redirect_stdout(log), redirect_stderr(log):
            launcher = runpy.run_path(str(LAUNCHER))

            def production_snapshot():
                nonlocal completed_snapshots
                # At startup both snapshots precede either VM start. At
                # teardown both snapshots follow verified local VM cleanup.
                rendezvous.wait()
                observed = launcher['production']()
                rendezvous.wait()
                completed_snapshots += 1
                return observed

            return_code = launcher['main'](arguments, production_snapshot=production_snapshot)
    except BaseException:
        if completed_snapshots < 2:
            rendezvous.abort()
        raise
    raise SystemExit(return_code)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('app', 'docker', 'buildx', 'compose', 'output'):
        parser.add_argument('--' + key, required=True, type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('--lane', action='append', required=True, metavar='NAME=CASE_IDS')
    options = parser.parse_args()
    if len(options.lane) != 2 or not options.output.is_relative_to(SCRATCH):
        parser.error('use exactly two shards and an existing ExternalSSD output directory')

    jobs = {}
    seen = set()
    for item in options.lane:
        name, separator, profile = item.partition('=')
        if not separator or not re.fullmatch(r'[a-z0-9-]+', name) or name in jobs:
            parser.error('use distinct lowercase shard names')
        cases = selection(profile)
        identifiers = {case['id'] for case in cases}
        if identifiers & (seen | SOLO_CASES):
            parser.error('shards must be disjoint and contain no cases reserved for solo runs')
        seen.update(identifiers)
        jobs[name] = (profile, sum(case.get('timeout_seconds', 60) for case in cases))

    # Both launchers keep their existing per-case timers. The barrier wait
    # is outside fixture execution and cannot outlive the peer's shard budget.
    allowance = max(seconds for _, seconds in jobs.values()) + MAX_CASE_TIMEOUT_SECONDS
    context = multiprocessing.get_context('spawn')
    rendezvous = context.Barrier(2, timeout=allowance)
    processes = []
    evidence_paths = {}
    common = [item for key in ('app', 'docker', 'buildx', 'compose') for item in
              ('--' + key, str(getattr(options, key)))]
    for name, (profile, _) in jobs.items():
        evidence = options.output / f'{name}-candidate.json'
        log = options.output / f'{name}-candidate.log'
        if evidence.exists() or log.exists() or evidence.with_suffix('.logs').exists():
            parser.error(f'{name} requires unused output paths')
        evidence_paths[name] = evidence
        arguments = [*common, '--compatibility-profile', profile, '--evidence', str(evidence)]
        processes.append(context.Process(target=worker, args=(arguments, log, rendezvous), name=name))

    def interrupted(_signal, _frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, interrupted)
    started = []
    deadline = time.monotonic() + allowance + 60
    try:
        for process in processes:
            process.start()
            started.append(process)
            print(f'Conjet shard {process.name}, launcher PID {process.pid}', flush=True)
        active = {process.sentinel: process for process in processes}
        while active:
            finished = wait(active, timeout=max(0, deadline - time.monotonic()))
            if not finished:
                raise TimeoutError('parallel candidate supervision exceeded the shard deadline')
            for sentinel in finished:
                process = active.pop(sentinel)
                process.join()
                if process.exitcode < 0:
                    rendezvous.abort()
    finally:
        pending = [process for process in started if process.is_alive()]
        if pending:
            rendezvous.abort()
        for process in pending:
            process.terminate()
        stop_deadline = time.monotonic() + 45
        for process in pending:
            process.join(timeout=max(0, stop_deadline - time.monotonic()))
        survivors = [process for process in pending if process.is_alive()]
        for process in survivors:
            try:
                if os.getpgid(process.pid) == process.pid:
                    os.killpg(process.pid, signal.SIGKILL)
                else:
                    # No private group means the worker had not reached runtime setup.
                    process.kill()
            except ProcessLookupError:
                pass
            process.join(timeout=4)
        if survivors:
            raise RuntimeError('forced cancellation requires a separate owned-runtime cleanup check')

    failed = False
    for process in processes:
        evidence = json.loads(evidence_paths[process.name].read_text())
        if not evidence.get('runtime_cleanup') or not evidence.get('production_unchanged'):
            raise RuntimeError(f'{process.name} did not verify cleanup and production')
        print(f'{process.name} exit={process.exitcode}', flush=True)
        failed |= process.exitcode != 0
    return int(failed)


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        raise SystemExit(130)
    except (OSError, RuntimeError, ValueError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(2)
