"""FIX-006: raw inode watches across a host rename-over-save."""

import json
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

from support import alpine, container, demultiplex


class CompatibilityTests(unittest.TestCase):
    def test_atomic_file_watch(self):
        session = self.compatibility
        source = Path(__file__).resolve().parents[1] / 'fixtures/file_watch.rs'
        toolchain = Path.home() / '.rustup/toolchains/stable-aarch64-apple-darwin'
        with TemporaryDirectory(dir=session.bind_fixture_root()) as temporary:
            root = Path(temporary)
            probe = root / 'probe'
            compiled = session.run_host([
                toolchain / 'bin/rustc', '--edition=2024', '--target=aarch64-unknown-linux-musl',
                '-C', 'linker=' + str(toolchain / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld'),
                '-C', 'opt-level=1', '-C', 'strip=symbols', source, '-o', probe,
            ], text=True, timeout=4)
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            watched = root / 'file'
            watched.write_bytes(b'first')
            with (alpine(self, session) as image, session.stage_bind_fixtures([watched]),
                  container(self, session, 'file-watch-' + uuid4().hex[:10], {
                    'Image': image, 'Cmd': ['sh', '-ec', 'cp /owned/probe /tmp/probe; chmod 755 /tmp/probe; exec /tmp/probe'],
                    'HostConfig': {'NetworkMode': 'none', 'Mounts': [
                        {'Type': 'bind', 'Source': str(root), 'Target': '/owned'}]},
                  }) as (path, _)):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)

                def wait_file(name, seconds):
                    until = time.monotonic() + seconds
                    while time.monotonic() < until:
                        if (root / name).exists():
                            return (root / name).read_text()
                        time.sleep(0.01)
                    status, raw = session.request('GET', path + '/logs?stdout=true&stderr=true')
                    self.fail(f'missing {name}: {status} {demultiplex(self, raw)!r}')

                wait_file('ready', 1)
                replacement = root / 'replacement'
                replacement.write_bytes(b'second')
                replacement.replace(watched)
                events = wait_file('old-events', 2.5)
                mask, parent = map(int, events.split())
                observation = {'old_file_mask': mask, 'parent_control_mask': parent}
                self.addCleanup(session.record, observation)
                self.assertNotEqual(mask & (0x400 | 0x800 | 0x8000), 0, events)
                wait_file('reattached', 1)
                watched.write_bytes(b'third')
                events = wait_file('new-events', 2.5)
                mask, content = events.split(' ', 1)
                self.assertNotEqual(int(mask) & 2, 0, events)
                self.assertEqual(content, 'third')
                status, raw = session.request('POST', path + '/wait?condition=not-running')
                self.assertEqual(status, 200, raw)
                self.assertEqual(json.loads(raw)['StatusCode'], 0)
                observation.update({'reattached_write': True, 'current_content': content})
