"""Report every package case using revalidated comparison receipts."""

import argparse
import json
import os
from pathlib import Path

if __package__:
    from .command_inventory import package_artifacts, verify_comparison
    from .deadline import CASE_WALL_SECONDS
    from .identity import SCRATCH, sha256
    from .run import MATRIX, runner_hashes, selection
else:
    from command_inventory import package_artifacts, verify_comparison
    from deadline import CASE_WALL_SECONDS
    from identity import SCRATCH, sha256
    from run import MATRIX, runner_hashes, selection


BASELINE = frozenset(f'DC-{index:03d}' for index in range(1, 89))
STATUSES = ('passed', 'failed', 'partial', 'blocked', 'incomplete', 'untested')


def read_deferral(file):
    if file.resolve() != file or not file.is_relative_to(SCRATCH):
        raise ValueError('use canonical ExternalSSD deferral paths')
    receipt = json.loads(file.read_text())
    if (receipt.get('engine') not in ('Conjet', 'Docker')
            or receipt.get('status') != 'incomplete'
            or receipt.get('passed') is not False or receipt.get('started') is not False
            or receipt.get('cleanup_required') is not False
            or receipt.get('timed_out') is not False
            or receipt.get('wall_budget_seconds') != CASE_WALL_SECONDS):
        raise ValueError('invalid unstarted deadline deferral')
    reason = receipt.get('reason')
    rows = receipt.get('cases')
    case = {'passed': False, 'status': 'incomplete', 'started': False,
            'wall_budget_seconds': CASE_WALL_SECONDS}
    if (not isinstance(reason, str) or not reason.strip()
            or not isinstance(rows, dict) or not rows
            or any(row != case for row in rows.values())):
        raise ValueError('invalid deadline deferral cases or reason')
    return receipt


def read_timeout(file, artifacts, reference):
    if file.resolve() != file or not file.is_relative_to(SCRATCH):
        raise ValueError('use canonical ExternalSSD timeout paths')
    receipt = json.loads(file.read_text())
    elapsed = receipt.get('elapsed_seconds')
    phase = receipt.get('timeout_phase')
    if (receipt.get('passed') is not False or receipt.get('started') is not True
            or receipt.get('timed_out') is not True
            or receipt.get('wall_budget_seconds') != CASE_WALL_SECONDS
            or type(elapsed) not in (int, float) or not 0 <= elapsed < float('inf')
            or not isinstance(phase, str) or not phase.strip()):
        raise ValueError('invalid started deadline timeout')
    engine = receipt.get('engine')
    if engine == 'Docker':
        identity = {'engine': receipt.get('engine_sha256'), 'kernel': receipt.get('kernel_sha256')}
        cleanup = all(receipt.get('cleanup', {}).get(key) is True
                      for key in ('vm_removed', 'children_reaped', 'production_unchanged'))
        expected = reference
    elif engine == 'Conjet':
        identity = {'app': receipt.get('app_executable_sha256'),
                    'engine': receipt.get('sha256', {}).get('Conjet Core'),
                    'guest': receipt.get('sha256', {}).get('conjet-launchd-linux-arm64'),
                    'kernel': receipt.get('native_artifacts', {}).get('NativeCore/Image')}
        cleanup = (receipt.get('runtime_cleanup') is True
                   and receipt.get('production_unchanged') is True)
        expected = artifacts
    else:
        raise ValueError('timeout names an unknown engine')
    if identity != expected:
        raise ValueError('timeout belongs to a different engine or package')
    return receipt.get('profile'), {
        'receipt': str(file), 'engine': engine, 'status': 'incomplete', 'timed_out': True,
        'elapsed_seconds': elapsed, 'timeout_phase': phase, 'cleanup': cleanup,
        'wall_budget_seconds': CASE_WALL_SECONDS,
    }


