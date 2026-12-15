"""Destructive CLI checks restricted to a disposable native Docker endpoint."""

from .workloads import ALPINE

CASES = ('rmi', 'prune-container', 'prune-network', 'prune-volume', 'prune-image',
         'prune-system', 'prune-builder', 'prune-buildx')


def exercise(profile, command, context, endpoint):
    def docker(*args):
        return command('docker', '--host', 'unix://' + str(endpoint), *args).stdout.strip()

    def entries(*args):
        return set(docker(*args).splitlines())

    def require(ok, message):
        if not ok:
            raise AssertionError(message)

    def images():
        return entries('image', 'ls', '--format={{.Repository}}:{{.Tag}}')

    def containers():
        return entries('ps', '--all', '--format={{.Names}}')

    def networks():
        return entries('network', 'ls', '--format={{.Name}}')

    def volumes():
        return entries('volume', 'ls', '--quiet')

    if profile == 'rmi':
        docker('tag', ALPINE, 'keep:local')
        docker('tag', ALPINE, 'drop:local')
        require({'drop:local', 'keep:local'} <= images(), 'missing test tags')
        docker('rmi', '--no-prune', 'drop:local')
        remaining = images()
        require('drop:local' not in remaining and 'keep:local' in remaining, 'rmi removed wrong tags')
        docker('image', 'rm', '--force', 'keep:local')
        require('keep:local' not in images(), 'force removal retained the tag')
        return

    if profile in ('prune-builder', 'prune-buildx'):
        (context / 'marker').write_text('cache proof')
        (context / 'Dockerfile').write_text('FROM scratch\nCOPY marker /marker\n')
        docker('buildx', 'build', '--builder=default', '--output=type=local,dest=out', '.')
        require((context / 'out/marker').read_text() == 'cache proof', 'build output missing')

        def usage():
            return entries('buildx', 'du', '--builder=default', '--format={{.ID}}')

        before = usage()
        require(bool(before), 'expected a populated build cache')
        verb = profile.split('-')[1]
        docker(verb, 'prune', '--all', '--force')
        require(before.isdisjoint(usage()), 'prune retained unused build cache records')
        docker(verb, 'prune', '--all', '--force')
        return

    system = profile == 'prune-system'
    label = 'conjet.cleanup=drop'
    selected = ('--filter', 'label=' + label)
    docker('network', 'create', '--label', label, 'used-net')
    docker('volume', 'create', '--label', label, 'used-data')
    docker('run', '-d', '--name=live', '--label', label, '--network=used-net', '--pull=never',
           '-v', 'used-data:/data', ALPINE, 'sleep', '60')
    docker('exec', 'live', 'sh', '-ec', 'echo retained >/data/marker')
    unused = None
    if system or profile == 'prune-container':
        docker('run', '--name=unused', '--label', label, '--pull=never', ALPINE,
               'sh', '-ec', 'dd if=/dev/zero of=/prune-proof bs=1024 count=16')
        require('unused' in containers(), 'missing stopped container')
    if system or profile == 'prune-network':
        docker('network', 'create', '--label', label, 'unused-net')
        require('unused-net' in networks(), 'missing unused network')
    if system or profile == 'prune-volume':
        unused = docker('volume', 'create', '--label', label)
        require(unused and unused in volumes(), 'missing anonymous volume')
    if system or profile == 'prune-image':
        docker('commit', '--change', 'LABEL ' + label, 'live', 'unused:local')
        require('unused:local' in images(), 'missing committed image')
    if system:
        docker('volume', 'create', 'named-spare')
        args = ['system', 'prune', '--all', '--volumes', '--force']
    else:
        kind = profile.split('-')[1]
        args = [kind, 'prune', '--force']
        if kind in ('image', 'volume'):
            args.append('--all')
        docker(*args, '--filter=label=conjet.cleanup=other')
        args.extend(selected)
        surviving = {'container': (containers, 'unused'), 'image': (images, 'unused:local'),
                     'volume': (volumes, unused),
                     'network': (networks, 'unused-net')}
        query, name = surviving[kind]
        require(name in query(), 'unmatched filter deleted a resource')
    result = docker(*args)
    if profile == 'prune-container':
        require('Total reclaimed space:' in result and 'Total reclaimed space: 0B' not in result,
                'missing writable layer accounting: ' + result)
    if system:
        require('named-spare' in volumes(), 'system prune deleted an unused named volume')
    if system or profile == 'prune-container':
        require('unused' not in containers(), 'stopped container survived')
    if system or profile == 'prune-network':
        require('unused-net' not in networks(), 'unused network survived')
    if system or profile == 'prune-volume':
        require(unused not in volumes(), 'unused volume survived')
    if system or profile == 'prune-image':
        require('unused:local' not in images(), 'unused image survived')
    docker(*args)
    require('used-data' in volumes() and 'used-net' in networks(), 'in-use resource removed')
    require(docker('exec', 'live', 'cat', '/data/marker') == 'retained', 'live volume data lost')
