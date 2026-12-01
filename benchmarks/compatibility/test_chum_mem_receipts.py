"""Check ChumMem image handoff before any archive reaches Docker."""

import json
import stat
from pathlib import Path
import runpy
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

from chum_mem import CODEX_IMPORT_PROMPT, import_codex_session, restore_migration_directory_modes


class ChumMemReceiptsTests(unittest.TestCase):
    def setUp(self):
        benchmarks = Path(__file__).resolve().parents[1]
        with patch.object(sys, 'path', [str(benchmarks), *sys.path]):
            runner = runpy.run_path(str(benchmarks / 'native-fresh-buildx.py'))
        self.load = runner['load_chum_mem_services']
        self.digest = runner['digest']
        self.scratch = Path(self.enterContext(tempfile.TemporaryDirectory(dir=runner['SCRATCH'])))
        self.report = {'chum_mem_source': {'snapshot_sha256': 'source'}, 'sha256': {'core': 'core'},
                       'app_version': 'test', 'configured_cpu_count': 4, 'configured_memory_mib': 4096}
        self.images = {name: 'sha256:' + character * 64
                       for name, character in zip(('api', 'worker', 'web'), 'abc')}
        self.rust = self.receipt('rust', ('api', 'worker'))
        self.web = self.receipt('web', ('web',))
        self.docker = Mock(side_effect=lambda label, *_args, **_kwargs: SimpleNamespace(
            stdout=self.images.get(label.removeprefix('loaded-source-image-'), '') + '\n'))

    def receipt(self, label, services):
        path = self.scratch / f'{label}.json'
        archive = path.with_suffix('.images.tar')
        archive.write_text(label)
        path.write_text(json.dumps({
            **self.report, 'passed': True, 'runtime_cleanup': True, 'production_unchanged': True,
            'elapsed_seconds': 30, 'chum_mem_built_images': {name: self.images[name] for name in services},
            'chum_mem_archive_sha256': self.digest(archive),
        }))
        return path

    def test_loads_only_after_complete_receipt_validation(self):
        self.load((self.rust, self.web), self.docker, self.report)
        self.assertEqual(self.report['chum_mem_loaded_images'], self.images)
        self.assertEqual(self.docker.call_args_list[:2], [
            call('load-source-built-images-0', 'image', 'load', '-i',
                 self.rust.with_suffix('.images.tar'), timeout=45),
            call('load-source-built-images-1', 'image', 'load', '-i',
                 self.web.with_suffix('.images.tar'), timeout=45),
        ])
        self.assertEqual(self.docker.call_count, 5)

    def test_rejects_modified_archive_and_mixed_source(self):
        original = self.web.read_text()
        changed = json.loads(original)
        changed['chum_mem_source'] = {'snapshot_sha256': 'other'}
        self.web.write_text(json.dumps(changed))
        with self.assertRaisesRegex(RuntimeError, 'does not match'):
            self.load((self.rust, self.web), self.docker, self.report)
        self.web.write_text(original)
        self.web.with_suffix('.images.tar').write_text('modified')
        with self.assertRaisesRegex(RuntimeError, 'does not match'):
            self.load((self.rust, self.web), self.docker, self.report)
        self.docker.assert_not_called()

    def test_rejects_incomplete_or_overlapping_receipts(self):
        with self.assertRaisesRegex(RuntimeError, 'requires source-built'):
            self.load((self.web,), self.docker, self.report)
        with self.assertRaisesRegex(RuntimeError, 'does not match'):
            self.load((self.rust, self.rust, self.web), self.docker, self.report)
        self.docker.assert_not_called()

    def test_rejects_wrong_image_id_after_load(self):
        self.docker.side_effect = None
        self.docker.return_value = SimpleNamespace(stdout='sha256:' + 'd' * 64)
        with self.assertRaisesRegex(RuntimeError, 'image digest'):
            self.load((self.rust, self.web), self.docker, self.report)
        self.assertNotIn('chum_mem_loaded_images', self.report)

    def test_staged_bind_retains_source_traversal_permissions(self):
        source, staged = (self.scratch / name for name in ('original', 'staged'))
        for root in (source, staged):
            (root / 'nested').mkdir(parents=True)
        source.chmod(0o755)
        (source / 'nested').chmod(0o750)
        staged.chmod(0o700)
        (staged / 'nested').chmod(0o700)
        restore_migration_directory_modes(source, staged)
        self.assertEqual(stat.S_IMODE(staged.stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE((staged / 'nested').stat().st_mode), 0o750)
        self.assertEqual(stat.S_IMODE(self.scratch.stat().st_mode), 0o700)

    @patch('chum_mem.shutil.which', return_value='/test/node')
    def test_importer_uses_only_owned_jsonl_and_explicit_api(self, _node):
        source = self.scratch / 'source-importer.ts'
        source.write_text('test fixture')
        summary = {'sessionsImported': 1, 'eventsImported': 1, 'sessionsFailed': 0}
        launch = Mock(return_value=SimpleNamespace(stdout='Run finished\n' + json.dumps(
            {'summary': summary}, indent=2)))
        imported = import_codex_session(source, self.scratch, 'owned-project', launch, self.report)
        self.assertEqual(self.report['chum_mem_codex_import']['stats'], summary)
        owned = self.scratch / 'codex-sessions'
        rows = [json.loads(row) for row in (owned / 'rollout-fixture.jsonl').read_text().splitlines()]
        self.assertEqual(rows[0]['payload']['id'], imported)
        self.assertEqual(rows[1]['payload']['content'][0]['text'], CODEX_IMPORT_PROMPT)
        launch.assert_called_once_with('import-codex-session', [
            '/test/node', self.scratch / 'import-sessions.ts', '--yes', '--roots', str(owned),
            '--max-files', '1', '--project', 'owned-project', '--server', 'http://127.0.0.1:63001',
        ], timeout=30)
