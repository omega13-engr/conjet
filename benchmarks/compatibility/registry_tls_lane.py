"""Scope private registry TLS and CONNECT to one disposable compatibility case."""

from base64 import b64encode
from contextlib import ExitStack, contextmanager
import hashlib
import json
from pathlib import Path
import re
import subprocess
from threading import Event
import time

from .cases import registry_auth_fixture, registry_push_fixture, registry_tls_certs, registry_tls_fixture, registry_tls_proxy
from .workloads import API


@contextmanager
def endpoints(root, image):
    with ExitStack() as services:
        context, trusted, unrelated = services.enter_context(registry_tls_certs.chains(root))
        registry = services.enter_context(registry_tls_fixture.endpoints(context, image))
        (_, proxy), connections = services.enter_context(registry_tls_proxy.registry_proxy(registry.routes))
        yield (registry, connections), trusted, unrelated, proxy


@contextmanager
def publish_endpoints(root):
    with (registry_tls_certs.chains(root) as (context, trusted, unrelated),
          registry_auth_fixture.reserve_registry() as listener,
          registry_push_fixture.push_registry(listener, tls_context=context) as registry):
        yield (registry, None), trusted, unrelated, None


@contextmanager
def auth_endpoints(root, image, *, redirect_tokens=None, basic=False, separate_issuer=False,
                   identity_refresh=False, certificates=None):
    config, layers = image
    if certificates is None:
        certificates = registry_tls_certs.chains(root)
    with ExitStack() as services:
        context, trusted, unrelated = services.enter_context(certificates)
        listener = services.enter_context(registry_auth_fixture.reserve_registry())
        token_listener = (services.enter_context(registry_auth_fixture.reserve_registry())
                          if separate_issuer else None)
        registry = services.enter_context(registry_auth_fixture.token_registry(
            listener, config, layers, tls_context=context, redirect_tokens=redirect_tokens,
            basic=basic, token_listener=token_listener, identity_refresh=identity_refresh))
        yield (registry, None), trusted, unrelated, None


@contextmanager
def index_endpoints(root, image, *, certificates=None):
    if certificates is None:
        certificates = registry_tls_certs.chains(root)
    with (certificates as (context, trusted, unrelated),
          registry_auth_fixture.reserve_registry() as listener,
          registry_push_fixture.push_registry(listener, tls_context=context) as registry):
        manifests, blobs = image
        registry.manifests.update(manifests)
        registry.blobs.update(blobs)
        yield (registry, None), trusted, unrelated, None


def verify_token_redirect(session, registry, redirect_tokens):
    begin = len(registry.measurements)
    password = registry.valid_password
    redirect_tokens.set()
    try:
        status, response = session.request('POST', API + '/auth', {
            'username': registry.username, 'password': password, 'serveraddress': registry.authority,
        })
    finally:
        redirect_tokens.clear()
    events = registry.measurements[begin:]
    encoded = b64encode(f'{registry.username}:{password}'.encode())
    if (status < 400 or 'token_redirect_offered' not in events or 'token_redirect_followed' in events
            or encoded in response or any(secret.encode() in response for secret in registry.forbidden)):
        raise RuntimeError('native registry auth failed to reject an offered token redirect safely')


@contextmanager
def activated(session, changes, disable, *, restart_after_cleanup=True):
    started = False
    try:
        session.restart_engine()
        started = True
        yield
    finally:
        try:
            disable()
            changes.close()
        finally:
            if started and restart_after_cleanup:
                session.restart_engine()


def write_private(path, contents):
    with path.open('xb') as file:
        path.chmod(0o600)
        file.write(contents)


def native_fixture(home, report, *, basic=False, separate_issuer=False, identity_refresh=False,
                   index=False):
    @contextmanager
    def provision(session, image, *, publish=False, auth=False):
        region = session.connection.root
        if home != region / 'h' or home.resolve(strict=True) != home:
            raise RuntimeError('registry trust requires the private installed profile')
        session.connection.connect()
        session.connection.close()
        if session.connection.server_version['platform'] != 'Conjet Native OCI':
            raise RuntimeError('registry trust requires the identified native endpoint')
        managed = []
        direct = publish or auth
        redirects = Event() if auth and not (basic or separate_issuer or index) else None
        if index:
            services = index_endpoints(region, image)
        elif auth:
            services = auth_endpoints(region, image, redirect_tokens=redirects, basic=basic,
                                      separate_issuer=separate_issuer, identity_refresh=identity_refresh)
        elif publish:
            services = publish_endpoints(region)
        else:
            services = endpoints(region, image)
        with services as (witness, trusted, unrelated, proxy):
            registry, _ = witness
            with ExitStack() as changes:
                authorities = ((registry.authority, registry.token_authority) if separate_issuer
                               else (registry.authority,) if direct else registry.routes)
                certificates = {authority: unrelated if not direct and authority == registry.blind else trusted
                                for authority in authorities}
                for source in sorted(set(certificates.values())):
                    path = home / f'owned-registry-{source.name}'
                    write_private(path, source.read_bytes())
                    managed.append(path)
                    changes.callback(path.unlink)
                policy = home / 'registry-trust.json'
                data = {'authorities': {authority: f'owned-registry-{source.name}'
                                        for authority, source in certificates.items()},
                        'proxy': f'127.0.0.1:{proxy}' if proxy else None}
                if separate_issuer:
                    data['token_authorities'] = {registry.authority: registry.token_authority}
                write_private(policy, json.dumps(data).encode())
                managed.append(policy)
                changes.callback(policy.unlink)
                with activated(session, changes, lambda: None,
                               restart_after_cleanup=not (basic or separate_issuer or index)):
                    if redirects is not None:
                        verify_token_redirect(session, registry, redirects)
                    yield registry if auth else (registry, trusted, unrelated) if publish else witness
        if any(path.exists() for path in managed):
            raise RuntimeError('private registry trust files survived the fixture')
        report['auth_tls_fixture' if auth else 'publish_tls_fixture' if publish else 'tls_fixture'] = {
            'authorities': len(authorities), 'profile_configuration_removed': True,
                                 'host_servers_reaped': True}
        if redirects is not None:
            report['auth_tls_fixture']['token_redirect_rejected'] = True
    return provision


