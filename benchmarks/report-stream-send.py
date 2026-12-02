#!/usr/bin/env python3
"""Render a small, serial stream-send experiment; preserve independent clocks."""
import argparse
import gzip
import hashlib
import itertools
import json
import runpy
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
profile = runpy.run_path(str(HERE / 'profile-container-create.py'))
csv_file = runpy.run_path(str(HERE / 'report-container-creation.py'))['csv_file']


def validate_cohort(index, receipts):
    if not index or len({r['label'] for r in index}) != len(index):
        raise ValueError('empty/duplicate experiment')
    if any(a['ended_unix'] > b['started_unix'] for a, b in itertools.pairwise(index)):
        raise ValueError('fixtures overlapped')
    identities, binaries = {}, {}
    for row, data in zip(index, receipts, strict=True):
        if not all(data.get(k) for k in ('passed', 'runtime_cleanup', 'production_unchanged')):
            raise ValueError('failed fixture cannot enter matched statistics: ' + row['label'])
        if data['elapsed_seconds'] > 180:
            raise ValueError('fixture deadline exceeded')
        comparison = data['startup_comparison']
        if comparison.get('measurement') != 'creation-only' or comparison['cache_state'] != 'cold':
            raise ValueError('requires cold creation-only measurement')
        if data['configured_cpu_count'] != 2 or data['configured_memory_mib'] != 4096:
            raise ValueError('capacity differs')
        identity = (data['service_archive_sha256'], tuple(sorted(i['id'] for i in comparison['images'])))
        if identities.setdefault(row['workload'], identity) != identity:
            raise ValueError('image/archive identity differs')
        hashes = data['sha256']
        if binaries.setdefault(row['group'], hashes) != hashes:
            raise ValueError('same-binary trace control differs')
        if row['tracing'] == 'off' and (data['startup_timings'] or data['startup_profiles']):
            raise ValueError('trace-off control emitted records')
    return identities, binaries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--receipts', type=Path, required=True)
    parser.add_argument('--index', type=Path, required=True)
    parser.add_argument('--identities', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    index = json.loads(args.index.read_text())
    raws = []
    for row in index:
        label = row['label']
        if Path(label).name != label:
            raise ValueError('unsafe label')
        path = args.receipts / (label + '.json')
        raws.append(path.read_bytes() if path.exists() else gzip.decompress(path.with_suffix('.json.gz').read_bytes()))
    receipts = [json.loads(raw) for raw in raws]
    identities, binaries = validate_cohort(index, receipts)
    labels = json.loads(args.identities.read_text())
    out = args.output
    for name in ('receipts', 'profiles', 'timelines'):
        (out / name).mkdir(parents=True, exist_ok=True)
    runs, containers, host_io, guest_work = [], [], [], []
    for row, raw, data in zip(index, raws, receipts, strict=True):
        label = row['label']
        comparison = data['startup_comparison']
        resource = comparison['host_resources']
        if any(resource.get(k, 0) for k in ('sampling_errors', 'footprint_sampling_errors', 'memory_samples_dropped', 'native_memory_sampling_errors')):
            raise ValueError('resource sampling loss')
        targets = [s['native_memory']['target_mib'] for s in resource['memory_samples'] if s.get('native_memory')]
        context = {k: row[k] for k in ('label', 'workload', 'group', 'tracing')}
        runs.append({**context, 'receipt_sha256': hashlib.sha256(raw).hexdigest(),
                     'create_seconds': comparison['samples'][0]['create_seconds'],
                     'import_seconds': comparison['image_load_seconds'],
                     'fixture_seconds': data['elapsed_seconds'], 'host_cpu_seconds': resource['cpu_seconds'],
                     'sampled_peak_rss_bytes': resource['sampled_peak_aggregate_rss_bytes'],
                     'sampled_peak_footprint_bytes': resource['sampled_peak_aggregate_physical_footprint_bytes'],
                     'observed_target_min_mib': min(targets) if targets else None,
                     'observed_target_max_mib': max(targets) if targets else None})
        (out / 'receipts' / (label + '.json.gz')).write_bytes(gzip.compress(raw, mtime=0))
        if row['tracing'] == 'off':
            continue
        result = profile['analyze'](data, labels)
        (out / 'profiles' / (label + '.json')).write_text(json.dumps(result, indent=2) + '\n')
        svg = out / 'timelines' / (label + '.svg')
        svg.write_text(profile['timeline'](result, maximum=20_000_000_000, caption=label))
        subprocess.run(['rsvg-convert', str(svg), '-o', str(svg.with_suffix('.png'))], check=True)
        for container in result['containers']:
            image = {**context, 'image': container['image_label'], 'config': container['image_config_digest']}
            containers.append({**image, **{k: container[k] for k in ('owner_elapsed_ns', 'client_create_elapsed_ns', 'owner_thread_cpu_ns')},
                               **{'host.' + k + '_ns': v for k, v in container['host_exclusive_coverage_ns'].items()}})
            streams = {r['guest_request']: r for r in container['host_stream_io']}
            if len(streams) != container['host_nested_totals'].get('stream_payload_send', {}).get('count', 0):
                raise ValueError('incomplete stream I/O instrumentation')
            for request in container['guest_requests']:
                correlated = {**image, 'guest_request': request['request'], 'action': request['action']}
                for operation in streams.get(request['request'], {}).get('operations', []):
                    host_io.append({**correlated, **{k: operation[k] for k in ('stage', 'elapsed_ns', 'cpu_ns', 'count', 'bytes', 'failed')},
                                    'non_cpu_ns': max(0, operation['elapsed_ns'] - operation['cpu_ns'])})
                for operation in request['nested_work']:
                    guest_work.append({**correlated, **operation})
        if not any(c['host_stream_io'] for c in result['containers']):
            raise ValueError('new stream I/O instrumentation absent')
    for name, rows in [('runs', runs), ('containers', containers), ('host-io', host_io), ('guest-requests', guest_work)]:
        csv_file(out / (name + '.csv'), rows)
    (out / 'index.json').write_text(json.dumps(index, indent=2) + '\n')
    (out / 'identities.json').write_text(json.dumps({'images_archives': identities, 'binaries': binaries}, indent=2) + '\n')
    print(f'{len(runs)} serial fixtures, {len(containers)} container rows, {len(host_io)} correlated I/O rows')


if __name__ == '__main__':
    main()
