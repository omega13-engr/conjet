#!/usr/bin/env python3
"""Run Docker, Compose and Buildx CLI checks and disposable Conjet compatibility cases."""
import argparse
import json
import os
import runpy
import sys
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory, mkdtemp
from types import SimpleNamespace

from compatibility import cli_smoke, command_inventory, native_cold
from compatibility.identity import SCRATCH, sha256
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


def runtime(app, directory, cases, report):
    launch = runpy.run_path(str(Path(__file__).with_name('native-fresh-buildx.py')))
    clients = {key: Path(value[0]) for key, value in command_inventory.CLIENTS.items()}
    rows = report['runtime']
    report['artifacts'] = command_inventory.package_artifacts(app)
    matrix_client = Path(os.environ.get('CONJET_COMPAT_DOCKER', clients['docker']))
    report['matrix_client_sha256'] = sha256(matrix_client)
    for case in cases:
        rows[case] = {'status': 'pending' if case in native_cold.NATIVE_CASES or case in cli_smoke.CLI_CASES
                      else 'unavailable', 'name': cases[case]}
    for case, row in rows.items():
        if row['status'] != 'pending':
            continue
        if case == 'FIX-007' and not (os.getenv('CONJET_VPN_TEST_HOST') and os.getenv('CONJET_VPN_TEST_ADDRESS')):
            row.update(status='unavailable', reason='requires CONJET_VPN_TEST_HOST and CONJET_VPN_TEST_ADDRESS')
            continue
        evidence = directory / f'{case}.json'
        args = SimpleNamespace(app=app, compatibility_profile=case, evidence=evidence, **clients)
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
    parser.add_argument('--matrix-docker', type=Path,
                        help='checksum-pinned Docker CLI in ExternalSSD scratch for the matrix fixtures')
    parser.add_argument('--suite', choices=['all', 'runtime', 'cli'], default='all')
    parser.add_argument('--case', action='append', help='run a named runtime case only, repeatable')
    args = parser.parse_args()
    cases = {name: name for name in cli_smoke.CLI_CASES}
    cases.update(sorted((item['id'], item['name']) for item in selection('all')))
    if args.case:
        if args.suite == 'cli' or set(args.case) - cases.keys():
            parser.error('--case requires known runtime case names')
        cases = {name: cases[name] for name in args.case}
        args.suite = 'runtime'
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
    if args.suite != 'cli' and not runtime(app, directory, cases, report):
        return 1
    counts = Counter(row['status'] for row in report['runtime'].values())
    report['runtime_counts'] = dict(counts)
    if counts:
        print('Runtime', dict(counts))
    if args.suite != 'runtime':
        with TemporaryDirectory(dir=SCRATCH, prefix='cli-checks-') as scratch:
            inventory = command_inventory.collect(Path(scratch), probe_options=True)
        save(directory / 'cli.json', inventory)
        report['cli'] = {key: dict(Counter(row['status'] for row in inventory[key].values()))
                         for key in ('commands', 'option_checks')}
        print('CLI', report['cli'])
    report['finished'] = True
    save(directory / 'summary.json', report)
    failed = counts['failed'] or counts['timeout']
    cli = report.get('cli', {})
    failed = failed or any(key in cli.get('option_checks', {}) for key in ('timeout', 'rejected'))
    incomplete = counts['unavailable'] or any(
        status != 'accepted' for status in cli.get('option_checks', {}))
    incomplete = incomplete or any(status != 'available' for status in cli.get('commands', {}))
    return 1 if failed else 2 if incomplete else 0


if __name__ == '__main__':
    raise SystemExit(main())
