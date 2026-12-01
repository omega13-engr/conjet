"""Isolated snapshot-view hardlink, upper isolation and restart qualification."""
import re


def exercise(docker, restart, report):
    names = ['layer-view-a', 'layer-view-b', 'layer-view-after-restart']
    image = 'chum-mem-api:latest'
    source, alias = '/usr/bin/perl', '/usr/bin/perl5.36.0'

    def start(name):
        docker('view-start-' + name, 'run', '--detach', '--name', name, '--user', '0',
               '--entrypoint', '/bin/sh', image, '-c', 'sleep 120')

    def hashes(name):
        output = docker('view-hash-' + name, 'exec', name, 'sha256sum', source, alias)
        values = [line.split()[0] for line in output.stdout.splitlines()]
        if len(values) != 2 or values[0] != values[1] or not re.fullmatch('[0-9a-f]{64}', values[0]):
            raise AssertionError('lower hardlink group content differs')
        return values[0]

    try:
        start(names[0])
        start(names[1])
        original = hashes(names[0])
        if hashes(names[1]) != original:
            raise AssertionError('independent containers have different original content')
        docker('view-mutate-private-upper', 'exec', names[0], '/bin/sh', '-c',
               'test "$(stat -c %i /usr/bin/perl)" = "$(stat -c %i /usr/bin/perl5.36.0)" && '
               'printf layer-upper-proof > /usr/bin/perl && '
               'test "$(cat /usr/bin/perl5.36.0)" = layer-upper-proof && '
               'printf private > /layer-view-proof')
        if hashes(names[1]) != original:
            raise AssertionError('one private upper changed another container')
        docker('view-private-path-absent', 'exec', names[1], '/bin/sh', '-c',
               'test ! -e /layer-view-proof')
        docker('view-remove-before-restart', 'rm', '--force', *names[:2])
        restart()
        start(names[2])
        if hashes(names[2]) != original:
            raise AssertionError('private write changed the durable lower content')
        docker('view-restart-path-absent', 'exec', names[2], '/bin/sh', '-c',
               'test ! -e /layer-view-proof')
        report['layer_views'] = {'hardlink_alias_write': True, 'private_upper_isolation': True,
                                 'lower_unchanged_after_restart': True, 'original_sha256': original}
    finally:
        docker('view-remove-owned-containers', 'rm', '--force', *names, checked=False)
