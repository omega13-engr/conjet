#!/usr/bin/env python3
"""Run Docker, Compose and Buildx CLI checks and disposable Conjet compatibility cases."""
import argparse
import json
import os
import runpy
import shutil
import sys
from collections import Counter
from functools import partial
from pathlib import Path
from tempfile import TemporaryDirectory, mkdtemp
from types import SimpleNamespace

from compatibility import (
    cleanup_cli,
    cli_smoke,
    command_inventory,
    fixture_assets,
    native_cold,
    release_rehearsal,
)
from compatibility.identity import SCRATCH, private_directory, sha256
from compatibility.run import selection


def save(path, payload):
    pending = path.with_suffix('.tmp')
    pending.write_text(json.dumps(payload, indent=2) + '\n')
    pending.replace(path)


def matrix_client(override):
    installed, _, version, digest = command_inventory.CLIENTS['docker']
    if override:
        candidates = [override]
    elif sha256(Path(installed)) == digest:
        return None
    else:
        candidates = sorted(SCRATCH.glob(f'conjet-speedup-evidence/*/*/clients-{version}/docker'))
    for candidate in candidates:
        binary = candidate.resolve()
        if (binary.is_relative_to(SCRATCH) and binary.is_file() and os.access(binary, os.X_OK)
                and sha256(binary) == digest):
            return binary
    if override:
        raise ValueError('--matrix-docker must match the frozen Docker CLI SHA-256 in ExternalSSD scratch')
    print(f'No pinned Docker {version} found. Fixtures requiring it may fail. Use --matrix-docker.',
          file=sys.stderr)
    return None


OBSERVATION_SECONDS = {'DC-032': 90, 'DC-033': 150, 'DC-056': 150, 'DC-105': 35}
MATRIX_TIMEOUT_CASES = frozenset({
    'DC-014', 'DC-032', 'DC-033', 'DC-034', 'DC-056', 'DC-079',
    'DC-081', 'DC-084', 'DC-090', 'DC-105', 'FIX-007',
})


def case_budget(case, timeouts):
    if case not in MATRIX_TIMEOUT_CASES or not timeouts:
        return native_cold.CASE_WALL_SECONDS
    return timeouts[case]


SDK_PATHS = {
    'CONJET_COMPAT_DOCKER_JAVA_CLASSPATH': 'classpath',
    'CONJET_COMPAT_TESTCONTAINERS_PACKAGE': 'node/node_modules/testcontainers/package.json',
    'CONJET_COMPAT_TESTCONTAINERS_SDK_ROOT': 'dc074-sdk',
    'CONJET_COMPAT_DEVCONTAINER_CLI': 'dc075/node_modules/@devcontainers/cli/dist/spec-node/devContainersSpecCLI.js',
    'CONJET_COMPAT_PYTHON': 'python/bin/python',
}
REQUIRED = {
    'DC-004': ['CONJET_COMPAT_DOCKER_JAVA_CLASSPATH'],
    'DC-005': ['CONJET_COMPAT_TESTCONTAINERS_PACKAGE'],
    'DC-074': ['CONJET_COMPAT_TESTCONTAINERS_PACKAGE', 'CONJET_COMPAT_TESTCONTAINERS_SDK_ROOT'],
    'DC-075': ['CONJET_COMPAT_DEVCONTAINER_CLI'],
    'FIX-007': ['CONJET_VPN_TEST_HOST', 'CONJET_VPN_TEST_ADDRESS'],
}


def prerequisite(case, witness, budget=native_cold.CASE_WALL_SECONDS):
    if case in OBSERVATION_SECONDS and OBSERVATION_SECONDS[case] >= budget:
        return f'{OBSERVATION_SECONDS[case]}s observation exceeds the {budget}s case limit'
    if case == 'DC-079' and not witness:
        return 'requires --upgrade-witness or --matrix-timeouts with a pinned --upgrade-baseline'
    if case in ('DC-005', 'DC-074', 'DC-075') and not shutil.which('node'):
        return 'requires Node.js'
    for key in REQUIRED.get(case, ()):
        if not os.getenv(key) or (key in SDK_PATHS and not Path(os.environ[key]).exists()):
            return f'requires {key}' + (' or --sdk-root' if key in SDK_PATHS else '')
    if case not in native_cold.NATIVE_CASES and case not in cli_smoke.CLI_CASES:
        raise ValueError(f'unregistered runtime case {case}')


