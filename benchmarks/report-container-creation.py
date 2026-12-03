#!/usr/bin/env python3
"""Render a completed, serial create-only matrix without aligning independent clocks."""
import argparse
import csv
import gzip
import hashlib
import itertools
import json
import runpy
import shutil
import statistics
import subprocess
from pathlib import Path


def csv_file(path, rows):
    with path.open('w') as target:
        writer = csv.DictWriter(target, fieldnames=list(dict.fromkeys(k for row in rows for k in row)))
        writer.writeheader()
        writer.writerows(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--receipts', type=Path, required=True)
    parser.add_argument('--index', type=Path, required=True)
    parser.add_argument('--identities', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    module = runpy.run_path(str(Path(__file__).with_name('profile-container-create.py')))
    identities = json.loads(args.identities.read_text())
    index = json.loads(args.index.read_text())
    expected = {(w, s, g, n, 'detail') for w in ('shared', 'unique')
                for s in ('cold', 'reuse', 'restart') for g in ('parent', 'candidate') for n in (1, 2, 3)}
    expected |= {(w, s, 'candidate', 1, 'off') for w in ('shared', 'unique') for s in ('cold', 'reuse', 'restart')}
    actual = {(r['workload'], r['state'], r['group'], r['sample'], r['tracing']) for r in index}
    if actual != expected or len(index) != len(expected):
        raise ValueError('matrix is incomplete or duplicates a case')
    if any(a['ended_unix'] > b['started_unix'] for a, b in itertools.pairwise(index)):
        raise ValueError('matrix fixtures overlapped')
    out = args.output
    (out / 'receipts').mkdir(parents=True, exist_ok=True)
    (out / 'profiles').mkdir(exist_ok=True)
    (out / 'timelines').mkdir(exist_ok=True)
    records, containers, phases, schedules = [], [], [], []
    hosts, guests, archives, image_sets = set(), {}, {}, {}
    for row in index:
        label = row['label']
        if Path(label).name != label:
            raise ValueError('unsafe receipt label')
        source = args.receipts / f'{label}.json'
        raw = source.read_bytes() if source.exists() else gzip.decompress(source.with_suffix('.json.gz').read_bytes())
        data = json.loads(raw)
        if not all(data.get(k) for k in ('passed', 'runtime_cleanup', 'production_unchanged')) or data['elapsed_seconds'] > 180:
            raise ValueError('failed fixture cannot enter matched statistics: ' + label)
        comparison = data['startup_comparison']
        if comparison.get('measurement') != 'creation-only' or comparison['cache_state'] != row['state']:
            raise ValueError('wrong measurement/cache state')
        hashes = data['sha256'].copy()
        guests.setdefault(row['group'], set()).add(hashes.pop('conjet-launchd-linux-arm64'))
        hosts.add(tuple(sorted(hashes.items())))
        archives.setdefault(row['workload'], set()).add(data['service_archive_sha256'])
        image_sets.setdefault(row['workload'], set()).add(tuple(sorted(i['id'] for i in comparison['images'])))
        if data['configured_cpu_count'] != 2 or data['configured_memory_mib'] != 4096:
            raise ValueError('capacity differs')
        sample = comparison['samples'][0]
        resource = comparison['host_resources']
        if any(resource.get(k, 0) for k in ('sampling_errors', 'footprint_sampling_errors', 'memory_samples_dropped', 'native_memory_sampling_errors')):
            raise ValueError('incomplete host resource observations')
        context = {k: row[k] for k in ('workload', 'state', 'group', 'sample', 'tracing')}
        targets = [s['native_memory']['target_mib'] for s in resource['memory_samples'] if s.get('native_memory')]
        records.append({**context, 'receipt': label + '.json.gz', 'source_sha256': hashlib.sha256(raw).hexdigest(),
                        'create_seconds': sample['create_seconds'], 'import_seconds': comparison['image_load_seconds'],
                        'preparation_import_seconds': data.get('creation_preparation', {}).get('image_load_seconds'),
                        'preparation_create_seconds': data.get('creation_preparation', {}).get('samples', [{}])[0].get('create_seconds'),
                        'fixture_seconds': data['elapsed_seconds'], 'host_resource_scope': 'import/create/inspection/cleanup' if row['state'] == 'cold' else 'measured create/inspection/cleanup; preparation excluded',
                        'host_cpu_seconds': resource['cpu_seconds'],
                        'sampled_peak_rss_bytes': resource['sampled_peak_aggregate_rss_bytes'],
                        'sampled_peak_footprint_bytes': resource['sampled_peak_aggregate_physical_footprint_bytes'],
                        'observed_target_min_mib': min(targets) if targets else None,
                        'observed_target_max_mib': max(targets) if targets else None})
        (out / 'receipts' / f'{label}.json.gz').write_bytes(gzip.compress(raw, mtime=0))
        (out / 'receipts' / f'{label}.json').unlink(missing_ok=True)
        if row['tracing'] == 'off':
            continue
        result = module['analyze'](data, identities)
        if row['state'] == 'cold':
            guest_memory = module['detail'].analyze(data)['guest_memory_peak_bytes']
            records[-1].update({'guest_peak.' + key: value for key, value in guest_memory.items()})
        (out / 'profiles' / f'{label}.json').write_text(json.dumps(result, indent=2) + '\n')
        svg = out / 'timelines' / f'{label}.svg'
        svg.write_text(module['timeline'](result, maximum=20_000_000_000 if row['state'] == 'cold' else 500_000_000, caption=f"{row['workload']} / {row['state']} / {row['group']} / sample {row['sample']}"))
        subprocess.run(['rsvg-convert', str(svg), '-o', str(svg.with_suffix('.png'))], check=True)
        schedules.append({**context, **{k: v for k, v in result['schedule'].items() if isinstance(v, (int, float))}})
        for container in result['containers']:
            context_image = {**context, 'image': container['image_label'], 'config': container['image_config_digest']}
            containers.append({**context_image,
                               **{k: container[k] for k in ('owner_elapsed_ns', 'client_create_elapsed_ns', 'client_elapsed_minus_owner_ns', 'owner_thread_cpu_ns', 'guest_request_union_ns')},
                               'guest_profiled_request_cpu_ns': sum(r['guest_cpu_ns'] for r in container['guest_requests']),
                               'guest_profiled_requests': len(container['guest_requests']),
                               **{'host.' + k + '_ns': v for k, v in container['host_exclusive_coverage_ns'].items()}})
            for stage, totals in container['guest_nested_work_totals'].items():
                phases.append({**context_image, 'stage': stage,
                               'exclusive_wall_ns': container['guest_exclusive_coverage_ns'].get(stage.removeprefix('span/'), 0) if stage.startswith('span/') else 0,
                               **totals})
    if len(hosts) != 1 or any(len(v) != 1 for d in (guests, archives, image_sets) for v in d.values()):
        raise ValueError('binary/archive/image identities differ within matched cohort')
    if len(containers) != 144:
        raise ValueError('per-container matrix incomplete')
    for name, rows in [('runs', records), ('containers', containers), ('guest-phases', phases), ('schedules', schedules)]:
        csv_file(out / f'{name}.csv', rows)
    summaries = []
    for workload in ('shared', 'unique'):
        for state in ('cold', 'reuse', 'restart'):
            for group in ('parent', 'candidate'):
                selected = [r for r in records if (r['workload'], r['state'], r['group'], r['tracing']) == (workload, state, group, 'detail')]
                summary = {'workload': workload, 'state': state, 'group': group}
                for key in ('create_seconds', 'import_seconds', 'host_cpu_seconds', 'sampled_peak_rss_bytes', 'sampled_peak_footprint_bytes'):
                    values = [r[key] for r in selected]
                    summary[key] = {'median': statistics.median(values), 'min': min(values), 'max': max(values)}
                summaries.append(summary)
    (out / 'summary.json').write_text(json.dumps(summaries, indent=2) + '\n')
    (out / 'identities.json').write_text(json.dumps({'host_tool_hashes': dict(next(iter(hosts))),
        'guest_hashes': {k: next(iter(v)) for k, v in guests.items()},
        'archive_hashes': {k: next(iter(v)) for k, v in archives.items()},
        'image_configs': {k: list(next(iter(v))) for k, v in image_sets.items()}}, indent=2) + '\n')
    shutil.copyfile(args.index, out / 'matrix-index.json')
    print(f'{len(records)} fixtures, {len(containers)} containers, {len(schedules)} timelines verified')


if __name__ == '__main__':
    main()
