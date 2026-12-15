"""Verify DNS probe provisioning without starting an engine."""

import hashlib
import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import run


class DNSProbeTests(unittest.TestCase):
    def setUp(self):
        run.load_tests('test_network.py')
        import test_network
        self.network = test_network
        self.scratch = Path(self.enterContext(TemporaryDirectory(dir=run.SCRATCH)))
        self.session = Mock()
        self.session.connection.root = self.scratch / 'session'
        self.probe = self.scratch / 'dns-probe'
        self.enterContext(patch.dict(os.environ, CONJET_COMPAT_DNS_PROBE=str(self.probe)))

    def load(self):
        return self.network.dns_probe(self.session, self.scratch, self.scratch, self.scratch, {})

    def test_prebuilt_probe_skips_compiler_and_reports_digest(self):
        payload = b'pinned dns probe'
        self.probe.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        with patch.object(self.network, 'DNS_PROBE_DIGESTS', {digest}):
            self.assertEqual(self.load(), (payload, digest))
        self.session.run_host.assert_not_called()

    def test_changed_probe_fails_without_fallback(self):
        self.probe.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'unrecognized DNS probe'):
            self.load()
        self.session.run_host.assert_not_called()

    def test_symbolic_link_is_rejected(self):
        self.probe.symlink_to(self.scratch)
        with self.assertRaisesRegex(ValueError, 'canonical'):
            self.load()