def runtime(app, directory, cases, report, witness, assets, timeouts, baseline):
    launch = runpy.run_path(str(Path(__file__).with_name('native-fresh-buildx.py')))
    clients = {key: Path(value[0]) for key, value in command_inventory.CLIENTS.items()}
    rows = report['runtime']
    report['artifacts'] = command_inventory.package_artifacts(app)
    matrix_client = Path(os.environ.get('CONJET_COMPAT_DOCKER', clients['docker']))
    report['matrix_client_sha256'] = sha256(matrix_client)
    for case, name in cases.items():
        budget = case_budget(case, timeouts)
        reason = prerequisite(case, witness or baseline, budget)
        rows[case] = {'name': name, 'status': 'pending', 'wall_budget_seconds': budget}
        if reason:
            rows[case].update(status='blocked', reason=reason)
            print(case, 'blocked', reason, flush=True)
    save(directory / 'summary.json', report)
    for case, row in rows.items():
        if row['status'] != 'pending':
            continue
        evidence = directory / f'{case}.json'
        args = SimpleNamespace(app=app, compatibility_profile=case, evidence=evidence,
                               upgrade_witness=witness, assets=assets,
                               case_budget=row['wall_budget_seconds'], **clients)
        if baseline and case == 'DC-079':
            args.run_upgrade = partial(release_rehearsal.run_upgrade, baseline, app, clients['docker'], launch)
        options = {'fixture': cli_smoke.fixture} if case in cli_smoke.CLI_CASES else {}
        native_cold.run_case(args, launch['LAUNCH'], launch['production'], **options)
        receipt = json.loads(evidence.read_text())
        detail = receipt.get('compatibility', {}).get('cases', {}).get(case, {})
        clean = receipt.get('runtime_cleanup') and receipt.get('production_unchanged')
        interrupted = detail.get('interrupted') or receipt.get('error', '').startswith('KeyboardInterrupt')
        status = ('interrupted' if interrupted else 'timeout' if receipt['timed_out']
                  else 'passed' if receipt['passed'] and clean else 'failed')
        row.update(status=status, seconds=receipt['elapsed_seconds'], evidence=evidence.name,
                   cleanup=receipt['runtime_cleanup'], production_unchanged=receipt.get('production_unchanged'))
        print(f"{case} {status} ({row['seconds']:.2f}s) {row['name']}", flush=True)
        save(directory / 'summary.json', report)
        if not clean or interrupted:
            print('Stopping after interruption or unverified cleanup. See', evidence, file=sys.stderr)
            return False
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', type=Path, default=Path('/Applications/Conjet.app'))
    parser.add_argument('--cli-plugin', type=Path, action='append',
                        help='trusted docker-NAME executable for an unavailable CLI family, repeatable')
    parser.add_argument('--matrix-docker', type=Path,
                        help='checksum-pinned Docker CLI in ExternalSSD scratch for the matrix fixtures')
    parser.add_argument('--suite', choices=['all', 'runtime', 'cli', 'cleanup', 'extended'], default='all')
    parser.add_argument('--case', action='append', help='run a named runtime case only, repeatable')
    parser.add_argument('--matrix-timeouts', action='store_true',
                        help='use bounded matrix budgets for the eleven extended compatibility cases')
    parser.add_argument('--sdk-root', type=Path, default=os.getenv('CONJET_COMPAT_SDK_ROOT'),
                        help='private ExternalSSD directory with pinned SDK clients')
    upgrade = parser.add_mutually_exclusive_group()
    upgrade.add_argument('--upgrade-baseline', type=Path, help='rehearse DC-079 with a pinned published app in scratch')
    upgrade.add_argument('--upgrade-witness', type=Path, help='installed upgrade rehearsal report for DC-079')
    inputs = parser.add_mutually_exclusive_group()
    inputs.add_argument('--prepare-fixtures', type=Path, help='build pinned test inputs only, into a new directory')
    inputs.add_argument('--fixtures', type=Path, help='use prepared helper binaries and service images')
    args = parser.parse_args()
    if args.cli_plugin and (args.suite not in ('cli', 'all') or args.case or args.prepare_fixtures):
        parser.error('--cli-plugin requires a CLI phase')
    try:
        plugins = command_inventory.optional_plugins(args.cli_plugin)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    if args.sdk_root:
        try:
            sdk = private_directory(args.sdk_root.resolve(strict=True))
        except (OSError, ValueError) as error:
            parser.error(str(error))
        for key, relative in SDK_PATHS.items():
            os.environ.setdefault(key, str(sdk / relative))
        for key, relative in [('CONJET_COMPAT_DNS_PROBE', 'dns-probe'), ('CONJET_COMPAT_VPN_PROBES', 'vpn')]:
            if (sdk / relative).exists():
                os.environ.setdefault(key, str(sdk / relative))
    if args.upgrade_baseline:
        if not args.matrix_timeouts or not args.upgrade_baseline.is_dir():
            parser.error('--upgrade-baseline requires --matrix-timeouts and an existing directory')
        args.upgrade_baseline = args.upgrade_baseline.resolve()
        if not args.upgrade_baseline.is_relative_to(SCRATCH):
            parser.error('--upgrade-baseline must be in ExternalSSD scratch')
    if args.upgrade_witness and not args.upgrade_witness.is_file():
        parser.error('--upgrade-witness requires an existing JSON report')
    cases = {name: name for name in cli_smoke.CLI_CASES}
    matrix = selection('all')
    cases.update(sorted((item['id'], item['name']) for item in matrix))
    timeouts = {item['id']: item.get('timeout_seconds', native_cold.CASE_WALL_SECONDS)
                for item in matrix if item['id'] in MATRIX_TIMEOUT_CASES} if args.matrix_timeouts else {}
    if args.suite == 'cleanup':
        cases = {name: name for name in cleanup_cli.CASES}
    elif args.suite == 'extended':
        cases = {key: cases[key] for key in sorted(MATRIX_TIMEOUT_CASES)}
    if args.case:
        if args.suite == 'cli' or set(args.case) - cases.keys():
            parser.error('--case requires known runtime case names')
        cases = {name: cases[name] for name in args.case}
        args.suite = 'runtime'
    if args.prepare_fixtures or args.fixtures:
        if not SCRATCH.parents[1].is_mount() or args.suite == 'cli':
            parser.error('fixture inputs require runtime cases and ExternalSSD')
        try:
            if args.prepare_fixtures:
                fixture_assets.prepare(args.prepare_fixtures, cases)
                return 0
            args.fixtures = private_directory(args.fixtures.resolve(strict=True))
            if 'DC-052' in cases:
                os.environ['CONJET_COMPAT_DNS_PROBE'] = str(args.fixtures / 'dns-probe')
                os.environ['CONJET_COMPAT_DNS_CLASS'] = str(args.fixtures / 'DnsProbe.class')
            if 'DC-059' in cases:
                os.environ['CONJET_COMPAT_VPN_PROBES'] = str(args.fixtures / 'vpn')
        except (OSError, ValueError) as error:
            parser.error(str(error))
    app = args.app.resolve()
    if args.suite != 'cli' and (not app.is_dir() or not (
            app == Path('/Applications/Conjet.app') or app.is_relative_to(SCRATCH))):
        parser.error('use the installed Conjet.app or a staged app under ExternalSSD scratch')
    if not SCRATCH.parents[1].is_mount():
        parser.error('ExternalSSD must be mounted')
    if args.suite != 'cli':
        override = args.matrix_docker or os.environ.get('CONJET_COMPAT_DOCKER')
        try:
            binary = matrix_client(Path(override) if override else None)
        except ValueError as error:
            parser.error(str(error))
        if binary:
            os.environ['CONJET_COMPAT_DOCKER'] = str(binary)
    directory = Path(mkdtemp(prefix='docker-compat-', dir=SCRATCH))
    print('Report directory', directory, flush=True)
    report = {'suite': args.suite, 'runtime': {}, 'finished': False}
    save(directory / 'summary.json', report)
    if args.suite != 'cli' and not runtime(
            app, directory, cases, report, args.upgrade_witness, args.fixtures, timeouts, args.upgrade_baseline):
        return 1
    counts = Counter(row['status'] for row in report['runtime'].values())
    report['runtime_counts'] = dict(counts)
    if counts:
        print('Runtime', dict(counts))
    if args.suite in ('all', 'cli'):
        with TemporaryDirectory(dir=SCRATCH, prefix='cli-checks-') as scratch:
            inventory = command_inventory.collect(Path(scratch), probe_options=True, extra_plugins=plugins)
        save(directory / 'cli.json', inventory)
        report['cli'] = {key: dict(Counter(row['status'] for row in inventory[key].values()))
                         for key in ('commands', 'option_checks')}
        report['cli']['help_gaps'] = inventory['help_gaps']
        report['cli']['missing_frozen_options'] = len(inventory['missing_frozen_options'])
        print('CLI', report['cli'])
        if inventory['missing_frozen_options']:
            print('Missing frozen options (see cli.json)', ', '.join(inventory['missing_frozen_options'][:5]))
    report['finished'] = True
    save(directory / 'summary.json', report)
    failed = counts['failed'] or counts['timeout']
    cli = report.get('cli', {})
    failed = failed or any(key in cli.get('option_checks', {}) for key in ('timeout', 'rejected'))
    incomplete = counts['blocked'] or any(
        status != 'accepted' for status in cli.get('option_checks', {}))
    incomplete = incomplete or any(status != 'available' for status in cli.get('commands', {}))
    incomplete = incomplete or cli.get('missing_frozen_options', 0) > 0
    return 1 if failed else 2 if incomplete else 0


if __name__ == '__main__':
    raise SystemExit(main())
