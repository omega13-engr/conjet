"""Isolated snapshot-view hardlink, upper isolation and restart qualification."""
import re


def exercise(docker, restart, report, semantic_images=None):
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

    if semantic_images:
        exercise_semantics(docker, semantic_images, report)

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
        if semantic_images:
            exercise_semantics(docker, None, report)
            report["layer_semantics"]["verified_after_restart"] = True
        start(names[2])
        if hashes(names[2]) != original:
            raise AssertionError('private write changed the durable lower content')
        docker('view-restart-path-absent', 'exec', names[2], '/bin/sh', '-c',
               'test ! -e /layer-view-proof')
        report['layer_views'] = {'hardlink_alias_write': True, 'private_upper_isolation': True,
                                 'lower_unchanged_after_restart': True, 'original_sha256': original}
    finally:
        docker('view-remove-owned-containers', 'rm', '--force', *names, checked=False)


def exercise_semantics(docker, archive, report):
    if archive is not None:
        docker('semantic-load', 'load', '--input', str(archive))
    names = ['semantic-parent', 'semantic-child-a', 'semantic-child-b']
    try:
        for name in names:
            image = 'layer-semantic-parent' if name == names[0] else 'layer-semantic-child'
            docker('semantic-start-' + name, 'run', '--detach', '--name', name, '--user', '0',
                   '--entrypoint', '/bin/sh', image, '-c', 'sleep 120')
        parent = ('test "$(cat /proof/base)" = original && '
                  'test "$(cat /proof/removed)" = gone && '
                  'test "$(cat /proof/opaque/old)" = old && '
                  'test "$(cat /proof/replace/old)" = old && '
                  'test "$(cat /proof/recreated/old)" = old && '
                  'test "$(cat /proof/file-to-dir)" = old')
        child = ('test ! -e /proof/removed && test ! -e /proof/opaque/old && '
                 'test "$(cat /proof/opaque/new)" = new && '
                 'test "$(cat /proof/replace)" = replacement && '
                 'test ! -e /proof/recreated/old && test "$(cat /proof/recreated/new)" = new && '
                 'test "$(cat /proof/file-to-dir/new)" = new && '
                 'test "$(stat -c %i /proof/base)" = "$(stat -c %i /proof/new-alias)" && '
                 'test "$(stat -c %i /proof/base)" = "$(stat -c %i /proof/alias)" && '
                 'test "$(cat /proof/base)" = original')
        docker('semantic-parent-before', 'exec', names[0], '/bin/sh', '-c', parent)
        for name in names[1:]:
            docker('semantic-reference-' + name, 'exec', name, '/bin/sh', '-c', child)
        docker('semantic-private-write', 'exec', names[1], '/bin/sh', '-c',
               'printf private > /proof/new-alias && '
               'test "$(cat /proof/base)" = private && test "$(cat /proof/alias)" = private')
        docker('semantic-parent-after', 'exec', names[0], '/bin/sh', '-c', parent)
        docker('semantic-other-upper-after', 'exec', names[2], '/bin/sh', '-c', child)
        report['layer_semantics'] = {'whiteout': True, 'opaque': True, 'type_replacement': True,
                                     'recreated_directory': True, 'inherited_hardlinks': True,
                                     'parent_unchanged': True, 'private_upper_isolation': True}
    finally:
        docker('semantic-remove', 'rm', '--force', *names, checked=False)
