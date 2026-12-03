import json
import os
from pathlib import Path
import signal
import subprocess
import time

q = Path(__file__).parent
repo = Path('/Volumes/ExternalSSD/dev_workspace/tmp/conjet-oci-layers')
for index, side in enumerate(['parent', 'candidate', 'candidate', 'parent', 'parent', 'candidate'], 1):
    started = time.monotonic()
    label = f'{index:02d}-{side}'
    evidence = q / f'{label}.json'
    command = ['python3', str(repo / 'benchmarks/native-fresh-buildx.py'),
               '--app', str(q / f'{side}.app'), '--evidence', str(evidence),
               '--docker', '/opt/homebrew/bin/docker',
               '--buildx', '/opt/homebrew/lib/docker/cli-plugins/docker-buildx',
               '--compose', '/opt/homebrew/lib/docker/cli-plugins/docker-compose',
               '--cpus', '2', '--memory-mib', '4096',
               '--chum-mem-project', '/Users/sly/Workspace/Org/chum-mem',
               '--service-images', str(q / 'unique-final.tar'),
               '--creation-only', '--startup-warm-samples', '0',
               '--startup-tracing', 'detail', '--sample-native-memory']
    with (q / f'{label}.log').open('w') as log:
        process = subprocess.Popen(command, cwd=repo, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True,
                                   env={**os.environ, 'PYTHONDONTWRITEBYTECODE': '1', 'TMPDIR': str(q)})
        try:
            process.wait(timeout=max(.01, 160 - (time.monotonic() - started)))
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=max(.01, 178 - (time.monotonic() - started)))
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=max(.01, 179 - (time.monotonic() - started)))
            raise RuntimeError(f'{label} exceeded work budget; inspect cleanup before another case')
    data = json.loads(evidence.read_text())
    row = {'label': label, 'exit': process.returncode, 'wall_seconds': time.monotonic() - started,
           'passed': data['passed'], 'cleanup': data.get('runtime_cleanup'),
           'production_unchanged': data.get('production_unchanged'), 'error': data.get('error')}
    print(json.dumps(row), flush=True)
    if not data.get('runtime_cleanup') or not data.get('production_unchanged') or process.returncode:
        raise RuntimeError(f'{label} failed; inspect before continuing')
