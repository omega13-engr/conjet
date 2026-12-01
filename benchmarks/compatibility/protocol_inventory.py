"""Inventory the pinned BuildKit session and OCI registry operations."""

import argparse
import json
import os
from pathlib import Path
import re

from command_inventory import runtime_results
from identity import SCRATCH, sha256
from run import HERE, selection


def registry_operations(document):
    section = document.partition('#### Endpoints\n')[2].partition('#### Error Codes\n')[0]
    rows = {}
    for line in section.splitlines():
        columns = [column.strip() for column in line.strip('|').split('|')]
        if not columns[0].startswith('end-'):
            continue
        number, methods, target, success, failure = columns
        verbs = re.findall(r'`([A-Z]+)`', methods)
        if not verbs or not target.startswith('`/v2/'):
            raise ValueError(f'invalid registry endpoint {number}')
        for verb in verbs:
            row_id = f'{number} {verb}'
            if row_id in rows:
                raise ValueError(f'duplicate registry endpoint {row_id}')
            rows[row_id] = {
                'method': verb, 'target': target.strip('`'),
                'success_statuses': [int(code) for code in re.findall(r'\d{3}', success)],
                'failure_statuses': [int(code) for code in re.findall(r'\d{3}', failure)],
            }
    if not rows:
        raise ValueError('OCI registry endpoint table is missing')
    return rows


def session_methods(document, *, control_only=False):
    package = re.search(r'^package ([\w.]+);', document, re.MULTILINE)
    if package is None:
        raise ValueError('missing protobuf package')
    rows = {}
    for service, body in re.findall(r'^service (\w+)\s*\{\s*(.*?)^}', document, re.MULTILINE | re.DOTALL):
        methods = re.findall(
            r'^\s*rpc (\w+)\s*\(\s*(stream )?([\w.]+)\s*\)\s*'
            r'returns\s*\(\s*(stream )?([\w.]+)\s*\)', body, re.MULTILINE,
        )
        if len(methods) != len(re.findall(r'^\s*rpc\b', body, re.MULTILINE)):
            raise ValueError(f'unrecognized RPC declaration in {service}')
        for method, request_stream, request, response_stream, response in methods:
            if control_only and method != 'Session':
                continue
            row_id = f'/{package[1]}.{service}/{method}'
            if row_id in rows:
                raise ValueError(f'duplicate RPC declaration {row_id}')
            rows[row_id] = {'request': request, 'response': response,
                            'request_stream': bool(request_stream), 'response_stream': bool(response_stream)}
    if not rows:
        raise ValueError('missing session RPC declarations')
    return rows


def session_transport(document):
    rows = {header: {'kind': 'metadata'} for header in re.findall(
        r'^\s*headerSession\w+\s*=\s*"(X-Docker-Expose-Session-[\w-]+)"',
        document, re.MULTILINE,
    )}
    protocols = re.findall(r'dialer\(ctx, "([\w-]+)", meta\)', document)
    if not rows or len(protocols) != 1:
        raise ValueError('missing BuildKit session transport declarations')
    rows[protocols[0]] = {'kind': 'http_upgrade'}
    return rows


PARSERS = {'registry': registry_operations, 'session': session_methods,
           'transport': session_transport, 'control': lambda document: session_methods(document, control_only=True)}


def read_inventory(inputs, manifest, case_ids):
    rows = {}
    for filename, source in manifest['sources'].items():
        path = inputs / filename
        if sha256(path) != source['sha256']:
            raise ValueError(f'protocol source hash mismatch: {filename}')
        for row_id, row in PARSERS[source['format']](path.read_text()).items():
            if row_id in rows:
                raise ValueError(f'duplicate protocol operation {row_id}')
            rows[row_id] = {'source': filename, 'owner': source['owner'], **row}
    mappings = manifest['planned_cases']
    if mappings.keys() - rows.keys():
        raise ValueError('protocol mapping does not match a pinned operation')
    for row_id, row in rows.items():
        fixtures = mappings.get(row_id, [])
        if row_id in mappings and (not fixtures or {case['id'] for case in fixtures} - case_ids
                                   or not all(case['assertion'].strip() for case in fixtures)):
            raise ValueError(f'missing fixture or assertion for {row_id}')
        row['planned_cases'] = fixtures
    return rows


def runtime_coverage(rows, results):
    counts = dict.fromkeys(('passed', 'failed', 'partial', 'untested', 'unmapped'), 0)
    for row in rows.values():
        planned = row['planned_cases']
        if not planned:
            status = 'unmapped'
        elif row['owner'] == 'BuildKit':
            # Build outputs alone do not identify the session RPC, metadata,
            # or BuildKit version used by both engine lanes.
            status = 'untested'
            row['runtime_requirement'] = 'matching BuildKit version and operation trace from both engines'
        else:
            observed = {
                case['id']: results.get(case['id'], {'status': 'untested', 'latest_receipt': None})
                for case in planned
            }
            row['case_results'] = observed
            statuses = {result['status'] for result in observed.values()}
            if 'failed' in statuses:
                status = 'failed'
            elif statuses == {'passed'}:
                status = 'passed'
            elif 'passed' in statuses:
                status = 'partial'
            else:
                status = 'untested'
        row['status'] = status
        counts[status] += 1
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--inputs', required=True, type=Path)
    parser.add_argument('--evidence', required=True, type=Path)
    parser.add_argument('--app', type=Path, help='exact optimized package for runtime verification')
    parser.add_argument('--comparison', type=Path, action='append', default=[],
                        help='paired receipt in chronological order')
    args = parser.parse_args()
    if bool(args.app) != bool(args.comparison):
        parser.error('runtime coverage requires an app and its comparison receipts')
    paths = [args.inputs, args.evidence, *args.comparison]
    if args.app:
        paths.append(args.app)
    if any(path != path.resolve() or not path.is_relative_to(SCRATCH) for path in paths):
        parser.error('use canonical ExternalSSD paths')
    manifest_path = HERE / 'protocol-sources.json'
    manifest = json.loads(manifest_path.read_text())
    case_ids = {case['id'] for case in selection('all')}
    receipt = {'manifest_sha256': sha256(manifest_path), 'complete': False}
    if args.app:
        receipt['runtime_complete'] = False
    os.umask(0o077)
    with args.evidence.open('x') as out:
        try:
            rows = read_inventory(args.inputs, manifest, case_ids)
            receipt.update(sources=manifest['sources'], operations=rows,
                           unmapped=sum(not row['planned_cases'] for row in rows.values()))
            receipt['complete'] = bool(rows) and receipt['unmapped'] == 0
            if args.app:
                artifacts, results = runtime_results(args.app, args.comparison)
                counts = runtime_coverage(rows, results)
                receipt.update(candidate_artifacts=artifacts, runtime_counts=counts,
                               runtime_complete=bool(rows) and counts['passed'] == len(rows))
        except (KeyError, OSError, ValueError) as error:
            receipt['error'] = str(error)
        json.dump(receipt, out, indent=2, sort_keys=True)
        out.write('\n')
    return 0 if receipt.get('runtime_complete', receipt['complete']) else 1


if __name__ == '__main__':
    raise SystemExit(main())
