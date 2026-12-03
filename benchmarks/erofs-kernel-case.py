#!/usr/bin/env python3
"""Run an isolated kernel test (15s), or external creation fixture (180s total)."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')
CASES = ('artifact_mount_identity_links_modes_and_remount',
         'layer_semantics_under_private_writable_overlay',
         'conversion_cancellation_and_unpublished_recovery',
         'killed_publication_recovers_and_retries',
         'unavailable_kernel_uses_raw_fallback', 'single_layer_creation_fixture')


def archive(path, files):
    with path.open('xb') as output:
        for ino, (name, mode, data) in enumerate([*files, ('TRAILER!!!', 0, b'')], 1):
            encoded = name.encode() + b'\0'
            fields = [ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0]
            header = b'070701' + ''.join(f'{field:08x}' for field in fields).encode()
            output.write(header + encoded)
            output.write(b'\0' * (-(len(header) + len(encoded)) % 4))
            output.write(data)
            output.write(b'\0' * (-len(data) % 4))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('kernel', 'init', 'tests', 'tools', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--case', choices=CASES, required=True)
    parser.add_argument('--layer', type=Path, help='pinned external layer; creation fixture has the authorized 180s total budget')
    args = parser.parse_args()
    output = args.output.resolve()
    if not output.is_relative_to(SCRATCH) or output.exists():
        parser.error('output must be a new ExternalSSD scratch path')
    if bool(args.layer) != (args.case == 'single_layer_creation_fixture'):
        parser.error('--layer is required only for the external single-layer creation fixture')
    seconds = 180 if args.layer else 15
    memory = 4096 if args.layer else 1024
    budget = runpy.run_path(str(HERE / 'pr55-comparison-case.py'))['process_budget']
    result = {'case': args.case, 'budget_seconds': seconds, 'passed': False,
              'timed_out': False, 'cleanup': False, 'network': 'none', 'memory_mib': memory, 'cpus': 2}
    started = time.monotonic()
    try:
        with budget(seconds, reserve=10 if args.layer else 2):
            with args.kernel.open('rb') as kernel:
                result['kernel_sha256'] = hashlib.file_digest(kernel, 'sha256').hexdigest()
            with tempfile.TemporaryDirectory(prefix='erofs-unit-', dir=output.parent) as temporary:
                root = Path(temporary)
                files = [(name, 0o040755, b'') for name in ('etc', 'etc/conjet')]
                for name, source in [('init', args.init), ('tests', args.tests),
                                     ('etc/conjet/mkfs.erofs', args.tools / 'mkfs.erofs'),
                                     ('etc/conjet/fsck.erofs', args.tools / 'fsck.erofs')]:
                    data = source.read_bytes()
                    result[name + '_sha256'] = hashlib.sha256(data).hexdigest()
                    files.append((name, 0o100500, data))
                files.append(('case', 0o100400, ('layer_store::erofs_tests::' + args.case + '\n').encode()))
                files.append(('etc/conjet/erofs-snapshot.json', 0o100400,
                              (args.tools / 'erofs-snapshot.json').read_bytes()))
                archive(root / 'init.cpio', files)
                del files
                with (root / 'disk.raw').open('xb') as disk:
                    disk.truncate(3 * 1024**3 if args.layer else 64 * 1024 * 1024)
                populate = []
                if args.layer:
                    with args.layer.open('rb') as layer:
                        result['layer_sha256'] = hashlib.file_digest(layer, 'sha256').hexdigest()
                    (root / 'content').mkdir()
                    shutil.copyfile(args.layer, root / 'content/input.tar')
                    populate = ['-d', str(root / 'content')]
                subprocess.run(['/opt/homebrew/opt/e2fsprogs/sbin/mke2fs', '-q', '-F', '-t', 'ext4', *populate, str(root / 'disk.raw')], check=True)
                command = ['/opt/homebrew/bin/qemu-system-aarch64', '-machine', 'virt,accel=hvf',
                           '-cpu', 'host', '-smp', '2', '-m', str(memory), '-display', 'none', '-monitor', 'none',
                           '-serial', 'stdio', '-no-reboot', '-nic', 'none', '-kernel', str(args.kernel),
                           '-initrd', str(root / 'init.cpio'), '-append', 'console=ttyAMA0 quiet rdinit=/init',
                           '-drive', f'file={root / "disk.raw"},if=none,id=data,format=raw',
                           '-device', 'virtio-blk-device,drive=data']
                result['command'] = command
                with output.with_suffix('.log').open('w') as log:
                    proc = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT)
                log = output.with_suffix('.log').read_text()
                result['exit'] = proc.returncode
                case_passed = not proc.returncode and 'CONJET_EROFS_CASE_EXIT=0' in log and '1 passed' in log
            result['scratch_removed'] = not root.exists()
        result.update(passed=case_passed, cleanup=True)
        if not case_passed:
            raise RuntimeError('kernel case failed; see serial log')
    except BaseException as error:
        result['error'] = str(error)
        result['timed_out'] = isinstance(error, (TimeoutError, subprocess.TimeoutExpired))
        raise
    finally:
        result['elapsed_seconds'] = time.monotonic() - started
        output.write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result))


if __name__ == '__main__':
    main()
