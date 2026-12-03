"""Reproduce descriptive Compose-up tables from retained, unshortened receipts."""
import csv
import gzip
import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parent
CHECKS = ROOT / 'checks/up'


def read(path):
    with gzip.open(path, 'rt') as stream:
        return json.load(stream)


def main():
    protocol = json.loads((CHECKS / 'protocol.json').read_text())
    provenance = json.loads((CHECKS / 'prebuilt-provenance.json').read_text())
    expected = {image['name']: image['config'] for image in provenance['images']}
    rows, cases = [], []
    for pair, order in enumerate(protocol['pair_order'], 1):
        for engine in order:
            directory = CHECKS / f'pair-{pair}-{engine}'
            launcher = read(directory / 'launcher.json.gz')
            result = read(directory / 'measurement.json.gz')
            identities = {tag: image['id'] for image in result['images'] for tag in image['tags']}
            assert result['archive_sha256'] == provenance['sha256']
            assert identities == expected
            assert result['mode'] == 'startup-prebuilt'
            resources = result['host_resources']
            cleanup = (launcher.get('runtime_cleanup') is True if engine == 'native' else
                       all(launcher.get(key) is True for key in
                           ('children_reaped', 'vm_service_reaped', 'socket_removed')))
            passed = all((launcher['passed'], result['passed'], result['compose_cleanup'],
                          launcher['production_unchanged'], cleanup,
                          launcher['elapsed_seconds'] <= 180))
            phases = result['phases']
            case = {
                'pair': pair, 'engine': engine, 'passed': passed,
                'samples': len(result.get('up_samples', [])),
                'import_ms': next(row['elapsed_ms'] for row in phases if row['phase'] == 'same-image-import'),
                'compose_cleanup_ms': next(row['elapsed_ms'] for row in phases if row['phase'] == 'compose-cleanup'),
                'case_ms': launcher['elapsed_seconds'] * 1000,
                'cpu_seconds': resources['cpu_seconds'],
                'sampled_peak_rss_mib': resources['sampled_peak_aggregate_rss_bytes'] / 1024**2,
                'sampled_peak_footprint_mib': resources['sampled_peak_aggregate_physical_footprint_bytes'] / 1024**2,
                'sampling_errors': resources['sampling_errors'],
                'footprint_errors': resources['footprint_sampling_errors'],
                'dropped_memory_samples': resources['memory_samples_dropped'],
            }
            cases.append(case)
            for index, sample in enumerate(result.get('up_samples', [])):
                ready = sample['readiness']
                rows.append({
                    'pair': pair, 'engine': engine, 'state': 'first' if index == 0 else 'warm',
                    'passed': passed, 'compose_up_ms': sample['compose_up_ms'],
                    'health_verified_ms': ready['health_verified_ms'],
                    'database_verified_ms': ready['database_verified_ms'],
                    'api_verified_ms': ready['http_verified_ms']['api'],
                    'web_verified_ms': ready['http_verified_ms']['web'],
                    'all_verified_ms': max(ready['database_verified_ms'], ready['health_verified_ms'],
                                           *ready['http_verified_ms'].values()),
                })
    assert len(cases) == 6 and all(case['samples'] == 2 for case in cases)
    for filename, data in [('up-samples.csv', rows), ('up-cases.csv', cases)]:
        with (ROOT / filename).open('w', newline='') as stream:
            writer = csv.DictWriter(stream, fieldnames=list(data[0]))
            writer.writeheader()
            writer.writerows(data)
    (ROOT / 'up-results.json').write_text(json.dumps({'protocol': protocol, 'cases': cases, 'samples': rows}, indent=2) + '\n')
    lines = [
        '# Matched prebuilt ChumMem Compose-up results', '',
        'Three alternating pairs; one first up and one warm up per engine/case.',
        'All times below are milliseconds except CPU seconds and memory MiB.',
        'Readiness columns are sequential verification upper bounds from the same up start,',
        'not independent earliest-ready events. Warm timing excludes the preceding down.', '',
        '| State | Engine | Samples / failures | Up median | Health verified | DB verified | API verified | Web verified |',
        '| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |',
    ]
    metrics = ['compose_up_ms', 'health_verified_ms', 'database_verified_ms', 'api_verified_ms', 'web_verified_ms']
    for state in ['first', 'warm']:
        for engine in ['native', 'kiri']:
            group = [row for row in rows if row['state'] == state and row['engine'] == engine]
            values = ' | '.join(f'{median(row[key] for row in group):,.1f}' for key in metrics)
            lines.append(f"| {state} | {engine} | {len(group)} / {sum(not row['passed'] for row in group)} | {values} |")
    lines += ['', 'Setup, cleanup, case duration and CPU are per-case medians; memory is the maximum sampled peak across cases.',
              'Resource sampling spans import, both ups, verification and Compose cleanup; launcher bootstrap is excluded.'
              , 'These are sampled peaks, not continuous maxima.', '',
              '| Engine | Cases / failures | Import ms | Compose cleanup ms | Launcher elapsed ms | CPU s | Peak RSS MiB | Peak footprint MiB |',
              '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |']
    metrics = ['import_ms', 'compose_cleanup_ms', 'case_ms', 'cpu_seconds', 'sampled_peak_rss_mib', 'sampled_peak_footprint_mib']
    for engine in ['native', 'kiri']:
        group = [case for case in cases if case['engine'] == engine]
        values = ' | '.join(f'{(max if key.startswith("sampled_peak") else median)(case[key] for case in group):,.1f}' for key in metrics)
        lines.append(f"| {engine} | {len(group)} / {sum(not case['passed'] for case in group)} | {values} |")
    lines += ['', 'First up uses a fresh isolated engine and empty disposable volumes after importing the same images.',
              'Warm up retains the engine, its cache and initialized volumes. Host page cache is uncontrolled.',
              'Two CPUs and 4,096 MiB on each engine; real Compose settings and read-only migration bind semantics.',
              'No build, pull, global context change, production restart or installation occurred in this cohort.',
              'Prebuilt images do not qualify rebuilding current ChumMem source.',
              'Native launcher starts its VM before this sampler; Kiri starts its VM lazily during measured work.',
              'Thus resource values describe this workflow scope, not equal VM-boot-inclusive accounting.',
              f"Sampler errors: {sum(c['sampling_errors'] for c in cases)}; footprint errors: {sum(c['footprint_errors'] for c in cases)}; dropped observations: {sum(c['dropped_memory_samples'] for c in cases)}.",
              'Elapsed columns use the launcher clock, including fixture setup/cleanup but excluding interpreter startup.',
              'Parent totals are retained for five cases; the first Native parent stopwatch was not recorded.', '',
              'The full matrix and build comparison are deferred, not passed. Earlier partial attempts remain retained.',
              'This three-pair cohort is descriptive; release still requires results review, independent approval and green CI.',
              'The earlier 8.580-second creation-only observation remains separate from startup readiness.', '',
              'Raw receipts: [checks/up](checks/up). Per-sample values: [up-samples.csv](up-samples.csv).',
              'Per-case resources: [up-cases.csv](up-cases.csv). Reproduce with `python3 analyze-up.py`.', '']
    (ROOT / 'up-results.md').write_text('\n'.join(lines))


if __name__ == '__main__':
    main()
