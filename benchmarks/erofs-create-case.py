#!/usr/bin/env python3
"""One isolated PostgreSQL creation case; 180s includes setup and teardown.

This does not benchmark application startup. PostgreSQL execution, remount and
pruning checks occur after the measured create interval and are labeled proof.
"""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import time

from compatibility.layer_recovery import observe_idle
from compatibility.startup_resources import Sampler, native_memory

HERE = Path(__file__).resolve().parent
SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')


def sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def collect(engine, result, args):
    result.update(passed=False, backend=args.backend, state=args.state,
                  source_revision=args.source_revision, archive_sha256=sha256(args.archive),
                  image_config=args.image_config, commands=[])
    prefix = ['/opt/homebrew/bin/docker', '--config', str(engine['config']),
              '--host', 'unix://' + str(engine['endpoint'])]
    env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(engine['config']),
           'DOCKER_CONFIG': str(engine['config']), 'DOCKER_API_VERSION': '1.44',
           'TMPDIR': str(args.output)}

    def docker(label, *command, checked=True):
        started = time.monotonic()
        outcome = subprocess.run([*prefix, *command], env=env, text=True, capture_output=True)
        row = {'label': label, 'elapsed_ms': (time.monotonic() - started) * 1000,
               'exit': outcome.returncode, 'stdout': outcome.stdout, 'stderr': outcome.stderr}
        result['commands'].append(row)
        if checked and outcome.returncode:
            raise RuntimeError(f'{label} failed: {outcome.returncode}: {outcome.stderr[-1000:]}')
        return row

    def create(label):
        return docker(label, 'create', '--name', 'erofs-measured', '--network', 'none',
                      '--env', 'POSTGRES_PASSWORD=isolated-erofs-only', args.image)

    def disk():
        stat = engine['volume_disk'].stat()
        return {'logical_bytes': stat.st_size, 'host_allocated_bytes': stat.st_blocks * 512}

    initial = result['initial_guest'] = engine['guest_status']('erofs-initial')
    if initial.get('installed_images'):
        raise AssertionError('cold engine has installed image snapshots')
    expected = 'erofs-v1' if args.backend == 'erofs' else 'raw'
    # The unmodified PR55 parent predates this status field.
    if initial.get('layer_snapshot_backend', 'raw') != expected:
        raise AssertionError('requested snapshot backend is not active')
    result['disk_before'] = disk()
    loaded = False
    if args.state != 'cold':
        docker('prepare-import', 'load', '--input', str(args.archive))
        loaded = True
        create('prepare-create')
        docker('prepare-remove', 'rm', '--volumes', 'erofs-measured')
        prepared = result['prepared_guest'] = engine['guest_status']('erofs-prepared')
        if len(prepared.get('installed_images', [])) != 1:
            raise AssertionError('prepared fixture must contain exactly one bound image')
        if args.state == 'restart':
            engine.update(engine['restart']())
            recovered = result['recovered_guest'] = engine['guest_status']('erofs-recovered')
            if recovered.get('installed_images') != prepared['installed_images']:
                raise AssertionError('reboot changed installed image bindings')

    sampler = Sampler(engine['resource_pid'], result, native_probe=engine['native_memory_probe'])
    started = time.monotonic()
    try:
        if not loaded:
            result['import_ms'] = docker('measured-import', 'load', '--input', str(args.archive))['elapsed_ms']
        result['create_ms'] = create('measured-create')['elapsed_ms']
        result['import_and_create_ms'] = (time.monotonic() - started) * 1000
    finally:
        sampler.close()
        result['host_resources']['scope'] = 'measured import (cold only) and create; excludes PostgreSQL proof'

    inspected = json.loads(docker('inspect-created', 'inspect', 'erofs-measured')['stdout'])[0]
    if inspected['Image'] != args.image_config:
        raise AssertionError('created container config digest differs')
    result['after_create_guest'] = engine['guest_status']('erofs-created')
    result['disk_after_create'] = disk()
    result['memory_after_create'] = native_memory(engine['native_memory_probe'], full=True)
    if args.backend == 'erofs' and not result['after_create_guest'].get('erofs_mounted_lowers', 0):
        raise AssertionError('no real EROFS lower mount was observed')

    proof_started = time.monotonic()
    docker('proof-start', 'start', 'erofs-measured')
    ready_deadline = time.monotonic() + 30
    ready_command = ('sh', '-c', 'test "$(cat /proc/1/comm)" = postgres && pg_isready -U postgres')
    while docker('proof-ready', 'exec', 'erofs-measured', *ready_command, checked=False)['exit']:
        if time.monotonic() >= ready_deadline:
            docker('proof-failed-logs', 'logs', 'erofs-measured', checked=False)
            raise TimeoutError('PostgreSQL did not become ready for semantic proof')
        time.sleep(.2)
    docker('proof-write', 'exec', 'erofs-measured', 'psql', '-U', 'postgres', '-v', 'ON_ERROR_STOP=1',
           '-c', 'CREATE TABLE erofs_proof (value integer); INSERT INTO erofs_proof VALUES (42); CHECKPOINT;')
    docker('proof-restart', 'restart', 'erofs-measured')
    ready_deadline = time.monotonic() + 30
    while docker('proof-ready-restart', 'exec', 'erofs-measured', *ready_command, checked=False)['exit']:
        if time.monotonic() >= ready_deadline:
            docker('proof-failed-restart-logs', 'logs', 'erofs-measured', checked=False)
            raise TimeoutError('PostgreSQL did not recover after container restart')
        time.sleep(.2)
    answer = docker('proof-read', 'exec', 'erofs-measured', 'psql', '-U', 'postgres', '-Atc',
                    'SELECT value FROM erofs_proof')['stdout'].strip()
    if answer != '42':
        raise AssertionError('PostgreSQL persisted content differs')
    docker('proof-untag-active-image', 'image', 'rm', args.image)
    docker('proof-prune-active-image', 'image', 'prune', '--all', '--force')
    retained = result['active_prune_guest'] = engine['guest_status']('erofs-active-prune')
    if not retained.get('installed_images'):
        raise AssertionError('pruning removed the active image binding')
    if docker('proof-read-after-prune-rejection', 'exec', 'erofs-measured', 'psql', '-U', 'postgres', '-Atc',
              'SELECT value FROM erofs_proof')['stdout'].strip() != '42':
        raise AssertionError('rejected pruning disturbed the active container')
    result['postgresql_proof_ms'] = (time.monotonic() - proof_started) * 1000
    docker('remove-container', 'rm', '--force', '--volumes', 'erofs-measured')
    docker('remove-image', 'image', 'prune', '--all', '--force')
    result['after_prune_guest'] = engine['guest_status']('erofs-pruned')
    if result['after_prune_guest'].get('installed_images') or result['after_prune_guest'].get('erofs_mounted_lowers', 0):
        raise AssertionError('pruning left a binding or EROFS mount')
    result['disk_after_prune'] = disk()
    result['semantic_proof_passed'] = True
    observe_idle(engine['native_memory_probe'], result, seconds=30)
    result['passed'] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', type=Path, required=True)
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--image', default='pgvector/pgvector:pg18')
    parser.add_argument('--image-config', default='sha256:82e3de35fda7cbc7663ee057663acc7b2e883ef2a2b1aafef304f63cd7c06246')
    parser.add_argument('--backend', choices=('raw', 'erofs'), required=True)
    parser.add_argument('--tools', type=Path)
    parser.add_argument('--state', choices=('cold', 'prepared', 'restart'), required=True)
    parser.add_argument('--trace', choices=('off', 'detail'), default='off')
    parser.add_argument('--source-revision', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.output = args.output.resolve()
    if not args.output.is_relative_to(SCRATCH) or args.output.exists():
        parser.error('output must be a new ExternalSSD scratch directory')
    if args.backend == 'erofs' and args.tools is None:
        parser.error('--backend erofs requires --tools')
    budget = runpy.run_path(str(HERE / 'pr55-comparison-case.py'))['process_budget']
    runner = runpy.run_path(str(HERE / 'native-fresh-buildx.py'))
    with budget(180) as deadline:
        args.output.mkdir(parents=True, mode=0o700)
        argv = ['--app', str(args.app), '--evidence', str(args.output / 'launcher.json'),
                '--docker', '/opt/homebrew/bin/docker', '--buildx', '/opt/homebrew/lib/docker/cli-plugins/docker-buildx',
                '--compose', '/opt/homebrew/lib/docker/cli-plugins/docker-compose', '--cpus', '2', '--memory-mib', '4096',
                '--snapshot-backend', args.backend, '--startup-tracing', args.trace]
        if args.tools:
            argv += ['--erofs-tools', str(args.tools)]
        return runner['main'](argv, comparison=lambda engine, result: collect(engine, result, args),
                              case_budget=180, deadline_factory=deadline)


if __name__ == '__main__':
    raise SystemExit(main())
