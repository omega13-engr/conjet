import csv
import gzip
import json
import sys
from pathlib import Path

q = Path(__file__).parent / 'receipts'
out = Path(sys.argv[1])
out.mkdir(exist_ok=True)
rows = []
for index, side in enumerate(['parent', 'candidate', 'candidate', 'parent', 'parent', 'candidate'], 1):
    label = f'{index:02d}-{side}'
    source = q / f'{label}.json.gz'
    with gzip.open(source) as stream:
        data = json.load(stream)
    assert data['passed'] and data['runtime_cleanup'] and data['production_unchanged']
    assert data['creation_attribution_verified']
    assert data['elapsed_seconds'] < 180
    assert data['service_archive_sha256'] == '49af78eda23e60ed03037385fcde91aa8e4b88c2bb43dfb056b2019f97c4cb9d'
    resources = data['startup_comparison']['host_resources']
    for key in ['sampling_errors', 'footprint_sampling_errors', 'memory_samples_dropped', 'native_memory_sampling_errors']:
        assert resources[key] == 0, (label, key)
    peak = max(resources['memory_samples'], key=lambda s: s['aggregate_physical_footprint_bytes'])
    native = peak['native_memory']
    core = next(p for p in peak['processes'] if p['pid'] == native['pid'])
    guest = [row['memory'] for p in data['startup_profiles'] if p['domain'] == 'guest'
             for row in p['profile']['rows'] if row.get('memory')]
    row = {'label': label, 'side': side, 'elapsed_seconds': data['elapsed_seconds'],
           'create_seconds': data['startup_comparison']['samples'][0]['create_seconds'],
           'peak_sample_seconds': peak['elapsed_seconds'],
           'aggregate_footprint': peak['aggregate_physical_footprint_bytes'],
           'core_footprint': core['physical_footprint_bytes'],
           'core_resident': native['host_memory']['resident_bytes'],
           'core_compressed': native['host_memory']['compressed_bytes'],
           'other_footprint': peak['aggregate_physical_footprint_bytes'] - core['physical_footprint_bytes'],
           'system_compressed_logical': native['host_memory']['system_compressed_logical_bytes']}
    for field in ['global.AnonPages', 'global.Cached', 'global.Dirty', 'launch_service.RssAnon']:
        assert guest and all(field in sample for sample in guest), (label, field)
        row['guest_max_' + field] = max(sample[field] for sample in guest)
    rows.append(row)
with (out / 'samples.csv').open('w') as stream:
    writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator='\n')
    writer.writeheader()
    writer.writerows(rows)
(out / 'samples.json').write_text(json.dumps(rows, indent=2) + '\n')

svg = ['<svg xmlns="http://www.w3.org/2000/svg" width="960" height="420" viewBox="0 0 960 420">',
       '<rect width="960" height="420" fill="white"/>',
       '<g font-family="Arial,sans-serif" fill="#233044">',
       '<text x="480" y="28" text-anchor="middle" font-size="20">Unique-workload sampled peak footprint</text>',
       '<text x="480" y="51" text-anchor="middle" font-size="12">Three serial pairs; identical archive and host; no idle or startup-readiness claim</text>']
for tick in range(7):
    y = 340 - tick * 43
    svg.append(f'<line x1="65" y1="{y}" x2="925" y2="{y}" stroke="#e2e7ed"/>')
    svg.append(f'<text x="55" y="{y+4}" text-anchor="end" font-size="12">{tick}</text>')
for index, row in enumerate(rows):
    x = 95 + index * 140
    value = row['aggregate_footprint'] / 2**30
    height = value * 43
    color = '#31688e' if row['side'] == 'parent' else '#d36c37'
    svg.append(f'<rect x="{x}" y="{340-height:.2f}" width="90" height="{height:.2f}" fill="{color}"/>')
    svg.append(f'<text x="{x+45}" y="{330-height:.2f}" text-anchor="middle" font-size="14">{value:.3f}</text>')
    svg.append(f'<text x="{x+45}" y="365" text-anchor="middle" font-size="12">{row["label"]}</text>')
svg.append('<text x="20" y="220" transform="rotate(-90 20 220)" text-anchor="middle" font-size="12">Aggregate footprint (GiB)</text>')
svg.append('<text x="480" y="400" text-anchor="middle" font-size="12">Mixed pair direction; VM accounting dominates; peak non-regression remains unqualified</text></g></svg>')
(out / 'peaks.svg').write_text(''.join(svg))
