"""FIX-007: opt-in live VPN DNS comparison, without changing host networking."""
import ipaddress
import json
import os
import sys
import unittest
from uuid import uuid4

from support import alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_vpn_dns(self):
        session = self.compatibility
        hostname = os.environ.get('CONJET_VPN_TEST_HOST', '')
        expected = os.environ.get('CONJET_VPN_TEST_ADDRESS', '')
        self.assertTrue(hostname and expected, 'explicit VPN hostname and expected address required')
        ipaddress.ip_address(expected)
        host = session.run_host([
            sys.executable, '-c',
            'import socket,json,sys; print(json.dumps(sorted({r[4][0] for r in '
            'socket.getaddrinfo(sys.argv[1],443,type=socket.SOCK_STREAM)})))', hostname,
        ], text=True, timeout=2)
        self.assertEqual(host.returncode, 0, host.stderr)
        self.assertIn(expected, json.loads(host.stdout))
        with alpine(self, session) as image, container(self, session, 'vpn-dns-' + uuid4().hex[:10], {
            'Image': image, 'Cmd': ['sleep', '30'], 'HostConfig': {'NetworkMode': 'bridge'},
        }) as (path, _):
            self.assertEqual(session.request('POST', path + '/start')[0], 204)
            observations = {}
            self.addCleanup(lambda: session.record({'dns': observations}))
            for name in (hostname, 'registry.npmjs.org', 'conjet-fix007-negative.invalid'):
                code, stdout, stderr = exec_command(self, session, path,
                    ['busybox', 'timeout', '-s', 'KILL', '2', 'nslookup', name])
                output = stdout.decode() + stderr.decode()
                observations[name] = {'exit_code': code, 'output': output}
                if name.endswith('.invalid'):
                    self.assertNotEqual(code, 0, output)
                    self.assertIn('NXDOMAIN', output)
                else:
                    self.assertEqual(code, 0, output)
                    if name == hostname:
                        answers = {line.split()[-1] for line in output.splitlines()
                                   if line.startswith('Address:') and line.split()}
                        self.assertIn(expected, answers, output)
