#!/usr/bin/env python3
"""Run one frozen comparison session on an owned packaged Native or Kiri VM.

The release task explicitly authorizes 600s for builds and 180s otherwise.
One deadline covers setup, work and verified teardown; counts are never reduced.
"""
import argparse
import json
import os
import runpy
import signal
import subprocess
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

from compatibility import run as deadlines
from compatibility.startup_resources import Sampler

HERE = Path(__file__).resolve().parent
SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')


@contextmanager
def process_budget(seconds, reserve=20):
    started = time.monotonic()
    # Reserve one second for interpreter/argument setup outside this context.
    hard = started + seconds - (1 if seconds >= 15 else 0)
    state = {'cleanup': False}
    original = subprocess.Popen
    processes = []

    def remaining():
        return max(.001, hard - (0 if state['cleanup'] else reserve) - time.monotonic())

    class OwnedProcess(original):
        def __init__(self, *args, **kwargs):
            kwargs['start_new_session'] = True
            super().__init__(*args, **kwargs)
            processes.append(self)

        def finish_group_before_reap(self):
            # WNOWAIT leaves the exited leader as our waitable child, reserving
            # its PID/PGID until remaining group members have been signaled.
            try:
                status = os.waitid(os.P_PID, self.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
            except ChildProcessError:
                return
            if status is not None:
                try:
                    self.send_group(signal.SIGKILL)
                except PermissionError:
                    # Darwin may report EPERM for a group containing only its
                    # zombie leader. Verify that no live member was skipped.
                    check = original(['/bin/ps', '-axo', 'pgid=,state='], stdout=subprocess.PIPE)
                    try:
                        listing = check.communicate(timeout=remaining())[0].decode()
                    except BaseException:
                        check.kill()
                        check.wait(timeout=max(.001, hard - time.monotonic()))
                        raise
                    finally:
                        check.stdout.close()
                    live = [line for line in listing.splitlines() if line.split()[0] == str(self.pid)
                            and not line.split()[1].startswith('Z')]
                    if live:
                        raise RuntimeError('cannot terminate owned live process group')
                return True
            return False

        def _try_wait(self, wait_flags):
            if not self.finish_group_before_reap():
                return 0, 0
            return super()._try_wait(wait_flags)

        def _internal_poll(self, *args, **kwargs):
            if self.returncode is not None or not self._waitpid_lock.acquire(False):
                return self.returncode
            try:
                if not self.finish_group_before_reap():
                    return None
                try:
                    pid, status = os.waitpid(self.pid, os.WNOHANG)
                except ChildProcessError:
                    self.returncode = 0
                else:
                    if pid == self.pid:
                        self._handle_exitstatus(status)
            finally:
                self._waitpid_lock.release()
            return self.returncode

        def send_group(self, signum):
            try:
                os.killpg(self.pid, signum)
            except ProcessLookupError:
                pass

        def kill(self):
            self.send_group(signal.SIGKILL)

        def terminate(self):
            self.send_group(signal.SIGTERM)

        def wait(self, timeout=None):
            return super().wait(timeout=min(timeout, remaining()) if timeout is not None else remaining())

        def communicate(self, input=None, timeout=None):
            try:
                return super().communicate(input=input, timeout=min(timeout, remaining()) if timeout is not None else remaining())
            except BaseException:
                self.kill()
                super().wait(timeout=max(.001, hard - time.monotonic()))
                raise

    def cleanup():
        state['cleanup'] = True
        signal.setitimer(signal.ITIMER_REAL, max(.001, hard - time.monotonic()))

    def expire(_signum, _frame):
        if state['cleanup']:
            raise deadlines.CleanupDeadline('benchmark cleanup deadline')
        cleanup()
        raise deadlines.CleanupDeadline('benchmark work deadline')

    @contextmanager
    def factory(_seconds, cleanup_reserve, *, started=None):
        if _seconds != seconds or cleanup_reserve != reserve:
            raise ValueError('runner changed the authorized total budget')
        yield cleanup

    old = signal.signal(signal.SIGALRM, expire)
    token = deadlines._case_deadline.set(hard)
    signal.setitimer(signal.ITIMER_REAL, remaining())
    subprocess.Popen = OwnedProcess
    try:
        yield factory
    finally:
        cleanup()
        subprocess.Popen = original
        errors = []
        try:
            for process in processes:
                # A reaped PID is no longer an owned process identity.
                try:
                    if process.poll() is not None:
                        continue
                    process.kill()
                    original.wait(process, timeout=max(.001, hard - time.monotonic()))
                except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
                    errors.append(str(error))
            if errors:
                raise RuntimeError('owned process cleanup failed: ' + '; '.join(errors))
            if time.monotonic() > hard:
                raise TimeoutError('benchmark exceeded total setup/work/cleanup budget')
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            deadlines._case_deadline.reset(token)
            signal.signal(signal.SIGALRM, old)


def collect(engine, result, *, mode, group, output, build_bases, source_revision):
    contract = runpy.run_path(str(HERE / 'docker-comparison.py'))
    tools = contract['TOOLS']
    manifest = contract['contract']()
    output.mkdir(mode=0o700)
    result.update(mode=mode, engine='conjet' if engine['name'] == 'native' else 'kiri',
                  backend='Conjet Native OCI' if engine['name'] == 'native' else 'official Kiri 0.2.2',
                  selected_group=group, passed=False, source_revision=source_revision,
                  endpoint=str(engine['endpoint']),
                  manifest_sha256=tools['file_hash'](contract['MANIFEST']))
    connection = tools['UnixHTTP'](engine['endpoint'], engine['peer_pid'])
    sampler = Sampler(engine.get('resource_pid', engine['peer_pid']), result,
                      vm_baseline=engine.get('vm_baseline'), native_probe=engine.get('native_memory_probe'),
                      max_samples=2048)
    try:
        with ExitStack() as resources:
            result['clients'] = contract['configure_clients'](engine['config'], manifest, resources)
            docker = [result['clients']['docker'], '--config', str(engine['config']),
                      '--host', 'unix://' + str(engine['endpoint'])]
            env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(engine['config']),
                   'DOCKER_CONFIG': str(engine['config']), 'DOCKER_API_VERSION': manifest['docker_api'],
                   'TMPDIR': str(output)}
            context = result['engine'] + '-speedup'
            tools['run']([*docker, 'context', 'create', context, '--docker',
                          'host=unix://' + str(engine['endpoint'])], env, timeout=5)
            result['server'] = tools['api'](connection, 'GET', '/version', (200,))
            expected = 'Conjet Native OCI' if engine['name'] == 'native' else 'Kiri'
            if result['server'].get('Platform', {}).get('Name') != expected:
                raise RuntimeError('wrong engine at owned endpoint')
            result['engine_sha256'] = tools['file_hash'](tools['current_executable'](engine['peer_pid']))
            image = manifest['images']['alpine']['ref']
            tools['run']([*docker, 'pull', '--platform', 'linux/arm64', image], env, timeout=120)
            result['running_kernel'] = tools['run']([*docker, 'run', '--rm', '--network', 'none',
                                                    image, 'uname', '-r'], env, timeout=30)
            result['guest'] = tools['api'](connection, 'GET', '/v1.44/info', (200,))
            if engine['name'] == 'kiri':
                result['running_resources'] = tools['api'](connection, 'GET', '/kiri/resources', (200,))
                capacity = result['running_resources']
                if capacity['running_cpus'] != 2 or capacity['running_memory_mib'] != 2048:
                    raise RuntimeError('running Kiri resources differ')
            elif result['guest']['NCPU'] != 2 or result['guest']['MemTotal'] != 2048 * 1024**2:
                raise RuntimeError('running Native resources differ')
            if mode in ('pilot', 'lifecycle'):
                workload = runpy.run_path(str(HERE / 'docker-comparison-workloads.py'))
                if mode == 'lifecycle' and engine['name'] == 'native':
                    qualification = runpy.run_path(str(HERE / 'native-compatibility-preflight.py'))
                    qualification['qualified_lifecycle'](workload, manifest, result, output, connection, docker, env, group)
                else:
                    workload['run_workloads'](mode, manifest, result, output, connection, docker, env, group)
            else:
                workload = runpy.run_path(str(HERE / 'docker-comparison-matrix.py'))
                workload['run_matrix'](mode, manifest, result, output, docker, env, build_bases, connection)
            rows = result.get('operations', [])
            result['passed'] = bool(rows) and not any(row.get('error') for row in rows)
            if mode in ('pilot', 'lifecycle'):
                budget = manifest['suites'][mode]
                groups = result.get('groups', [])
                count = budget.get('samples_per_session', budget.get('samples'))
                result['passed'] = bool(groups) and all(
                    len(lane['samples']) == count and len(lane['warmups']) == budget['warmups']
                    and all(not row.get('error') for key in ('samples', 'warmups') for row in lane[key])
                    for lane in groups)
    except BaseException as error:
        result['error'] = str(error) or type(error).__name__
        raise
    finally:
        connection.close()
        sampler.close()
        result['host_resources']['scope'] = 'owned engine tree during frozen suite setup, samples and workload cleanup'
        (output / 'session.json').write_text(json.dumps(result, indent=2) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', choices=('native', 'kiri'), required=True)
    parser.add_argument('--app', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--source-revision', required=True)
    parser.add_argument('--mode', choices=('pilot', 'lifecycle', 'images', 'builds', 'compose', 'control', 'storage_network', 'stress'), required=True)
    parser.add_argument('--group')
    parser.add_argument('--build-bases', type=Path)
    args = parser.parse_args()
    output = args.output.resolve()
    if not output.is_relative_to(SCRATCH) or output.exists():
        parser.error('output must be a new ExternalSSD path')
    budget = 600 if args.mode == 'builds' else 180

    def comparison(engine, result):
        return collect(engine, result, mode=args.mode, group=args.group, output=output / 'matrix',
                       build_bases=args.build_bases, source_revision=args.source_revision)

    with process_budget(budget) as deadline:
        output.mkdir(mode=0o700, parents=True)
        if args.engine == 'native':
            runner = runpy.run_path(str(HERE / 'native-fresh-buildx.py'))
            clients = runpy.run_path(str(HERE / 'docker-comparison.py'))['client_paths']()
            argv = ['--app', str(args.app), '--evidence', str(output / 'launcher.json'),
                    '--docker', str(clients['docker']), '--buildx', str(clients['buildx']),
                    '--compose', str(clients['compose'])]
            return runner['main'](argv, comparison=comparison, case_budget=budget, deadline_factory=deadline)
        runner = runpy.run_path(str(HERE / 'kiri-first-use.py'))
        argv = ['--app', str(args.app), '--project', str(output), '--archive', str(output),
                '--output', str(output / 'launcher.json'), '--warm-samples', '0']
        return runner['main'](argv, comparison=comparison, case_budget=budget,
                              memory_mib=2048, deadline_factory=deadline)


if __name__ == '__main__':
    raise SystemExit(main())
