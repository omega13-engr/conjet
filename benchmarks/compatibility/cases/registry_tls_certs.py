"""Create mutually independent certificate authorities for the private registry test."""
from contextlib import contextmanager
from pathlib import Path
import ssl
import subprocess
from tempfile import TemporaryDirectory

CONFIGURATION = """[req]
distinguished_name = dn
x509_extensions = ca
[dn]
[ca]
basicConstraints = critical,CA:TRUE,pathlen:0
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
[leaf]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid,issuer
subjectAltName = IP:127.0.0.1,DNS:registry.conjet.test,DNS:mirror.conjet.test,DNS:untrusted.conjet.test
"""


@contextmanager
def chains(root):
    with TemporaryDirectory(dir=root, prefix='registry-tls-') as temporary:
        owned = Path(temporary)
        configuration = owned / 'openssl.cnf'
        configuration.write_text(CONFIGURATION)

        def openssl(*arguments):
            subprocess.run(['/usr/bin/openssl', *arguments], cwd=owned,
                           env={'HOME': temporary, 'PATH': '/usr/bin:/bin'},
                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, check=True,
                           timeout=10, umask=0o077)

        authorities = {}
        for title in ('local', 'unrelated'):
            key, certificate = owned / f'{title}.key', owned / f'{title}.pem'
            openssl('req', '-x509', '-newkey', 'rsa:2048',
                    '-nodes', '-sha256', '-days', '1', '-config', configuration,
                    '-subj', f'/CN=Conjet {title} temporary CA',
                    '-keyout', key, '-out', certificate)
            assert key.stat().st_mode & 0o077 == 0
            authorities[title] = key, certificate

        key, request, certificate = (owned / name for name in ('leaf.key', 'leaf.csr', 'leaf.pem'))
        openssl('req', '-new', '-newkey', 'rsa:2048',
                '-nodes', '-sha256', '-subj', '/CN=registry.conjet.test', '-keyout', key, '-out', request)
        authority_key, trusted = authorities['local']
        openssl('x509', '-req', '-in', request, '-CA', trusted, '-CAkey', authority_key,
                '-set_serial', '1', '-days', '1', '-sha256', '-extfile', configuration,
                '-extensions', 'leaf', '-out', certificate)
        assert key.stat().st_mode & 0o077 == 0
        openssl('verify', '-CAfile', trusted, certificate)
        server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server.minimum_version = ssl.TLSVersion.TLSv1_2
        server.load_cert_chain(certificate, key)
        yield server, trusted, authorities['unrelated'][1]
    assert not owned.exists()
