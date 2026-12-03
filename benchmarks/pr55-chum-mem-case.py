#!/usr/bin/env python3
"""One isolated real-project build or readiness case under the approved budget."""
import argparse
import hashlib
import http.client
import json
import runpy
import socket
import subprocess
import time
import urllib.request
from contextlib import ExitStack
from pathlib import Path

from compatibility.chum_mem import restore_migration_directory_modes, stage_source
from compatibility.startup_comparison import verify_owned
from compatibility.startup_resources import Sampler

HERE = Path(__file__).resolve().parent
SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')


def measure(engine, result, args):
    verify_owned([engine])
    for port in (63000, 63001, 65432):
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            probe.bind(('0.0.0.0', port))
    contract = runpy.run_path(str(HERE / 'docker-comparison.py'))
    pins = json.loads(args.pins.read_text())
    qualified = None
    if args.mode == 'startup-prebuilt':
        provenance = json.loads(args.archive_provenance.read_text())
        qualified = {'archive_sha256': provenance['sha256'],
                     'images': [{'id': image['config'], 'tags': [image['name']]} for image in provenance['images']]}
        if len(qualified['images']) != 4:
            raise RuntimeError('prebuilt provenance must identify four service images')
        result['prebuilt_provenance'] = provenance
    elif args.mode == 'startup':
        build = json.loads(args.build_receipt.read_text())
        clean = (build.get('runtime_cleanup') is True or all(build.get(key) is True
                 for key in ('children_reaped', 'vm_service_reaped', 'socket_removed')))
        qualified = build.get('comparison', build.get('startup_comparison', {}))
        if not (build.get('passed') and build.get('production_unchanged') and clean
                and qualified.get('passed') and qualified.get('compose_cleanup')
                and qualified.get('mode') == 'builds' and qualified.get('base_images') == pins['images']):
            raise RuntimeError('service archive lacks a successful isolated build/cleanup receipt')
        if qualified.get('chum_mem_source') != pins['source']:
            raise RuntimeError('service archive was built from different source')
    project = args.output / 'project'
    stage_source(args.project, project, result)
    restore_migration_directory_modes(args.project / 'infra/migrations', project / 'infra/migrations')
    if result['chum_mem_source'] != pins['source']:
        raise RuntimeError('ChumMem working source changed after protocol freeze')
    # Only immutable base references change in the disposable build context.
    # Compose itself, application settings and mount semantics stay identical.
    replacements_by_file = pins['dockerfile_replacements'] if args.mode != 'startup-prebuilt' else {}
    for filename, replacements in replacements_by_file.items():
        path = project / filename
        text = path.read_text()
        for old, new in replacements.items():
            if old not in text:
                raise RuntimeError('Dockerfile no longer matches pinned source')
            text = text.replace(old, new)
        path.write_text(text)
    result.update(passed=False, engine=engine['name'], mode=args.mode,
                  base_images=pins['images'], phases=[], expected_warm_restarts=args.warm_samples if args.mode != 'startup-prebuilt' else 0,
                  expected_warm_ups=args.warm_samples if args.mode == 'startup-prebuilt' else 0)
    with ExitStack() as stack:
        clients = contract['configure_clients'](engine['config'], contract['contract'](), stack)
        result['clients'] = clients
        sampler = Sampler(engine.get('resource_pid', engine['peer_pid']), result,
                          vm_baseline=engine.get('vm_baseline'), native_probe=engine.get('native_memory_probe'),
                          max_samples=2048)
        stack.callback(lambda: (args.output / 'measurement.json').write_text(json.dumps(result, indent=2) + '\n'))
        stack.callback(sampler.close)
        prefix = [clients['docker'], '--config', str(engine['config']), '--host', 'unix://' + str(engine['endpoint'])]
        env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin', 'HOME': str(engine['config']),
               'DOCKER_CONFIG': str(engine['config']), 'TMPDIR': str(args.output),
               'POSTGRES_PASSWORD': 'isolated-comparison-only',
               'DATABASE_URL': 'postgres://chum_mem:isolated-comparison-only@postgres:5432/chum_mem'}
        compose = ['compose', '--env-file', '/dev/null', '--project-name', 'chum-mem',
                   '--file', str(project / 'docker-compose.yml')]

        def command(name, argv, *, checked=True):
            row = {'phase': name, 'elapsed_ms': None, 'exit_code': None, 'error': None}
            result['phases'].append(row)
            started = time.monotonic_ns()
            try:
                log = args.output / f"{len(result['phases']):03d}-{name}.stdout.log"
                errors = log.with_name(log.name.replace('.stdout.', '.stderr.'))
                row.update(log=str(log), stderr_log=str(errors))
                with log.open('w') as stdout, errors.open('w') as stderr:
                    proc = subprocess.run([*prefix, *map(str, argv)], env=env, stdout=stdout, stderr=stderr, text=True, check=False)
                row['exit_code'] = proc.returncode
                if checked and proc.returncode:
                    raise RuntimeError(f'{name} exited {proc.returncode}')
                return log.read_text()
            except BaseException as error:
                row['error'] = str(error) or type(error).__name__
                raise
            finally:
                row['elapsed_ms'] = (time.monotonic_ns() - started) / 1e6

        def verify_capacity():
            connection = contract['TOOLS']['UnixHTTP'](engine['endpoint'], engine['peer_pid'])
            try:
                path = '/kiri/resources' if engine['name'] == 'kiri' else '/v1.44/info'
                capacity = contract['TOOLS']['api'](connection, 'GET', path, (200,))
                actual = ((capacity['running_cpus'], capacity['running_memory_mib']) if engine['name'] == 'kiri'
                          else (capacity['NCPU'], capacity['MemTotal'] // 1024**2))
                if actual != (2, 4096):
                    raise RuntimeError('ChumMem running capacity differs')
                result['running_capacity'] = capacity
            finally:
                connection.close()

        def inspect_images():
            names = ['pgvector/pgvector:pg18', 'chum-mem-api:latest', 'chum-mem-worker:latest', 'chum-mem-web:latest']
            images = json.loads(command('image-identities', ['image', 'inspect', *names]))
            if len(images) != 4 or any(i['Architecture'] != 'arm64' for i in images):
                raise RuntimeError('wrong service image count or platform')
            result['images'] = [{'id': i['Id'], 'tags': i['RepoTags']} for i in images]
            return names

        http_reader = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def readiness(label, origin, previous=None):
            ids = command(label + '-ids', [*compose, 'ps', '--all', '--quiet']).split()
            inspected = json.loads(command(label + '-health', ['inspect', *ids]))
            if len(inspected) != 4 or any(not s['State']['Running'] or s['State'].get('OOMKilled') for s in inspected):
                raise RuntimeError('stack is incomplete, stopped or OOM-killed')
            generations = {s['Id']: s['State']['StartedAt'] for s in inspected}
            if previous is not None and (generations.keys() != previous.keys()
                    or any(generations[key] == value for key, value in previous.items())):
                raise RuntimeError('warm restart did not preserve IDs and advance every start generation')
            health = {s['Name']: s['State'].get('Health', {}).get('Status') for s in inspected}
            if any(value not in (None, 'healthy') for value in health.values()):
                raise RuntimeError('stack did not reach declared health checks')
            healthy_ms = (time.monotonic_ns() - origin) / 1e6
            database = command(label + '-db-ready', [*compose, 'exec', '-T', 'postgres', 'psql', '-U', 'chum_mem', '-d', 'chum_mem', '-Atc', 'SELECT 1'])
            database_ms = (time.monotonic_ns() - origin) / 1e6
            if database.strip() != '1':
                raise RuntimeError('database query canary differs')
            postgres = [s for s in inspected if s.get('Config', {}).get('Labels', {}).get('com.docker.compose.service') == 'postgres']
            mounts = [m for s in postgres for m in s.get('Mounts', []) if m.get('Destination') == '/docker-entrypoint-initdb.d']
            if len(postgres) != 1 or len(mounts) != 1 or mounts[0].get('RW') is not False or mounts[0].get('Type') != 'bind':
                raise RuntimeError('migration mount is not the declared read-only bind')
            migration = next(p for p in sorted((project / 'infra/migrations').iterdir()) if p.is_file())
            digest = command(label + '-migration-content', [*compose, 'exec', '-T', 'postgres',
                             'sha256sum', '/docker-entrypoint-initdb.d/' + migration.name]).split()[0]
            if digest != hashlib.sha256(migration.read_bytes()).hexdigest():
                raise RuntimeError('mounted migration bytes differ from staged source')

            http_times = {}
            for name, url in [('api', 'http://127.0.0.1:63001/ready'), ('web', 'http://127.0.0.1:63000/')]:
                end = time.monotonic() + 5
                while True:
                    try:
                        with http_reader.open(url, timeout=.2) as response:
                            if response.status != 200:
                                raise RuntimeError('readiness status differs')
                        http_times[name] = (time.monotonic_ns() - origin) / 1e6
                        break
                    except (OSError, http.client.HTTPException):
                        if time.monotonic() >= end:
                            raise
                        time.sleep(.05)
            result.setdefault('readiness', []).append({'sample': label, 'health': health, 'http_verified_ms': http_times, 'database_verified_ms': database_ms, 'health_verified_ms': healthy_ms, 'start_generations': generations})
            return generations

        try:
            if args.mode == 'builds':
                absent = command('fresh-store', ['image', 'ls', '--quiet'])
                if absent.strip():
                    raise RuntimeError('build case did not start with an empty image store')
                command('cold-build', [*compose, '--progress', 'plain', 'build', 'api', 'worker', 'web'])
                verify_capacity()
                command('cached-build', [*compose, '--progress', 'plain', 'build', 'api', 'worker', 'web'])
                command('postgres-pull', ['pull', '--platform', 'linux/arm64', pins['images']['postgres']])
                command('postgres-tag', ['tag', pins['images']['postgres'], 'pgvector/pgvector:pg18'])
                names = inspect_images()
                archive = args.output / 'services.tar'
                command('export-images', ['save', '-o', archive, *names])
                with archive.open('rb') as stream:
                    result['archive_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
                result['archive'] = str(archive)
            else:
                with args.archive.open('rb') as stream:
                    result['archive_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
                if result['archive_sha256'] != qualified['archive_sha256']:
                    raise RuntimeError('startup archive bytes differ from verified provenance')
                command('same-image-import', ['load', '-i', args.archive])
                inspect_images()
                def tagged(images):
                    return {tag: image['id'] for image in images for tag in image['tags']}
                if tagged(result['images']) != tagged(qualified['images']):
                    raise RuntimeError('imported image configurations differ from verified provenance')
                generations = None
                for index in range(args.warm_samples + 1):
                    label = 'cold' if index == 0 else f'warm-{index}'
                    origin = time.monotonic_ns()
                    if args.mode == 'startup-prebuilt':
                        if index:
                            command('warm-down-preserve-volumes', [*compose, 'down', '--timeout', '2'])
                        origin = time.monotonic_ns()
                        command(label + '-compose-up', [*compose, 'up', '-d', '--no-build', '--pull', 'never'])
                        up_ms = (time.monotonic_ns() - origin) / 1e6
                        until = time.monotonic() + 90
                        while True:
                            ids = command(label + '-readiness-ids', [*compose, 'ps', '--all', '--quiet']).split()
                            states = json.loads(command(label + '-readiness-poll', ['inspect', *ids])) if ids else []
                            healthy = len(states) == 4 and all(s['State']['Running']
                                and s['State'].get('Health', {}).get('Status', 'healthy') == 'healthy'
                                and not s['State'].get('OOMKilled') for s in states)
                            if healthy:
                                break
                            if time.monotonic() >= until:
                                raise TimeoutError('service health readiness deadline')
                            time.sleep(.2)
                        verify_capacity()
                        readiness(label, origin)
                        cluster = command(label + '-volume-identity', [*compose, 'exec', '-T', 'postgres',
                                          'psql', '-U', 'chum_mem', '-d', 'chum_mem', '-Atc',
                                          'SELECT system_identifier FROM pg_control_system()']).strip()
                        if not cluster.isdecimal():
                            raise RuntimeError('database cluster identity is empty or nonnumeric')
                        if index and cluster != result['postgres_cluster_id']:
                            raise RuntimeError('warm up did not retain the initialized database volume')
                        result['postgres_cluster_id'] = cluster
                        result.setdefault('up_samples', []).append({
                            'state': 'fresh-engine/empty-volumes/after-import' if index == 0 else 'same-engine/initialized-volumes/retained-cache',
                            'compose_up_ms': up_ms, 'readiness': result['readiness'][-1],
                            'host_page_cache': 'uncontrolled; no global cache flush',
                        })
                    else:
                        if index == 0:
                            command('cold-create', [*compose, 'create', '--no-build', '--pull', 'never'])
                        else:
                            command(label + '-restart', [*compose, 'restart', '--timeout', '2'])
                        command(label + '-up-to-healthy', [*compose, 'up', '--detach', '--no-build', '--pull', 'never', '--wait', '--wait-timeout', '90'])
                        verify_capacity()
                        generations = readiness(label, origin, generations)
                result['completed_warm_ups' if args.mode == 'startup-prebuilt' else 'completed_warm_restarts'] = args.warm_samples
            result['passed'] = True
        except BaseException as error:
            result['error'] = str(error) or type(error).__name__
            raise
        finally:
            try:
                command('compose-cleanup', [*compose, 'down', '--volumes', '--timeout', '2'])
                remaining = command('verify-container-cleanup', ['ps', '--all', '--quiet'])
                volumes = command('verify-volume-cleanup', ['volume', 'ls', '--quiet'])
                result['compose_cleanup'] = not remaining.strip() and not volumes.strip()
                if not result['compose_cleanup']:
                    result['passed'] = False
                    raise RuntimeError('owned ChumMem resources remain')
            except BaseException as error:
                result['passed'] = False
                result['cleanup_error'] = str(error) or type(error).__name__
                raise
            finally:
                result['cleanup_attempted'] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', choices=['native', 'kiri'], required=True)
    parser.add_argument('--mode', choices=['builds', 'startup', 'startup-prebuilt'], required=True)
    parser.add_argument('--app', type=Path, required=True)
    parser.add_argument('--project', type=Path, required=True)
    parser.add_argument('--pins', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--archive', type=Path)
    parser.add_argument('--build-receipt', type=Path)
    parser.add_argument('--archive-provenance', type=Path)
    parser.add_argument('--warm-samples', type=int, default=5)
    args = parser.parse_args()
    args.output = args.output.resolve()
    if args.output.exists() or not args.output.is_relative_to(SCRATCH) or args.warm_samples != (1 if args.mode == 'startup-prebuilt' else 5):
        parser.error('new ExternalSSD output and the frozen warm sample count are required')
    if args.mode == 'startup' and (not args.archive or not args.build_receipt):
        parser.error('startup requires the same qualified archive for both engines')
    if args.mode == 'startup-prebuilt' and (not args.archive or not args.archive_provenance):
        parser.error('prebuilt startup requires archive and verified provenance')
    budget = 600 if args.mode == 'builds' else 180
    wrapper = runpy.run_path(str(HERE / 'pr55-comparison-case.py'))
    clients = runpy.run_path(str(HERE / 'docker-comparison.py'))['client_paths']()
    with wrapper['process_budget'](budget) as deadline:
        args.output.mkdir(mode=0o700, parents=True)
        def comparison(engine, result):
            measure(engine, result, args)
        if args.engine == 'native':
            runner = runpy.run_path(str(HERE / 'native-fresh-buildx.py'))
            argv = ['--app', str(args.app), '--evidence', str(args.output / 'launcher.json'),
                    '--docker', str(clients['docker']), '--buildx', str(clients['buildx']),
                    '--compose', str(clients['compose']), '--memory-mib', '4096']
            return runner['main'](argv, comparison=comparison, case_budget=budget, deadline_factory=deadline)
        runner = runpy.run_path(str(HERE / 'kiri-first-use.py'))
        argv = ['--app', str(args.app), '--project', str(args.project), '--archive', str(args.archive or args.output),
                '--output', str(args.output / 'launcher.json'), '--warm-samples', '0']
        return runner['main'](argv, comparison=comparison, case_budget=budget, memory_mib=4096, deadline_factory=deadline)


if __name__ == '__main__':
    raise SystemExit(main())
