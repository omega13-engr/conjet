"""Reproducible inputs for compatibility services, never for images being tested."""

import hashlib
import io
import json
import re
import runpy
import subprocess
import tarfile
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
from urllib.parse import urlencode
from urllib.request import ProxyHandler, build_opener

from .identity import SCRATCH
from .run import remaining_case_timeout
from .workloads import API

HERE = Path(__file__).resolve().parent
IMAGES = {
    'registry': ('library/registry', 'fa647fc1e5d5df7d8d923fb6332aab8e78783f8fca1a1394efb4011f68f5a793'),
    'git': ('alpine/git', '03f286375fb0275390265d6204d5c3aacc5a07851da77746e9ada894fb656c1e'),
    'postgres': ('library/postgres', 'f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'),
    'redis': ('library/redis', '52d1ea8a654b10f06af3ecda4e9dbcd035c7868b5c49ee7975de917f81de13db'),
    'nginx': ('library/nginx', 'a8b39bd9cf0f83869a2162827a0caf6137ddf759d50a171451b335cecc87d236'),
    'node': ('library/node', '286344ef340c151df65af44a8c8cf2996c1783073d49b88fabcf90a56ea82023'),
    'java': ('library/eclipse-temurin', '506274bb45eb6054637f51bd818337a358a04d7b41223810feef596a2d8e6f24'),
}
SERVICES = {
    'DC-014': ('registry',), 'DC-032': ('postgres',), 'DC-033': ('postgres', 'redis'),
    'DC-034': ('postgres',), 'DC-035': ('registry',),
    'DC-038': ('registry',), 'DC-052': ('node', 'java'), 'DC-060': ('git',),
    'DC-064': ('registry',), 'DC-076': ('postgres', 'redis', 'nginx'),
}


def fetch_images(directory, names):
    fetch = runpy.run_path(str(HERE.parent / 'fetch-comparison-build-bases.py'))
    reader = build_opener(ProxyHandler({}), fetch['RegistryRedirect']())
    for name in sorted(names):
        repository, digest = IMAGES[name]
        ref = f'docker.io/{repository}@sha256:{digest}'
        fetch['stage_base'](reader, directory / name, {'ref': ref}, allow_index=True)
        print(f'Prepared {ref}', flush=True)


def build_probes(directory, selected):
    commands = []
    if 'DC-052' in selected:
        commands.append((HERE / 'fixtures/dns_clients', '.', 'linux', directory / 'dns-probe'))
    if 'DC-059' in selected:
        vpn = directory / 'vpn'
        vpn.mkdir(mode=0o700)
        for name, system in [('probe', 'linux'), ('conjet-vpn-fixture', 'darwin')]:
            commands.append((HERE / 'clients/dc059', './cmd/' + name, system, vpn / name))
    with TemporaryDirectory(dir=directory) as tmp:
        if 'DC-052' in selected:
            subprocess.run(['/opt/homebrew/opt/openjdk@25/bin/javac', '--release', '21', '-g:none',
                            '-d', directory, HERE / 'fixtures/dns_clients/DnsProbe.java'],
                           check=True, timeout=30, env={'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin'})
        for module, target, system, output in commands:
            subprocess.run(['/opt/homebrew/bin/go', 'build', '-mod=readonly', '-modcacherw', '-trimpath', '-buildvcs=false',
                            '-ldflags=-s -w -buildid=', '-o', output, target],
                           cwd=module, check=True, timeout=180, env={
                               'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'GOTOOLCHAIN': 'local',
                               'GOCACHE': tmp + '/cache', 'GOENV': 'off', 'GOWORK': 'off',
                               'CGO_ENABLED': '0', 'GOARCH': 'arm64', 'GOOS': system,
                           })


def prepare(destination, selected):
    parent = destination.parent.resolve(strict=True)
    if not parent.is_relative_to(SCRATCH) or destination.exists() or destination.is_symlink():
        raise ValueError('fixture output must be a new directory under ExternalSSD scratch')
    with TemporaryDirectory(dir=parent) as tmp:
        work = Path(tmp) / 'assets'
        work.mkdir(mode=0o700)
        build_probes(work, selected)
        fetch_images(work, {name for case in selected for name in SERVICES.get(case, ())})
        work.rename(destination)


