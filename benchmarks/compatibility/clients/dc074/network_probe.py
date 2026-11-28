"""Run one Testcontainers for Python workload on the supplied private Docker endpoint."""
from importlib.metadata import version
import sys

from testcontainers.core.container import DockerContainer
from testcontainers.core.network import Network
from testcontainers.core.waiting_utils import wait_for_logs

image, prefix, start, check = sys.argv[1:]
if version('testcontainers') != '4.13.2':
    raise RuntimeError('expected Testcontainers for Python 4.13.2')

network = Network(docker_network_kw={'driver': 'bridge'})
network.name = prefix + '-net'
with network:
    service = (DockerContainer(image).with_name(prefix + '-server').with_network(network)
               .with_network_aliases('fixture-peer').with_command(['/bin/sh', '-ec', start]))
    peer = (DockerContainer(image).with_name(prefix + '-client').with_network(network)
            .with_command(['/bin/sleep', '45']))
    with service, peer:
        wait_for_logs(service, 'conjet-fixture-ready', timeout=8)
        outcome = peer.exec(['/bin/sh', '-ec', check])
        if (outcome.exit_code, outcome.output) != (19, b'conjet-sdk-canary\n'):
            raise RuntimeError(f'unexpected Testcontainers exec result: {outcome!r}')
print('fixture-complete')
