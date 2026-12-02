#!/usr/bin/env python3
"""Exercise retry classification with a 15s total deadline per case."""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

SCRIPT = Path(__file__).with_name('create-dmg-image.sh')


class RetryTests(unittest.TestCase):
    def setUp(self):
        self.started = time.monotonic()
        self.root = Path(tempfile.mkdtemp(prefix='conjet-dmg-test-', dir=os.environ['CONJET_TEST_SCRATCH']))
        self.process = None

    def tearDown(self):
        if self.process is not None:
            try:
                os.killpg(self.process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.process.wait(timeout=max(0.01, 15 - (time.monotonic() - self.started)))
        shutil.rmtree(self.root)
        elapsed = time.monotonic() - self.started
        print(f'{self.id()}: elapsed={elapsed:.3f}s cleanup=passed')
        self.assertLess(elapsed, 15)

    def run_case(self, failures, message, expected, attempts):
        fake = self.root / 'fake.sh'
        fake.write_text('''#!/bin/bash
n=0
[ ! -f "$1/count" ] || n=$(cat "$1/count")
n=$((n + 1))
echo "$n" > "$1/count"
if [ "$n" -le "$2" ]; then
  echo "$3" >&2
  exit 7
fi
echo created
''')
        self.process = subprocess.Popen(
            ['bash', str(SCRIPT), str(self.root / 'logs'), 'bash', str(fake),
             str(self.root), str(failures), message],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        self.process.communicate(timeout=max(0.01, 13 - (time.monotonic() - self.started)))
        self.assertEqual(self.process.returncode, expected)
        self.assertEqual(int((self.root / 'count').read_text()), attempts)
        self.assertEqual(len(list((self.root / 'logs').glob('create-*.log'))), attempts)

    def test_success(self):
        self.run_case(0, '', 0, 1)

    def test_transient_busy(self):
        self.run_case(1, 'hdiutil: create failed - Resource busy', 0, 2)

    def test_persistent_busy(self):
        self.run_case(9, 'hdiutil: create failed - Resource busy', 7, 3)

    def test_other_failure(self):
        self.run_case(9, 'hdiutil: create failed - No space left on device', 7, 1)


if __name__ == '__main__':
    unittest.main()