def write_archive(output, layout, digest):
    """Only copy blobs reachable from the pinned service manifest to the VM."""
    seen = set()
    remaining = 1 << 30
    with tarfile.open(fileobj=output, mode='w', copybufsize=1024 * 1024) as archive:
        def add(name, data):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))

        def blob(key, size=None, *, metadata=False):
            nonlocal remaining
            if not re.fullmatch(r'sha256:[a-f0-9]{64}', key):
                raise ValueError('invalid fixture blob digest')
            name = 'blobs/sha256/' + key[7:]
            path = layout / name
            if path.resolve(strict=True) != path or not path.is_file():
                raise ValueError('invalid fixture blob path')
            length = path.stat().st_size
            if length > remaining or (size is not None and size != length) or (metadata and length > 65536):
                raise ValueError('invalid fixture blob size')
            if key in seen:
                return None
            remaining -= length
            seen.add(key)
            if metadata:
                data = path.read_bytes()
                if hashlib.sha256(data).hexdigest() != key[7:]:
                    raise ValueError('unexpected service image manifest')
                add(name, data)
                return json.loads(data), length
            # Docker load verifies the layer hashes against the pinned manifest.
            info = tarfile.TarInfo(name)
            info.size = length
            with path.open('rb') as source:
                archive.addfile(info, source)
            return None

        manifest, length = blob(digest, metadata=True)
        descriptor = {'mediaType': manifest['mediaType'], 'digest': digest, 'size': length,
                      'platform': {'os': 'linux', 'architecture': 'arm64'}}
        if 'manifests' in manifest:
            child, = [item for item in manifest['manifests']
                      if item.get('platform', {}).get('os') == 'linux'
                      and item['platform'].get('architecture') == 'arm64'
                      and item['platform'].get('variant', 'v8') == 'v8']
            manifest, _ = blob(child['digest'], child['size'], metadata=True)
        for item in (manifest['config'], *manifest['layers']):
            blob(item['digest'], item['size'])
        add('oci-layout', b'{"imageLayoutVersion":"1.0.0"}')
        add('index.json', json.dumps({'schemaVersion': 2, 'manifests': [descriptor]}).encode())


def check_response(peer, name, operation):
    peer.sock.settimeout(remaining_case_timeout(12))
    with peer.getresponse() as response:
        raw = response.read(65537)
        if response.status != 200 or not raw.strip() or len(raw) > 65536:
            raise RuntimeError(f'{name} {operation} returned invalid response (HTTP {response.status})')
        for line in raw.splitlines():
            if line.strip():
                entry = json.loads(line)
                if not isinstance(entry, dict) or 'error' in entry or 'errorDetail' in entry:
                    raise RuntimeError(f'{name} {operation} failed in Docker response stream')


def seed(connection, directory, case, report):
    # The host can import the next archive while the guest installs the
    # previous service. Each request owns its socket until we check the reply.
    pending = {}
    with ExitStack() as sockets:
        for name in SERVICES.get(case, ()):
            repository, digest = IMAGES[name]
            digest = 'sha256:' + digest
            with TemporaryFile(dir=connection.root) as output:
                write_archive(output, directory / name, digest)
                size = output.tell()
                output.seek(0)
                peer = connection.peer(timeout=remaining_case_timeout(12))
                peer.blocksize = 1024 * 1024
                try:
                    peer.request('POST', API + '/images/load?quiet=true', body=output,
                                 headers={'Content-Length': str(size), 'Content-Type': 'application/x-tar'})
                    check_response(peer, name, 'load')
                finally:
                    peer.close()
            query = urlencode({'fromImage': 'docker.io/' + repository, 'tag': digest, 'platform': 'linux/arm64'})
            peer = connection.peer(timeout=remaining_case_timeout(12))
            sockets.callback(peer.close)
            peer.request('POST', API + '/images/create?' + query)
            pending[name] = peer, digest
        for name, (peer, digest) in pending.items():
            check_response(peer, name, 'resolve')
            report.setdefault('service_images', {})[name] = digest
