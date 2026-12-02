#!/usr/bin/env python3
"""Compare synchronized host peak samples; never sum per-process maxima."""
import gzip
import json
from pathlib import Path

root = Path(__file__).parent / 'receipts'
rows = []
for label in ('idle-parent-unique', 'idle-candidate-unique',
              'converged-parent-unique', 'converged-candidate-unique'):
    with gzip.open(root / f'{label}.json.gz') as stream:
        data = json.load(stream)
    resources = data['startup_comparison']['host_resources']
    sample = max(resources['memory_samples'],
                 key=lambda row: row['aggregate_physical_footprint_bytes'])
    assert sample['aggregate_physical_footprint_bytes'] == resources['sampled_peak_aggregate_physical_footprint_bytes']
    native = sample['native_memory']
    core = next(p for p in sample['processes'] if p['pid'] == native['pid'])
    assert core['physical_footprint_bytes'] == native['host_memory']['physical_footprint_bytes']
    assert sum(p['physical_footprint_bytes'] for p in sample['processes']) == sample['aggregate_physical_footprint_bytes']
    rows.append({
        'label': label,
        'sample_seconds': sample['elapsed_seconds'],
        'native_sample_span_seconds': sample['native_memory_end_seconds'] - sample['native_memory_start_seconds'],
        'aggregate_footprint_bytes': sample['aggregate_physical_footprint_bytes'],
        'core_footprint_bytes': core['physical_footprint_bytes'],
        'core_resident_bytes': native['host_memory']['resident_bytes'],
        'core_compressed_bytes': native['host_memory']['compressed_bytes'],
        'other_process_footprint_bytes': sample['aggregate_physical_footprint_bytes'] - core['physical_footprint_bytes'],
        'core_footprint_minus_resident_and_compressed_bytes': core['physical_footprint_bytes'] - native['host_memory']['resident_bytes'] - native['host_memory']['compressed_bytes'],
    })
print(json.dumps(rows, indent=2))
