"""Report every package case using revalidated comparison receipts."""

import argparse
import json
import os
from pathlib import Path

if __package__:
    from .command_inventory import package_artifacts, verify_comparison
    from .identity import SCRATCH, sha256
    from .run import MATRIX, runner_hashes, selection
else:
    from command_inventory import package_artifacts, verify_comparison
    from identity import SCRATCH, sha256
    from run import MATRIX, runner_hashes, selection


BASELINE = frozenset(f'DC-{index:03d}' for index in range(1, 89))
STATUSES = ('passed', 'failed', 'partial', 'blocked', 'untested')


def record(artifacts, receipts, blocked):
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
    output = record(package_artifacts(args.app), args.comparison, blocked)
    os.umask(0o077)
    with args.evidence.open('x') as stream:
        json.dump(output, stream, indent=2)
        stream.write('\n')
    print(json.dumps({key: output[key] for key in ('baseline', 'expanded', 'complete')}))
    return int(not output['complete'])


if __name__ == '__main__':
    raise SystemExit(main())