def reference_fixture(root, guest, vm, ssh, ssh_config, env, wait_ready, terminate, toggle_proxy, report):
    @contextmanager
    def provision(session, image, *, publish=False, auth=False):
        if session.connection.root != root:
            raise RuntimeError('registry trust requires the disposable reference profile')
        session.connection.connect()
        session.connection.close()
        if session.connection.server_version['platform'] != 'Docker Engine - Community':
            raise RuntimeError('TLS fixture requires the pinned Docker Engine')

        installed = []
        direct = publish or auth
        services = auth_endpoints(root, image) if auth else (
            publish_endpoints(root) if publish else endpoints(root, image))
        with services as (witness, trusted, unrelated, host_proxy):
            registry, _ = witness
            authorities = (registry.authority,) if direct else registry.routes
            with ExitStack() as changes:
                for authority in authorities:
                    directory = '/etc/docker/certs.d/' + authority
                    guest('sudo', '-n', 'test', '!', '-e', directory, timeout=8)
                    guest('sudo', '-n', 'install', '-d', '-m', '0755', directory, timeout=8)
                    changes.callback(guest, 'sudo', '-n', 'rmdir', '--', directory, timeout=8)
                    certificate = directory + '/ca.crt'
                    changes.callback(guest, 'sudo', '-n', 'rm', '-f', '--', certificate, timeout=8)
                    staged = f'/tmp/cf-ref/owned-ca-{len(installed)}.pem'
                    guest('test', '!', '-e', staged, timeout=8)
                    source = unrelated if not direct and authority == registry.blind else trusted
                    vm('copy', source, f'r:{staged}', timeout=15)
                    changes.callback(guest, 'rm', '--', staged, timeout=8)
                    guest('sudo', '-n', 'install', '-m', '0644', staged, certificate, timeout=8)
                    digest = guest('sha256sum', certificate, timeout=8).split()[0]
                    if digest != hashlib.sha256(source.read_bytes()).hexdigest():
                        raise RuntimeError('reference registry certificate changed in transfer')
                    installed.append((directory, staged))

                path = root / 'owned-registry-tls-ssh.log'
                log = changes.enter_context(path.open('x'))
                changes.callback(path.unlink)
                if direct:
                    port = int(registry.authority.split(':')[1])
                    remote_port = host_port = port
                else:
                    remote_port, host_port = 0, host_proxy
                proxy = subprocess.Popen([
                    ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
                    '-o', 'ExitOnForwardFailure=yes', '-o', 'LogLevel=DEBUG1', '-N', '-R',
                    f'127.0.0.1:{remote_port}:127.0.0.1:{host_port}', 'lima-r',
                ], env=env, stdout=log, stderr=log)
                changes.callback(terminate, proxy)

                def allocation():
                    output = path.read_bytes()
                    if direct:
                        return remote_port if b'remote forward success for:' in output else None
                    parsed = re.search(rb'Allocated port ([0-9]+) for remote forward', output)
                    return int(parsed[1]) if parsed else None

                wait_ready(proxy, allocation, time.monotonic() + 15, 'owned registry TLS reverse forward')
                port = allocation()
                if port is None or not 1024 <= port <= 65535:
                    raise RuntimeError('invalid reference registry relay port')
                if not direct:
                    toggle_proxy((f'HTTPS_PROXY=http://127.0.0.1:{port}', 'NO_PROXY=127.0.0.1,localhost'))
                with activated(session, changes, lambda: toggle_proxy(())):
                    yield registry if auth else (registry, trusted, unrelated) if publish else witness

        if proxy.poll() is None or path.exists():
            raise RuntimeError('reference registry relay survived teardown')
        for directory, staged in installed:
            guest('sudo', '-n', 'test', '!', '-e', directory, timeout=8)
            guest('test', '!', '-e', staged, timeout=8)
        report['auth_tls_fixture' if auth else 'publish_tls_fixture' if publish else 'tls_fixture'] = {
            'authorities': len(authorities), 'reference_ca_files_removed': True,
                                 'reverse_relay_reaped': True, 'host_servers_reaped': True}

    return provision
