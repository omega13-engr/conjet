"""Exercise Docker profile validation and bundled-Core updates in isolated homes."""
import json
import os
from pathlib import Path
import subprocess
import signal
import tempfile
import unittest

CLI = os.environ.get('CONJET_TEST_CLI')
SCRATCH = Path(os.environ.get('CONJET_TEST_SCRATCH', '/Volumes/ExternalSSD/dev_workspace/tmp'))


class NativeUpdateTests(unittest.TestCase):
    def setUp(self):
        if not CLI or not Path(CLI).is_file():
            self.fail('CONJET_TEST_CLI must point to the built CLI')
        self.tmp = tempfile.TemporaryDirectory(prefix='conjet-update-test-', dir=SCRATCH)
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.config = self.home / 'config.toml'
        self.config.write_text('[vm]\nruntime = "native-docker"\n')
        self.env = {**os.environ, 'CONJET_HOME': str(self.home), 'CONJET_PROFILE': 'default',
                    'CONJET_DISABLE_MENU_BAR_APP': '1', 'CONJET_DISABLE_BACKGROUND_SERVICE_REGISTRATION': '1',
                    'DOCKER_CONFIG': str(self.home / 'docker')}

    def invoke(self, *args, command='update'):
        before = self.config.read_bytes()
        process = subprocess.Popen([CLI, command, *args], env=self.env,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   text=True, start_new_session=True)
        try:
            stdout, stderr = process.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        result = subprocess.CompletedProcess(process.args, process.returncode, stdout, stderr)
        self.assertEqual(before, self.config.read_bytes())
        self.assertFalse((self.home / 'run/conjetd.sock').exists())
        self.assertFalse((self.home / 'run/docker.sock').exists())
        self.assertFalse((self.home / 'run/native-data').exists())
        return result

    def test_excess_resources_are_rejected_before_saving_or_starting(self):
        for command in ('start', 'restart'):
            for flag, value in (('--cpu', '1000000'), ('--memory', '1000000G'), ('--disk', '1000000000G')):
                with self.subTest(command=command, flag=flag):
                    result = self.invoke(flag, value, command=command)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(flag, result.stderr)
                    self.assertIn('exceeds', result.stderr)
                    self.assertNotIn('updated', result.stdout)

    def test_incompatible_architecture_and_backend_never_start_a_vm(self):
        for arch, backend in (('amd64', 'hvf-experimental'), ('aarch64', 'qemu')):
            with self.subTest(arch=arch, backend=backend):
                result = self.invoke('--arch', arch, '--vm-type', backend, command='start')
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('requires --arch', result.stderr)

    def test_qemu_rejects_appliance_updates_and_respects_disabled_shell(self):
        self.config.write_text('[vm]\nbackend = "qemu"\nruntime = "native-docker"\n[ssh]\nenabled = false\n')
        update = self.invoke()
        self.assertNotEqual(update.returncode, 0)
        self.assertIn('Conjet Core updates do not apply', update.stderr)
        for command in ('ssh', 'shell'):
            with self.subTest(command=command):
                result = self.invoke('--', 'uname', '-m', command=command)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('QEMU shell access is disabled', result.stderr)
        self.assertFalse((self.home / 'state/vm/qemu').exists())

    def test_plain_update_is_successful_guidance(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('no separate VM image update is performed', result.stdout)
        self.assertIn('brew upgrade --cask conjet', result.stdout)
        self.assertEqual(result.stderr, '')

    def test_json_does_not_claim_update_or_version_check(self):
        result = self.invoke('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertIs(payload['ok'], True)
        self.assertIs(payload['updated'], False)
        self.assertIs(payload['updateCheckPerformed'], False)

    def test_mutating_options_are_not_silently_ignored(self):
        for args in [('--force',), ('--restart',), ('--image', '/missing.img')]:
            with self.subTest(args=args):
                result = self.invoke(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('cannot update Core assets separately', result.stderr)

    def test_invalid_options_still_fail(self):
        for args in [('--unknown',), ('--restart', '--no-restart')]:
            with self.subTest(args=args):
                self.assertNotEqual(self.invoke(*args).returncode, 0)


if __name__ == '__main__':
    unittest.main()
