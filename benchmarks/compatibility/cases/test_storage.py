"""Storage conformance fixtures and pending contracts."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import hashlib
import io
import json
import os
from pathlib import Path
import select
import tarfile
from tempfile import TemporaryDirectory
import time
import unittest
from urllib.parse import urlencode
import uuid

import image_archives
from guest_probe import compile_probe
from support import API, alpine, container, demultiplex, exec_command
from test_compose import compose_command


class CompatibilityTests(unittest.TestCase):
    def test_volume_in_use(self):
        'DC-043: Force removal of a volume referenced by running or stopped container is refused and checksum survives.'
        session = self.compatibility
        name = 'conjet-volume-use-' + uuid.uuid4().hex
        volume = API + '/volumes/' + name
        data = b'owned-volume-checksum\n'
        checksum = hashlib.sha256(data).hexdigest().encode()

        def assert_retained(path):
            rejected, raw = session.request('DELETE', volume + '?force=true')
            self.assertEqual(rejected, 409, raw)
            self.assertIsInstance(json.loads(raw)['message'], str)
            status, raw = session.request('GET', volume)
            self.assertEqual(status, 200, raw)
            self.assertEqual(json.loads(raw)['Name'], name)
            if path is not None:
                outcome = exec_command(self, session, path, ['/usr/bin/sha256sum', '/data/value'])
                self.assertEqual(outcome, (0, checksum + b'  /data/value\n', b''))

        with alpine(self, session) as image:
            try:
                status, body = session.request('POST', API + '/volumes/create', {'Name': name})
                self.assertEqual(status, 201, body)
                config = {'Image': image, 'Cmd': ['/bin/sleep', '120'], 'HostConfig': {
                    'NetworkMode': 'none',
                    'Mounts': [{'Type': 'volume', 'Source': name, 'Target': '/data'}],
                }}
                with container(self, session, name, config) as (path, identifier):
                    start_status, body = session.request('POST', path + '/start')
                    self.assertEqual(start_status, 204, body)
                    outcome = exec_command(self, session, path, ['/bin/sh', '-c',
                                           "printf '%s\\n' 'owned-volume-checksum' >/data/value"])
                    self.assertEqual(outcome, (0, b'', b''))
                    assert_retained(path)
                    self.assertEqual(session.request('POST', path + '/stop?t=1')[0], 204)
                    status, body = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, body)
                    stopped = json.loads(body)
                    self.assertIs(stopped['State']['Running'], False)
                    self.assertEqual(stopped['Id'], identifier)
                    assert_retained(None)
                    start_status, body = session.request('POST', path + '/start')
                    self.assertEqual(start_status, 204, body)
                    assert_retained(path)
                    self.assertEqual(session.request('POST', path + '/start')[0], 304)
                self.assertEqual(session.request('DELETE', volume)[0], 204)
                self.assertEqual(session.request('GET', volume)[0], 404)
            finally:
                status, body = session.request('DELETE', volume)
                self.assertIn(status, (204, 404), body)

        session.record({'running_delete': 409, 'stopped_delete': 409,
                        'retained_checksum': checksum.decode(), 'removed_after_container': True})

    def test_volume_copyup(self):
        'DC-044: Named and anonymous volume population, nocopy, UID and mode match reference behavior.'
        session = self.compatibility
        prefix = 'conjet-volume-seed-' + uuid.uuid4().hex[:10]
        mount_dir = '/conjet-volume-seed'
        image_tag = prefix + ':local'
        canary = b'neutral-volume-copyup'
        digest = hashlib.sha256(canary).hexdigest().encode()
        created = set()

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        def verify(path):
            geometry = exec_command(self, session, path, [
                '/bin/busybox', 'stat', '-c', '%u:%g:%a', mount_dir, mount_dir + '/seed',
            ])
            self.assertEqual(geometry, (0, b'1201:1301:751\n1202:1302:640\n', b''))
            result = exec_command(self, session, path, ['/usr/bin/sha256sum', mount_dir + '/seed'])
            self.assertEqual(result, (0, digest + ('  ' + mount_dir + '/seed\n').encode(), b''))

        def spec(source=None, nocopy=False):
            mount = {'Type': 'volume', 'Target': mount_dir}
            if source is not None:
                mount['Source'] = source
            if nocopy:
                mount['VolumeOptions'] = {'NoCopy': True}
            return {'Image': image_tag, 'Cmd': ['/bin/sleep', '120'],
                    'HostConfig': {'NetworkMode': 'none', 'Mounts': [mount]}}

        with alpine(self, session) as image:
            (_, config_bytes, layers), = image_archives.records(
                self, image_archives.saved(self, session, image),
            )
            added = io.BytesIO()
            with tarfile.open(fileobj=added, mode='w', format=tarfile.USTAR_FORMAT) as archive:
                root = tarfile.TarInfo(mount_dir[1:])
                root.type, root.mode, root.uid, root.gid = tarfile.DIRTYPE, 0o751, 1201, 1301
                archive.addfile(root)
                seed = tarfile.TarInfo(mount_dir[1:] + '/seed')
                seed.size, seed.mode, seed.uid, seed.gid = len(canary), 0o640, 1202, 1302
                archive.addfile(seed, io.BytesIO(canary))
            layer = added.getvalue()
            config = json.loads(config_bytes)
            config['rootfs']['diff_ids'].append('sha256:' + hashlib.sha256(layer).hexdigest())
            config['history'].append({'created_by': 'neutral fixture data'})
            payload = image_archives.build_archive(
                {image_tag: json.dumps(config, sort_keys=True, separators=(',', ':')).encode()},
                [*layers, layer],
            )
            try:
                image_archives.load(self, session, payload)
                named = prefix + '-named'
                empty = prefix + '-nocopy'
                for volume in (named, empty):
                    status, raw = session.request('POST', API + '/volumes/create', {'Name': volume})
                    self.assertEqual(status, 201, raw)
                    created.add(volume)
                with container(self, session, prefix + '-named-use', spec(named)) as (path, _):
                    start(path)
                    verify(path)
                    result = exec_command(self, session, path, ['/bin/sh', '-c',
                        'printf persistent > "$1/modified"', 'fixture', mount_dir])
                    self.assertEqual(result, (0, b'', b''))
                with container(self, session, prefix + '-prepopulated', spec(named)) as (path, _):
                    start(path)
                    verify(path)
                    result = exec_command(self, session, path, ['/bin/cat', mount_dir + '/modified'])
                    self.assertEqual(result, (0, b'persistent', b''))
                with container(self, session, prefix + '-anonymous', spec()) as (path, _):
                    status, raw = session.request('GET', path + '/json')
                    self.assertEqual(status, 200, raw)
                    mount, = json.loads(raw)['Mounts']
                    name = mount['Name']
                    self.assertTrue(name)
                    self.assertNotIn(name, created)
                    created.add(name)
                    start(path)
                    verify(path)
                with container(self, session, prefix + '-no-copy', spec(empty, nocopy=True)) as (path, _):
                    start(path)
                    result = exec_command(self, session, path, [
                        '/bin/sh', '-c', 'test ! -e "$1/seed" && stat -c "%u:%g:%a" "$1"',
                        'fixture', mount_dir,
                    ])
                    self.assertEqual(result, (0, b'0:0:755\n', b''))
            finally:
                for volume in sorted(created):
                    status, raw = session.request('DELETE', API + '/volumes/' + volume)
                    self.assertIn(status, (204, 404), raw)
                image_archives.clean(self, session, image_tag)
        session.record({'named_copyup': True, 'anonymous_copyup': True, 'no_copy_empty': True,
                        'preexisting_volume_preserved': True, 'root_owner_mode': '1201:1301:751',
                        'file_owner_mode': '1202:1302:640', 'preloaded_file_sha256': digest.decode()})

    def test_archive_ownership(self):
        'DC-045: Copy in and out preserve expected UID, GID, mode, links and directory-content semantics.'
        session = self.compatibility
        name = 'conjet-copy-tree-' + uuid.uuid4().hex[:12]
        root = '/tmp/conjet-archive-fixture'
        marker = b'owned archive metadata\n'
        checksum = hashlib.sha256(marker).hexdigest()
        export = io.BytesIO()
        with tarfile.open(fileobj=export, mode='w', format=tarfile.USTAR_FORMAT) as archive:
            def add(name, kind, uid, gid, mode, payload=None, link=''):
                info = tarfile.TarInfo(name)
                info.type, info.uid, info.gid, info.mode = kind, uid, gid, mode
                info.linkname = link
                if payload is not None:
                    info.size = len(payload)
                archive.addfile(info, None if payload is None else io.BytesIO(payload))

            add('nested', tarfile.DIRTYPE, 1201, 1301, 0o751)
            add('nested/data', tarfile.REGTYPE, 1202, 1302, 0o640, marker)
            add('nested/hard', tarfile.LNKTYPE, 1202, 1302, 0o640, link='nested/data')
            add('nested/relative', tarfile.SYMTYPE, 1203, 1303, 0o777, link='data')

        def archive_at(path, cleaned):
            return path + '/archive?' + urlencode({'path': cleaned})

        def inspect_archive(path, content_only):
            target = root + '/nested' + ('/.' if content_only else '')
            status, raw = image_archives.transfer(self, session, 'GET', archive_at(path, target))
            self.assertEqual(status, 200, raw[:1024])
            with tarfile.open(fileobj=io.BytesIO(raw), mode='r:*') as result:
                members = {}
                for member in result:
                    self.assertFalse(member.name.startswith('/'))
                    token = member.name.removeprefix('./')
                    self.assertNotIn(token, members)
                    members[token] = member
                prefix = '' if content_only else 'nested/'
                self.assertEqual(members.keys(), {prefix + leaf for leaf in ('data', 'hard', 'relative')}
                                 | ({'.'} if content_only else {'nested'}))
                directory = members['.' if content_only else 'nested']
                self.assertTrue(directory.isdir())
                self.assertEqual((directory.uid, directory.gid, directory.mode), (1201, 1301, 0o751))
                regular, hard = [members[prefix + leaf] for leaf in ('data', 'hard')]
                data, alias = (regular, hard) if regular.isfile() else (hard, regular)
                self.assertTrue(data.isfile())
                self.assertTrue(alias.islnk())
                self.assertEqual(alias.linkname.removeprefix('./'), data.name.removeprefix('./'))
                self.assertEqual((data.uid, data.gid, data.mode), (1202, 1302, 0o640))
                self.assertEqual(result.extractfile(data).read(), marker)
                link = members[prefix + 'relative']
                self.assertTrue(link.issym())
                self.assertEqual((link.linkname, link.uid, link.gid), ('data', 1203, 1303))

        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sleep', '120'],
                'HostConfig': {'NetworkMode': 'none'},
        }) as (path, _):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            self.assertEqual(exec_command(self, session, path,
                                          ['/bin/mkdir', '-p', root]), (0, b'', b''))
            status, raw = image_archives.transfer(self, session, 'PUT',
                archive_at(path, root), export.getvalue())
            self.assertEqual(status, 200, raw[:1024])

            result = exec_command(self, session, path, [
                '/bin/sh', '-c',
                'test "$(stat -c %i "$1/data")" = "$(stat -c %i "$1/hard")" && '
                'test "$(readlink "$1/relative")" = data && '
                'stat -c "%u:%g:%a" "$1" "$1/data" "$1/relative" && '
                'sha256sum "$1/hard"', 'fixture', root + '/nested',
            ])
            self.assertEqual(result, (0, (
                '1201:1301:751\n1202:1302:640\n1203:1303:777\n' +
                checksum + '  ' + root + '/nested/hard\n').encode(), b''))
            inspect_archive(path, content_only=False)
            inspect_archive(path, content_only=True)
        session.record({'directory_owner_mode': '1201:1301:751', 'file_owner_mode': '1202:1302:640',
                        'hard_link_verified': True, 'relative_link_verified': True,
                        'contents_only_export': True, 'archive_file_sha256': checksum})

    def test_host_file_events(self):
        'DC-046: Host file events lead Compose Watch to reload the existing application process.'
        session = self.compatibility
        prefix = 'conjet-file-events-' + uuid.uuid4().hex[:12]
        path = API + '/containers/' + prefix + '-app-1'
        service = r'''
set -eu
mkdir -m 755 /tmp/watched
reload() {
    printf reload
    for file in /tmp/watched/*; do
        test -f "$$file" || continue
        checksum=$$(/usr/bin/sha256sum "$$file")
        printf ' %s=%s' "$${file##*/}" "$${checksum%% *}"
    done
    printf '\n'
}
trap reload USR1
echo ready
while :; do /bin/sleep 0.1; done
'''
        with TemporaryDirectory(dir=session.connection.root) as temporary, alpine(self, session) as image:
            root = Path(temporary)
            watched = root / 'watched'
            watched.mkdir()
            spec = root / 'compose.json'
            spec.write_text(json.dumps({'services': {'app': {
                'image': image, 'pull_policy': 'never', 'network_mode': 'none', 'user': '1234:2345',
                'command': ['/bin/sh', '-ec', service],
                'develop': {'watch': [{'path': './watched', 'target': '/tmp/watched',
                    'action': 'sync+exec', 'ignore': ['.atomic-*'],
                    'exec': {'command': ['/bin/sh', '-ec', 'kill -USR1 1']}}]},
            }}}))
            call = compose_command(self, session.connection, root, prefix, ['-f', spec])
            spawn = compose_command(self, session.connection, root, prefix, ['-f', spec], foreground=True)

            def output():
                status, raw = session.request('GET', path + '/logs?stdout=true&stderr=true')
                self.assertEqual(status, 200, raw)
                stdout, stderr = demultiplex(self, raw)
                self.assertEqual(stderr, b'')
                return stdout.splitlines()

            def inspect():
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                model = json.loads(raw)
                self.assertIs(model['State']['Running'], True)
                return model['Id'], model['State']['StartedAt']

            transcript = root / 'watch.log'
            source = watched / 'source.txt'
            replacement = watched / '.atomic-save'
            renamed = watched / 'renamed.txt'
            first, second = b'created\n', b'replacement\n'

            def atomic_save():
                replacement.write_bytes(second)
                replacement.replace(source)

            def encoded(name, data):
                return f'reload {name}={hashlib.sha256(data).hexdigest()}'.encode()

            expected = (
                ('create', lambda: source.write_bytes(first), encoded(source.name, first)),
                ('atomic_save', atomic_save, encoded(source.name, second)),
                ('rename', lambda: source.rename(renamed), encoded(renamed.name, second)),
                ('delete', renamed.unlink, b'reload'),
            )
            results = {}
            try:
                up = call('up', '--detach')
                self.assertEqual(up.returncode, 0, up.stdout + up.stderr)
                started = inspect()
                limit = time.monotonic() + 8
                while b'ready' not in output():
                    self.assertLess(time.monotonic(), limit)
                    time.sleep(0.1)

                with spawn(transcript, 'watch', '--no-up', 'app') as watcher, closing(select.kqueue()) as queue:
                    fd = os.open(watched, os.O_EVTONLY | os.O_CLOEXEC)
                    try:
                        queue.control([select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                            flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR, fflags=select.KQ_NOTE_WRITE)], 0)
                        deadline = time.monotonic() + 10
                        while 'Watch enabled' not in transcript.read_text():
                            self.assertIsNone(watcher.poll(), transcript.read_text())
                            self.assertLess(time.monotonic(), deadline, transcript.read_text())
                            time.sleep(0.1)
                        for name, mutate, contents in expected:
                            self.assertFalse(queue.control(None, 1, 0), 'unexpected directory write')
                            previous = len(output())
                            mutate()
                            events = queue.control(None, 1, 3)
                            self.assertTrue(events and events[0].fflags & select.KQ_NOTE_WRITE, name)
                            deadline = time.monotonic() + 14
                            while contents not in (next_lines := output())[previous:]:
                                self.assertIsNone(watcher.poll(), transcript.read_text())
                                self.assertLess(time.monotonic(), deadline, (next_lines, transcript.read_text()))
                                time.sleep(0.12)
                            self.assertEqual(inspect(), started)
                            results[name] = contents.decode()
                    finally:
                        os.close(fd)
                    self.assertNotIn('Error handling changed files', transcript.read_text())
            finally:
                down = call('down', '--timeout', '0')
                self.assertEqual(down.returncode, 0, down.stdout + down.stderr)
                self.assertEqual(session.request('GET', path + '/json')[0], 404)
        session.record({'host_event_to_reload': results, 'same_application_process': True})

    def test_host_permissions(self):
        'DC-047: Concurrent unprivileged workloads create and rename owned host files with exact POSIX modes.'
        session = self.compatibility
        prefix = 'conjet-permissions-' + uuid.uuid4().hex[:12]

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        with TemporaryDirectory(prefix='workspace-', dir=session.bind_fixture_root()) as temporary:
            root = Path(temporary)
            guard = root / 'guard'
            guard.write_bytes(b'root-only-guard\n')
            guard.chmod(0o400)
            root.chmod(0o777)
            with alpine(self, session) as image, session.stage_bind_fixtures([guard]):
                base = {
                    'Image': image, 'HostConfig': {'NetworkMode': 'none', 'Mounts': [
                        {'Type': 'bind', 'Source': str(root), 'Target': '/owned'}]},
                }
                names = ['owned-' + str(worker) + '-' + str(index)
                         for worker in (1, 2) for index in range(16)]

                def payload(worker):
                    return (
                        'set -eu; umask 027; cd /owned; test ! -r guard; '
                        f'printf ready >owned-{worker}-ready; '
                        f'n=0; until test -e owned-{3-worker}-ready; do '
                        'test "$n" -lt 120; n=$((n+1)); sleep 0.05; done; '
                        f'test ! -w owned-{3-worker}-ready; '
                        f'n=0; while [ "$n" -lt 16 ]; do f=owned-{worker}-$n; '
                        f'printf "{worker}:%s\\n" "$n" >"$f.tmp"; /bin/mv "$f.tmp" "$f"; '
                        f'test "$(/bin/busybox stat -c %u:%g:%a "$f")" = 123{worker}:234{worker}:640; '
                        'n=$((n+1)); done; echo complete'
                    )

                def verify_exit(path):
                    peer = type(session)(session.connection.peer(timeout=15))
                    status, raw = peer.request('POST', path + '/wait?condition=not-running')
                    self.assertEqual(status, 200, raw)
                    log_status, log = peer.request('GET', path + '/logs?stdout=true&stderr=true')
                    self.assertEqual(log_status, 200, log)
                    self.assertEqual((json.loads(raw)['StatusCode'], *demultiplex(self, log)),
                                     (0, b'complete\n', b''))

                try:
                    with ExitStack() as started:
                        paths = [started.enter_context(container(self, session, prefix + '-' + str(worker),
                                 {**base, 'User': f'123{worker}:234{worker}',
                                  'Cmd': ['/bin/sh', '-ec', payload(worker)]}))[0]
                                 for worker in (1, 2)]
                        # Give each simultaneous start an independent verified socket.
                        def run(path):
                            peer = type(session)(session.connection.peer(timeout=12))
                            status, raw = peer.request('POST', path + '/start')
                            self.assertEqual(status, 204, raw)
                            verify_exit(path)

                        with ThreadPoolExecutor(max_workers=2) as workers:
                            running = [workers.submit(run, path) for path in paths]
                            for result in running:
                                result.result(timeout=22)
                    with container(self, session, prefix + '-inspect',
                                   {**base, 'Cmd': ['/bin/sleep', '20']}) as (reader, _):
                        start(reader)
                        expected = ''.join(f'{worker}:{index}\n' for worker in (1, 2) for index in range(16)).encode()
                        actual = bytearray()
                        for start_index in range(0, len(names), 8):
                            args = ['/bin/cat', *('/owned/' + name for name in names[start_index:start_index + 8])]
                            code, output, errors = exec_command(self, session, reader, args)
                            self.assertEqual((code, errors), (0, b''))
                            actual.extend(output)
                        self.assertEqual(actual, expected)
                        self.assertEqual(exec_command(self, session, reader, ['/bin/cat', '/owned/guard']),
                                         (0, b'root-only-guard\n', b''))
                        native = session.connection.server_version['platform'] == 'Conjet Native OCI'
                        if native:
                            for name, row in zip(names, expected.splitlines(keepends=True), strict=True):
                                file = root / name
                                self.assertEqual(file.read_bytes(), row)
                                self.assertEqual(file.stat().st_mode & 0o777, 0o640)
                finally:
                    with container(self, session, prefix + '-cleanup',
                                   {**base, 'Cmd': ['/bin/sleep', '20']}) as (cleaner, _):
                        start(cleaner)
                        paths = ['/owned/' + name + suffix for name in names for suffix in ('', '.tmp')]
                        paths.extend(('/owned/owned-1-ready', '/owned/owned-2-ready'))
                        # Keep each exec body below the managed RPC argument count.
                        for index in range(0, len(paths), 12):
                            self.assertEqual(exec_command(self, session, cleaner,
                                             ['/bin/rm', '-f', *paths[index:index + 12]]), (0, b'', b''))
        session.record({'non_root_workers': 2, 'create_rename_mode': '0640',
                        'exact_files': 32, 'private_file_unreadable': True,
                        'content_sha256': hashlib.sha256(expected).hexdigest()})

    def test_filesystem_metadata(self):
        'DC-048: Exercise xattrs, hardlinks, sparse files, locking and fsync on supported mount types.'
        session = self.compatibility
        prefix = 'conjet-fs-metadata-' + uuid.uuid4().hex[:10]
        volume = API + '/volumes/' + prefix
        checksum = 'd232e11aa1d3fd4973d917cec0e9f794c114015f858583945bcb338a0742b2ee'
        probe = compile_probe(self, session.connection, 'dc048-filesystem.S', checksum)
        expected_hash = hashlib.sha256(b'\0' * 1048576 + b'ok').hexdigest().encode()

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        def verify(path, root):
            code, stdout, stderr = exec_command(self, session, path, [
                '/bin/sh', '-c', 'stat -c "%i %s %b %h" "$1/metadata-sparse" "$1/metadata-link" '
                '&& sha256sum "$1/metadata-link"', 'fixture', root,
            ])
            self.assertEqual((code, stderr), (0, b''))
            first, second, digest = stdout.splitlines()
            self.assertEqual(first, second)
            _, size, blocks, links = map(int, first.split())
            self.assertEqual(size, 1048578)
            self.assertEqual(links, 2)
            self.assertGreater(blocks, 0)
            self.assertLess(blocks * 512, size)
            self.assertEqual(digest.split()[0], expected_hash)

        with alpine(self, session) as image:
            try:
                status, raw = session.request('POST', API + '/volumes/create', {'Name': prefix})
                self.assertEqual(status, 201, raw)
                with container(self, session, prefix, {
                        'Image': image, 'Cmd': ['/bin/sleep', '120'],
                        'HostConfig': {
                            'NetworkMode': 'none',
                            'Mounts': [{'Type': 'volume', 'Source': prefix, 'Target': '/data'}],
                            'Tmpfs': {'/conjet-meta-tmp': 'size=4194304,mode=0755'},
                        },
                }) as (path, _):
                    start(path)
                    install = exec_command(self, session, path, [
                        '/bin/sh', '-c', 'printf %s "$1" | base64 -d >/tmp/metadata-probe '
                        '&& chmod 0755 /tmp/metadata-probe', 'fixture', probe,
                    ])
                    self.assertEqual(install, (0, b'', b''))
                    code, release, error = exec_command(self, session, path, ['/bin/uname', '-r'])
                    self.assertEqual((code, error), (0, b''))
                    major, minor, _ = release.decode().split('.', 2)
                    tmpfs_has_user_xattrs = (int(major), int(minor)) >= (6, 6)
                    for root in ('/tmp', '/data', '/conjet-meta-tmp'):
                        with self.subTest(mount=root):
                            # Linux 6.6 added tmpfs user xattrs. The probe
                            # verifies EOPNOTSUPP on set and get on older tmpfs,
                            # then still runs the link, lock and fsync checks.
                            expected = 20 if root == '/conjet-meta-tmp' and not tmpfs_has_user_xattrs else 0
                            self.assertEqual(
                                exec_command(self, session, path, ['/tmp/metadata-probe', root]),
                                (expected, b'', b''),
                            )
                            verify(path, root)
                    status, raw = session.request('POST', path + '/stop?t=1')
                    self.assertEqual(status, 204, raw)
                    start(path)
                    verify(path, '/data')
            finally:
                status, raw = session.request('DELETE', volume)
                self.assertIn(status, (204, 404), raw)
        session.record({'mounts': ['private-overlay', 'named-volume', 'tmpfs'],
                        'xattr_visible_via_hardlink': True, 'tmpfs_xattr_checked_for_kernel': True,
                        'independent_lock_contention': True,
                        'file_and_directory_fsync': True, 'named_volume_checksum_after_restart':
                        expected_hash.decode(), 'neutral_probe_sha256': checksum})

    def test_mount_paths(self):
        'DC-049: Bind ExternalSSD paths with spaces and Unicode; distinguish host and guest volume case behavior.'
        session = self.compatibility
        label = 'conjet-bind-case-' + uuid.uuid4().hex[:12]
        name = 'Résumé Alpha.txt'
        alternate = 'résumé ALPHA.txt'
        content = b'owned Unicode bind content\n'
        checksum = hashlib.sha256(content).hexdigest().encode()
        volume = API + '/volumes/' + label

        def checked(method, path, status, body=None):
            code, raw = session.request(method, path, body)
            self.assertEqual(code, status, raw)
            return raw

        with TemporaryDirectory(prefix='Bureau Étude ', dir=session.bind_fixture_root()) as temporary:
            parent = Path(temporary)
            source = parent / name
            source.write_bytes(content)
            source.chmod(0o644)
            # Determine case folding on this exact ExternalSSD directory.
            host_folds_case = (parent / alternate).exists()
            if host_folds_case:
                self.assertTrue(source.samefile(parent / alternate))
            with alpine(self, session) as image, session.stage_bind_fixtures([source]):
                try:
                    checked('POST', API + '/volumes/create', 201, {'Name': label})
                    owned_mount = {'Type': 'bind', 'Source': str(parent),
                                   'Target': '/owned', 'ReadOnly': True}
                    with container(self, session, label + '-bind', {
                            'Image': image, 'Cmd': ['/bin/sleep', '30'],
                            'HostConfig': {'NetworkMode': 'none', 'Mounts': [owned_mount]},
                    }) as (path, _):
                        checked('POST', path + '/start', 204)
                        state = json.loads(checked('GET', path + '/json', 200))
                        by_destination = {entry['Destination']: entry for entry in state['Mounts']}
                        self.assertEqual(by_destination['/owned']['Source'], str(parent))
                        self.assertIs(by_destination['/owned']['RW'], False)
                        exact, other = f'/owned/{name}', f'/owned/{alternate}'
                        result = exec_command(self, session, path, ['/usr/bin/sha256sum', exact])
                        self.assertEqual(result, (0, checksum + b'  ' + exact.encode() + b'\n', b''))
                        code, out, err = exec_command(self, session, path, ['/bin/cat', other])
                        native = session.connection.server_version['platform'] == 'Conjet Native OCI'
                        if native and host_folds_case:
                            self.assertEqual((code, out, err), (0, content, b''))
                        else:
                            self.assertEqual((code, out), (1, b''))
                            self.assertIn(b'No such file or directory', err)
                    guest_mount = {'Type': 'volume', 'Source': label, 'Target': '/data'}
                    with container(self, session, label + '-volume', {
                            'Image': image, 'Cmd': ['/bin/sleep', '30'],
                            'HostConfig': {'NetworkMode': 'none', 'Mounts': [guest_mount]},
                    }) as (path, _):
                        checked('POST', path + '/start', 204)
                        state = json.loads(checked('GET', path + '/json', 200))
                        (mount,) = state['Mounts']
                        self.assertEqual((mount['Type'], mount['Destination'], mount['RW']),
                                         ('volume', '/data', True))
                        script = ('set -eu; printf upper >/data/Example; printf lower >/data/example; '
                                  'test ! /data/Example -ef /data/example; '
                                  'cat /data/Example /data/example')
                        self.assertEqual(exec_command(self, session, path, ['/bin/sh', '-c', script]),
                                         (0, b'upperlower', b''))
                finally:
                    status, raw = session.request('DELETE', volume)
                    self.assertIn(status, (204, 404), raw)
        session.record({'bound_unicode_path_sha256': checksum.decode(), 'space_and_unicode_source': True,
                        'bind_read_only': True, 'external_ssd_case_insensitive': host_folds_case, 'volume_distinct_bytes': True})

    def test_tmpfs_options(self):
        'DC-050: Tmpfs size, UID, GID and mode apply even when image target directory is absent.'
        session = self.compatibility
        name = 'conjet-tmpfs-' + uuid.uuid4().hex[:16]
        target = '/conjet-ephemeral/cache'
        options = 'size=65536,uid=1201,gid=1301,mode=0710'
        mount = {target: options}

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        def inspect_mount(path):
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            detail = json.loads(raw)
            self.assertIs(detail['State']['Running'], True)
            self.assertEqual(detail['HostConfig']['Tmpfs'], mount)
            result = exec_command(self, session, path, ['/bin/busybox', 'stat', '-c', '%u:%g:%a', target])
            self.assertEqual(result, (0, b'1201:1301:710\n', b''))
            result = exec_command(self, session, path, [
                '/bin/sh', '-c', r'df -kP "$1" | awk "NR == 2 { print \$2, \$6 }"', 'fixture', target,
            ])
            self.assertEqual(result, (0, f'64 {target}\n'.encode(), b''))

        with alpine(self, session) as image:
            spec = {'Image': image, 'Cmd': ['/bin/sleep', '120']}
            with container(self, session, name + '-control', {
                    **spec, 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, _):
                start(path)
                self.assertEqual(exec_command(self, session, path, [
                    '/bin/sh', '-c', 'test ! -e "$1"', 'fixture', target,
                ]), (0, b'', b''))

            with container(self, session, name, {
                    **spec, 'HostConfig': {'NetworkMode': 'none', 'ReadonlyRootfs': True, 'Tmpfs': mount},
            }) as (path, _):
                start(path)
                inspect_mount(path)
                result = exec_command(self, session, path, [
                    '/bin/sh', '-c', 'dd if=/dev/zero of="$1/payload" bs=1024 count=64 2>/dev/null '
                    '&& wc -c < "$1/payload"', 'fixture', target,
                ])
                self.assertEqual(result, (0, b'65536\n', b''))
                code, _, error = exec_command(self, session, path, [
                    '/bin/sh', '-c', 'dd if=/dev/zero of="$1/payload" '
                    'bs=1024 count=1 seek=64 conv=notrunc', 'fixture', target,
                ])
                self.assertNotEqual(code, 0)
                self.assertIn(b'No space left on device', error)
                status, raw = session.request('POST', path + '/stop?t=1')
                self.assertEqual(status, 204, raw)
                start(path)
                inspect_mount(path)
                self.assertEqual(exec_command(self, session, path, [
                    '/bin/sh', '-c', 'test ! -e "$1/payload"', 'fixture', target,
                ]), (0, b'', b''))
        session.record({'tmpfs_mode': '0710', 'uid': 1201, 'gid': 1301,
                        'size_bytes': 65536, 'enospc': True, 'empty_after_restart': True})
