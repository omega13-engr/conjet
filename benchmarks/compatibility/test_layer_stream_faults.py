import gzip
import hashlib
import unittest

from compatibility.layer_stream_faults import fixture, proof


class StreamFaultFixtureTests(unittest.TestCase):
    def test_handshake_matches_released_wire_vector(self):
        self.assertEqual(proof(bytes([7]) * 32, b'G', bytes([6]) * 16,
                               bytes([5]) * 32, bytes([4]) * 32, bytes([3]) * 16),
                         '572a70b53ebdef8d37ffed7ce6cc5a4c8f7a7637d015a0179de7453b8363f3f9')

    def test_compressed_digest_fault_preserves_decoded_diffid(self):
        image = fixture('proof', 'compressed_digest')
        original = image['payload']
        changed = original[:4] + b'\x01' + original[5:]
        self.assertEqual(gzip.decompress(changed), gzip.decompress(original))
        self.assertEqual('sha256:' + hashlib.sha256(gzip.decompress(changed)).hexdigest(), image['diff'])
        self.assertNotEqual('sha256:' + hashlib.sha256(changed).hexdigest(), image['blob'])

    def test_invalid_trailer_has_matching_authenticated_digests(self):
        image = fixture('trailer-proof', 'trailer')
        self.assertEqual(image['payload'][-1:], b'!')
        self.assertEqual(image['diff'], image['blob'])
        self.assertEqual(image['blob'], 'sha256:' + hashlib.sha256(image['payload']).hexdigest())