def record(artifacts, receipts, blocked, deferrals=(), timeouts=()):
    cases = {case['id']: {'name': case['name'], 'status': 'untested', 'attempts': []}
             for case in selection('all')}
    if not BASELINE <= cases.keys():
        raise ValueError('the matrix is missing a baseline case')
    if blocked.keys() - cases.keys():
        raise ValueError('a blocked case is absent from the matrix')
    rejected = []
    reference = None
    for file in receipts:
        try:
            verified = verify_comparison(file, artifacts)
            comparator = verified['artifacts']['reference']
            if reference is not None and comparator != reference:
                raise ValueError('reference engine or kernel changed')
            reference = comparator
        except (OSError, ValueError, KeyError, TypeError) as error:
            rejected.append({'receipt': str(file), 'error': str(error)})
            continue
        for case, row in verified['cases'].items():
            status = 'passed' if row['passed'] else 'failed'
            outcome = cases[case]
            outcome['status'] = status
            outcome['attempts'].append({
                'receipt': str(file), 'status': status,
                **{lane: {key: row[lane].get(key)
                          for key in ('passed', 'elapsed_seconds', 'wall_budget_seconds',
                                      'cleanup', 'timed_out', 'fixture_sha256')}
                   for lane in ('candidate', 'reference')},
            })

    for identifier, reason in blocked.items():
        outcome = cases[identifier]
        if outcome['status'] == 'passed':
            raise ValueError(f'{identifier} already passed')
        outcome.update(status='blocked', blocked_reason=reason)

    for file in deferrals:
        try:
            receipt = read_deferral(file)
            if receipt['cases'].keys() - cases.keys():
                raise ValueError('a deferred case is absent from the matrix')
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            rejected.append({'receipt': str(file), 'error': str(error)})
            continue
        for key in receipt['cases']:
            outcome = cases[key]
            outcome.setdefault('deferrals', []).append({
                'receipt': str(file), 'engine': receipt['engine'],
                'reason': receipt['reason'], 'wall_budget_seconds': CASE_WALL_SECONDS,
            })
            if outcome['status'] != 'blocked':
                outcome['status'] = 'incomplete'

    for file in timeouts:
        try:
            identifier, timeout = read_timeout(file, artifacts, reference)
            if identifier not in cases:
                raise ValueError('a timed-out case is absent from the matrix')
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            rejected.append({'receipt': str(file), 'error': str(error)})
            continue
        outcome = cases[identifier]
        outcome['attempts'].append(timeout)
        if outcome['status'] == 'untested':
            outcome['status'] = 'incomplete'

    def totals(keys):
        counts = dict.fromkeys(STATUSES, 0)
        for key in keys:
            counts[cases[key]['status']] += 1
        return {**counts, 'total': len(keys)}

    baseline = totals(BASELINE)
    expanded = totals(cases.keys() - BASELINE)
    return {
        'candidate': artifacts, 'reference': reference,
        'matrix_sha256': sha256(MATRIX), 'harness_sha256': runner_hashes(),
        'baseline': baseline, 'expanded': expanded, 'rejected_receipts': rejected,
        'cases': cases,
        'complete': not rejected and all(x['passed'] == x['total'] for x in (baseline, expanded)),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--comparison', type=Path, action='append', default=[],
                        help='use in chronological order, retaining unsuccessful attempts')
    parser.add_argument('--deferral', type=Path, action='append', default=[],
                        help='record an unstarted case under the current deadline')
    parser.add_argument('--timeout', type=Path, action='append', default=[],
                        help='record a started cold lane that exceeded its remaining work budget')
    parser.add_argument('--blocked', action='append', default=[], metavar='CASE=REASON')
    args = parser.parse_args()
    for path in (args.app, args.evidence):
        if path != path.resolve() or not path.is_relative_to(SCRATCH):
            parser.error('use canonical ExternalSSD paths')
    blocked = {}
    for entry in args.blocked:
        case, _, reason = entry.partition('=')
        if case in blocked or not reason.strip():
            parser.error('give each blocked case one reason')
        blocked[case] = reason
    output = record(package_artifacts(args.app), args.comparison, blocked, args.deferral, args.timeout)
    os.umask(0o077)
    with args.evidence.open('x') as stream:
        json.dump(output, stream, indent=2)
        stream.write('\n')
    print(json.dumps({key: output[key] for key in ('baseline', 'expanded', 'complete')}))
    return int(not output['complete'])


if __name__ == '__main__':
    raise SystemExit(main())
