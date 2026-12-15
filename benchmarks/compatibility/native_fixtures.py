"""Extra fixtures owned by a single disposable compatibility case."""

from contextlib import contextmanager
from pathlib import Path

from . import lost_reply, mixed_pressure, published_ports, vpn_proxy
from .cases.registry_auth_fixture import Server, reserve_registry, token_registry
from .cases.registry_push_fixture import push_registry

REGISTRY_CASES = {'DC-036', 'DC-091', 'DC-096', 'DC-097', 'DC-107'}


def registry_factory(reservation):
    @contextmanager
    def auth_registry(config, layers, *, manifest_gate=None, push=False):
        # Duplicate the reserved socket so successive fixtures keep the same
        # daemon-authorized port even after the previous server has closed.
        with Server(reservation.server_address, None, bind_and_activate=False) as server:
            server.socket.close()
            server.socket = reservation.socket.dup()
            server.server_name, server.server_port = reservation.server_name, reservation.server_port
            fixture = push_registry(server) if push else token_registry(
                server, config, layers, manifest_gate=manifest_gate)
            with fixture as active:
                yield active

    return auth_registry


def prepare(stack, profile, root, home, env, report):
    if profile in REGISTRY_CASES:
        server = stack.enter_context(reserve_registry())
        env['CONJET_NATIVE_QUALIFICATION'] = f'compatibility-registry:{server.server_port}'
        return {'auth_registry': registry_factory(server)}
    if profile == 'DC-013':
        lost_reply.configure_native(env)
        launcher = Path(__file__).resolve().parents[1] / 'native-fresh-buildx.py'
        return {'lost_reply': lost_reply.native_probe(launcher, report)}
    if profile in ('DC-032', 'DC-033', 'DC-034'):
        (home / 'config.toml').write_text(
            '[vm]\nruntime = "native-docker"\nprofile = "docker-compatibility"\n'
            'disk_gib = 16\ncpus = 2\nmemory_mib = 4096\nbackend = "hvf-experimental"\n')
        report.update(configured_cpu_count=2, configured_memory_mib=4096)
    if profile == 'DC-034':
        mixed_pressure.configure_native(env)
        return {'mixed_pressure': mixed_pressure.native_fixture()}
    if profile == 'DC-055':
        (home / 'config.toml').write_text(
            '[vm]\nruntime = "native-docker"\nprofile = "docker-compatibility"\n'
            'disk_gib = 16\ncpus = 2\nmemory_mib = 2048\nbackend = "hvf-experimental"\n'
            '[network]\nbind_policy = "docker-strict"\n')
        return {'port_fixture': lambda: published_ports.native_ports(root, env, report)}
    if profile == 'DC-059':
        return {'vpn_proxy': vpn_proxy.native_fixture(report)}
    return {}
