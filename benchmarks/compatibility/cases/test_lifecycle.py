"""Lifecycle conformance fixtures and pending contracts."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import gzip
import hashlib
import http.client
import json
import re
from threading import Barrier, Event
import time
import unittest
from urllib.parse import quote, urlencode
import uuid

import image_archives
from registry_fixture import request as registry_request, seed_owned_registry
from support import API, alpine, container, demultiplex, exec_command, pinned_image


class CompatibilityTests(unittest.TestCase):
    def test_durable_container(self):
        'DC-007: Write a checksum to a container layer; restart engine; start same container and verify bytes and metadata.'
        session = self.compatibility
        token = uuid.uuid4().hex
        name = 'conjet-durable-container-' + token
        label = {'dev.conjet.fixture': 'durable-container'}
        content = b'container-rootfs-canary\n'
        checksum = hashlib.sha256(content).hexdigest().encode()

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sleep', '120'], 'Labels': label,
                'HostConfig': {'NetworkMode': 'none'},
        }) as (path, identifier):
            start(path)
            result = exec_command(self, session, path, ['/bin/sh', '-c',
                                  "printf '%s\\n' container-rootfs-canary >/tmp/canary; sync"])
            self.assertEqual(result, (0, b'', b''))
            status, raw = session.request('POST', path + '/stop?t=1')
            self.assertEqual(status, 204, raw)
            session.restart_engine()
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            inspect = json.loads(raw)
            self.assertEqual(inspect['Id'], identifier)
            self.assertEqual(inspect['Name'], '/' + name)
            self.assertEqual(inspect['Config']['Labels'], label)
            self.assertIs(inspect['State']['Running'], False)
            start(path)
            result = exec_command(self, session, path, ['/bin/sh', '-c', 'sha256sum /tmp/canary'])
            self.assertEqual(result, (0, checksum + b'  /tmp/canary\n', b''))
        session.record({'layer_sha256': checksum.decode(), 'same_container': True, 'labels': label})

    def test_durable_tags(self):
        'DC-008: Local image aliases resolve to the same image after engine restart.'
        session = self.compatibility
        repository = 'conjet-durable-tags-' + uuid.uuid4().hex
        image_path = API + '/images/'
        alias_paths = [image_path + repository + ':' + tag for tag in ('first', 'second')]

        def inspect(path):
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            return json.loads(raw)

        with alpine(self, session) as reference:
            source = image_path + quote(reference, safe='')
            original = inspect(source)['Id']
            try:
                for tag in ('first', 'second'):
                    tagged, raw = session.request('POST', source + '/tag?' + urlencode({
                        'repo': repository, 'tag': tag,
                    }))
                    self.assertEqual(tagged, 201, raw)
                for path in alias_paths:
                    self.assertEqual(inspect(path)['Id'], original)

                session.restart_engine()
                for path in alias_paths:
                    self.assertEqual(inspect(path)['Id'], original)
                self.assertEqual(inspect(source)['Id'], original)
                with container(self, session, repository, {
                        'Image': repository + ':first', 'Cmd': ['/bin/echo', 'tag-restored'],
                        'HostConfig': {'NetworkMode': 'none'},
                }) as (path, _):
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)
                    status, raw = session.request('POST', path + '/wait?condition=not-running')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(json.loads(raw)['StatusCode'], 0)
                    status, raw = session.request('GET', path + '/logs?stdout=true&follow=false')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(raw, b'\x01\0\0\0\0\0\0\x0dtag-restored\n')

                self.assertEqual(session.request('DELETE', alias_paths[1])[0], 200)
                session.restart_engine()
                self.assertEqual(session.request('GET', alias_paths[1] + '/json')[0], 404)
                self.assertEqual(inspect(alias_paths[0])['Id'], original)
                self.assertEqual(inspect(source)['Id'], original)
            finally:
                for path in alias_paths:
                    status, raw = session.request('DELETE', path)
                    self.assertIn(status, (200, 404), raw)
        session.record({'both_aliases_restored': True, 'alias_executed': True,
                        'deleted_alias_stayed_absent': True, 'original_image_retained': True})

    def test_restart_policy(self):
        'DC-009: Verify no, always, unless-stopped and on-failure across exit, explicit stop and engine restart.'
        session = self.compatibility
        name = 'conjet-restart-' + uuid.uuid4().hex
        volume = API + '/volumes/' + name
        cases = (
            ('no', 'no', 0, 1),
            ('always', 'always', 0, 1),
            ('unless-stopped', 'unless-stopped', 0, 1),
            ('unless-running', 'unless-stopped', 0, 1),
            ('on-failure', 'on-failure', 1, 2),
        )
        command = (
            'file=/data/"$1"; attempts=0; '
            'if [ -f "$file" ]; then attempts=$(cat "$file"); fi; '
            'attempts=$((attempts+1)); printf "%s\\n" "$attempts" >"$file"; '
            'if [ "$attempts" -le "$2" ]; then exit 37; fi; exec sleep 120'
        )

        def inspect(path):
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            return json.loads(raw)

        def wait(path, target, restarts=None):
            deadline = time.monotonic() + 8
            while True:
                current = inspect(path)
                state = current['State']
                if (state['Status'] == target
                        and (restarts is None or current['RestartCount'] == restarts)):
                    return current
                if time.monotonic() >= deadline:
                    self.fail(f'{path} did not reach {target}: {state!r}, restarts={current["RestartCount"]!r}')
                time.sleep(0.04)

        def attempts(path, key, count):
            result = exec_command(self, session, path, ['/bin/cat', '/data/' + key])
            self.assertEqual(result, (0, f'{count}\n'.encode(), b''))

        with alpine(self, session) as image:
            try:
                status, raw = session.request('POST', API + '/volumes/create', {'Name': name})
                self.assertEqual(status, 201, raw)
                with ExitStack() as workloads:
                    paths = {}
                    for key, policy, retries, failures in cases:
                        path, identifier = workloads.enter_context(container(self, session, name + '-' + key, {
                            'Image': image, 'Cmd': ['/bin/sh', '-c', command, 'fixture', key, str(failures)],
                            'HostConfig': {
                                'NetworkMode': 'none',
                                'Mounts': [{'Type': 'volume', 'Source': name, 'Target': '/data'}],
                                'RestartPolicy': {'Name': policy, 'MaximumRetryCount': retries},
                            },
                        }))
                        paths[key] = (path, identifier)
                        status, raw = session.request('POST', path + '/start')
                        self.assertEqual(status, 204, raw)

                    for key, expected_retries in (('no', 0), ('on-failure', 1)):
                        model = wait(paths[key][0], 'exited', expected_retries)
                        self.assertEqual(model['State']['ExitCode'], 37)
                    for key in ('always', 'unless-stopped', 'unless-running'):
                        path = paths[key][0]
                        wait(path, 'running', 1)
                        attempts(path, key, 2)
                    for key in ('always', 'unless-stopped'):
                        status, raw = session.request('POST', paths[key][0] + '/stop?t=1')
                        self.assertEqual(status, 204, raw)
                    time.sleep(0.35)
                    for key in ('always', 'unless-stopped'):
                        wait(paths[key][0], 'exited', 1)

                    session.restart_engine()
                    for key in ('always', 'unless-running'):
                        path, identifier = paths[key]
                        self.assertEqual(wait(path, 'running')['Id'], identifier)
                        attempts(path, key, 3)
                    for key in ('no', 'unless-stopped', 'on-failure'):
                        path, identifier = paths[key]
                        self.assertEqual(wait(path, 'exited')['Id'], identifier)
            finally:
                status, raw = session.request('DELETE', volume)
                self.assertIn(status, (204, 404), raw)
        session.record({'no': 'stayed-exited', 'on_failure': 'one-retry-stayed-exited',
                        'always': 'resumed-after-restart', 'unless_stopped': 'stayed-stopped',
                        'unless_running': 'resumed-after-restart'})

    def test_signal_init(self):
        'DC-010: PID 1 receives configured stop signal; init reaps zombies; timeout escalates and reports exit correctly.'
        session = self.compatibility
        prefix = 'conjet-stop-signal-' + uuid.uuid4().hex[:12]

        def start(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)

        def stdout(path):
            status, raw = session.request('GET', path + '/logs?stdout=true&stderr=true')
            self.assertEqual(status, 200, raw)
            out, errors = demultiplex(self, raw)
            self.assertEqual(errors, b'')
            return out

        def ready(path):
            deadline = time.monotonic() + 4
            while time.monotonic() < deadline:
                data = stdout(path)
                match = re.search(rb'^ready:(\d+)$', data, re.MULTILINE)
                if match:
                    return int(match[1])
                time.sleep(0.04)
            self.fail('workload did not report readiness')

        def stop(path, expected):
            started = time.monotonic()
            status, raw = session.request('POST', path + '/stop?t=1')
            self.assertEqual(status, 204, raw)
            elapsed = time.monotonic() - started
            status, raw = session.request('POST', path + '/wait?condition=not-running')
            self.assertEqual(status, 200, raw)
            self.assertEqual(json.loads(raw)['StatusCode'], expected)
            return elapsed

        with alpine(self, session) as image:
            def spec(command, **host):
                return {'Image': image, 'Cmd': ['/bin/sh', '-c', command],
                        'HostConfig': {'NetworkMode': 'none', **host}}

            signal = spec("trap 'printf \"received-usr1\\n\"; exit 42' USR1; "
                          'printf "ready:%s\n" "$$"; while :; do sleep 0.04; done')
            signal['StopSignal'] = 'SIGUSR1'
            with container(self, session, prefix + '-signal', signal) as (path, _):
                start(path)
                self.assertEqual(ready(path), 1)
                stop(path, 42)
                self.assertEqual(stdout(path), b'ready:1\nreceived-usr1\n')

            init = spec(
                r"""sh -c '(while test ! -e /tmp/reap-now; do sleep 0.04; done) & echo "$!" >/tmp/orphan-id'
printf 'ready:%s\n' "$$"
while :; do sleep 0.04; done""",
                Init=True,
            )
            with container(self, session, prefix + '-init', init) as (path, _):
                start(path)
                self.assertGreater(ready(path), 1)
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                self.assertIs(json.loads(raw)['HostConfig']['Init'], True)
                observe = ('read pid </tmp/orphan-id; awk \'$1 == "PPid:" { print $2 }\' '
                           '"/proc/$pid/status"')
                self.assertEqual(exec_command(self, session, path, ['/bin/sh', '-c', observe]),
                                 (0, b'1\n', b''))
                self.assertEqual(exec_command(self, session, path, ['/bin/touch', '/tmp/reap-now']),
                                 (0, b'', b''))
                deadline = time.monotonic() + 4
                while time.monotonic() < deadline:
                    code, out, errors = exec_command(self, session, path, [
                        '/bin/sh', '-c', 'read pid </tmp/orphan-id; test ! -e "/proc/$pid/status"',
                    ])
                    self.assertEqual((out, errors), (b'', b''))
                    if code == 0:
                        break
                    self.assertEqual(code, 1)
                else:
                    self.fail('PID 1 did not reap the adopted orphan')

            ignored = spec("trap '' TERM; printf 'ready:%s\n' \"$$\"; "
                           'while :; do sleep 0.04; done')
            with container(self, session, prefix + '-escalation', ignored) as (path, _):
                start(path)
                self.assertEqual(ready(path), 1)
                elapsed = stop(path, 137)
                self.assertGreaterEqual(elapsed, 0.75)
                self.assertLess(elapsed, 5)
        session.record({'custom_stop_signal': 'SIGUSR1', 'signal_workload_pid': 1,
                        'custom_signal_exit': 42, 'init_reaped_adopted_child': True,
                        'stop_timeout_escalated': True, 'sigkill_exit': 137})

    def test_pause_update(self):
        'DC-011: Pause freezes progress; unpause resumes; resource update preserves unrelated configuration.'
        session = self.compatibility
        name = 'conjet-pause-' + uuid.uuid4().hex
        memory = 32 * 1024 * 1024
        updated = 48 * 1024 * 1024
        run = 'i=0; while [ "$i" -lt 1200 ]; do i=$((i+1)); printf "tick:%s\\n" "$i"; sleep 0.06; done'
        labels = {'dev.conjet.fixture': 'pause-update'}
        env = ['CONJET_FIXTURE_MARKER=unchanged']

        def latest(path):
            status, data = session.request('GET', path + '/logs?stdout=true&stderr=false&follow=false')
            self.assertEqual(status, 200, data)
            chunks = []
            while data:
                self.assertEqual(data[:4], b'\x01\0\0\0')
                size = int.from_bytes(data[4:8], 'big')
                self.assertIn(size, range(1, len(data) - 7))
                chunks.append(data[8:8 + size])
                data = data[8 + size:]
            values = [int(line.split(b':', 1)[1]) for line in b''.join(chunks).splitlines()
                      if line.startswith(b'tick:') and line[5:].isdigit()]
            return max(values, default=0)

        def progress(path, baseline):
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                result = latest(path)
                if result > baseline:
                    return result
                time.sleep(0.05)
            self.fail('container output stopped progressing')

        def model(path):
            status, data = session.request('GET', path + '/json')
            self.assertEqual(status, 200, data)
            return json.loads(data)

        def active_memory(path):
            status, data = session.request('GET', path + '/stats?stream=false&one-shot=true')
            self.assertEqual(status, 200, data)
            return json.loads(data)['memory_stats']['limit']

        with alpine(self, session) as image, container(self, session, name, {
                'Image': image, 'Cmd': ['/bin/sh', '-c', run], 'Env': env, 'Labels': labels,
                'HostConfig': {'NetworkMode': 'none', 'Memory': memory, 'PidsLimit': 16},
        }) as (path, identifier):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            progress(path, 0)
            self.assertEqual(active_memory(path), memory)
            status, raw = session.request('POST', path + '/pause')
            self.assertEqual(status, 204, raw)
            self.assertIs(model(path)['State']['Paused'], True)
            time.sleep(0.4)
            frozen = latest(path)
            time.sleep(0.4)
            self.assertEqual(latest(path), frozen)
            status, raw = session.request('POST', path + '/unpause')
            self.assertEqual(status, 204, raw)
            self.assertIs(model(path)['State']['Paused'], False)
            progress(path, frozen)
            status, raw = session.request('POST', path + '/update', {'Memory': updated})
            self.assertEqual(status, 200, raw)
            current = model(path)
            self.assertEqual(current['Id'], identifier)
            self.assertIs(current['State']['Running'], True)
            self.assertEqual(current['HostConfig']['Memory'], updated)
            self.assertEqual(current['HostConfig']['PidsLimit'], 16)
            self.assertIn(env[0], current['Config']['Env'])
            self.assertEqual(current['Config']['Labels'], labels)
            self.assertEqual(active_memory(path), updated)

        session.record({'frozen_and_resumed': True,
                        'memory_before': memory, 'memory_after': updated,
                        'limits_labels_and_environment_retained': True})

    def test_name_races(self):
        'DC-012: Concurrent create with one name admits one owner; failed start releases only its owned resources.'
        session = self.compatibility
        api = '/v1.44'
        token = uuid.uuid4().hex
        reference = ('docker.io/library/alpine@sha256:'
                     'e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e')
        repository, digest = reference.split('@')
        config_digest = 'sha256:062964a69725bb96611dae2ac911a5a1ab3f8d32fe6f096f267d77f09e55a99c'
        image_path = api + '/images/' + quote(reference, safe='')
        name = 'conjet-race-' + token
        failed = name + '-failed'
        names = [name, failed]
        containers = api + '/containers/'
        image_present, _ = session.request('GET', image_path + '/json')
        self.assertIn(image_present, (200, 404))
        gate = Barrier(2)

        def create(client, name, executable):
            return client.request('POST', containers + 'create?' + urlencode({'name': name}), {
                'Image': reference, 'Cmd': [executable], 'HostConfig': {'NetworkMode': 'none'},
            })

        def compete():
            peer = type(session)(session.connection.peer())
            gate.wait(timeout=5)
            return create(peer, name, '/bin/true')

        try:
            if image_present == 404:
                query = urlencode({'fromImage': repository, 'tag': digest, 'platform': 'linux/arm64'})
                pull = type(session)(session.connection.peer(timeout=25))
                self.assertEqual(pull.request('POST', api + '/images/create?' + query)[0], 200)
            status, data = session.request('GET', image_path + '/json')
            self.assertEqual(status, 200)
            inspected = json.loads(data)
            self.assertIn(inspected['Id'], (config_digest, digest))
            self.assertEqual(inspected['Architecture'], 'arm64')
            self.assertTrue(any(item.rsplit('@', 1)[-1] == digest
                                for item in inspected['RepoDigests']))

            with ThreadPoolExecutor(max_workers=2) as pool:
                racers = [pool.submit(compete) for _ in range(2)]
                results = [race.result(timeout=10) for race in racers]
            self.assertEqual(sorted(status for status, _ in results), [201, 409])
            winner = next(json.loads(data)['Id'] for status, data in results if status == 201)

            self.assertEqual(create(session, failed, '/conjet-nonexistent-fixture')[0], 201)
            status, _ = session.request('POST', containers + failed + '/start')
            if status == 204:
                waited, data = session.request('POST', containers + failed + '/wait?condition=not-running')
                self.assertEqual(waited, 200)
                self.assertNotEqual(json.loads(data)['StatusCode'], 0)
            else:
                self.assertGreaterEqual(status, 400)
            self.assertEqual(session.request('DELETE', containers + failed + '?force=true')[0], 204)
            self.assertEqual(session.request('GET', containers + failed + '/json')[0], 404)

            status, data = session.request('GET', containers + name + '/json')
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(data)['Id'], winner)
            self.assertEqual(session.request('POST', containers + name + '/start')[0], 204)
            status, data = session.request('POST', containers + name + '/wait?condition=not-running')
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(data)['StatusCode'], 0)
            session.record({'create_statuses': [201, 409], 'failed_start_removed': True,
                            'retained_winner_exit': 0})
        finally:
            removed = [session.request('DELETE', containers + item + '?force=true')[0] for item in names]
            if image_present == 404:
                removed.append(session.request('DELETE', image_path)[0])
            self.assertTrue(all(status in (200, 204, 404) for status in removed), removed)

    def test_lost_guest_reply(self):
        'DC-013: Suppress one owned guest exec reply and verify its deadline, independent info and cancellation, then recovery.'
        session = self.compatibility
        label = 'conjet-missing-exec-reply-' + uuid.uuid4().hex[:12]
        command = ['/bin/echo', 'conjet-owned-daemon-reply']
        sent = Event()

        def checked(method, path, expected, body=None):
            code, data = session.request(method, path, body)
            self.assertEqual(code, expected, data)
            return json.loads(data) if data else None

        def request_without_reply(path):
            peer = session.connection.peer(timeout=3)
            started = time.monotonic()
            try:
                peer.request('POST', path, headers={'Content-Type': 'application/json'},
                             body=b'{"Detach":false,"Tty":false}')
                sent.set()
                with peer.getresponse() as reply:
                    data = reply.read(1025)
                    if reply.status in (408, 504) and re.search(rb'deadline|timed? ?out', data, re.I):
                        return time.monotonic() - started
                    if reply.status == 200 and data.startswith(b'\x03\0\0\0'):
                        frame_length = int.from_bytes(data[4:8], 'big')
                        if len(data) == 8 + frame_length and re.search(rb'deadline|timed? ?out', data[8:], re.I):
                            return time.monotonic() - started
                    raise AssertionError('suspended guest request completed without a timeout')
            except TimeoutError:
                return time.monotonic() - started
            finally:
                peer.close()

        with alpine(self, session) as image, ExitStack() as resources:
            specification = {'Image': image, 'Cmd': ['/bin/sleep', '45'],
                             'HostConfig': {'NetworkMode': 'none'}}
            slow, _ = resources.enter_context(container(self, session, label + '-slow', specification))
            cancel, _ = resources.enter_context(container(self, session, label + '-cancel', specification))
            for path in (slow, cancel):
                checked('POST', path + '/start', 204)
            owned = checked('GET', slow + '/json', 200)
            entry = checked('POST', slow + '/exec', 201, {
                'Cmd': command, 'AttachStdout': True, 'AttachStderr': True, 'Tty': False,
            })
            with session.suppress_guest_exec_reply(owned['Id'], owned['State'].get('Pid'), command):
                with ThreadPoolExecutor(max_workers=1) as workers:
                    pending = workers.submit(request_without_reply, API + '/exec/' + entry['Id'] + '/start')
                    self.assertTrue(sent.wait(1), 'owned blocked request was never sent')
                    before = time.monotonic()
                    info = checked('GET', API + '/info', 200)
                    for key in ('Containers', 'ContainersRunning', 'ContainersPaused', 'ContainersStopped'):
                        self.assertIs(type(info[key]), int)
                    self.assertEqual(info['Containers'], info['ContainersRunning'] +
                                     info['ContainersPaused'] + info['ContainersStopped'])
                    self.assertGreaterEqual(info['ContainersRunning'], 2)
                    checked('POST', cancel + '/kill?signal=KILL', 204)
                    self.assertEqual(checked('POST', cancel + '/wait?condition=not-running', 200)['StatusCode'], 137)
                    state = checked('GET', cancel + '/json', 200)['State']
                    self.assertFalse(state['Running'])
                    self.assertEqual(state['ExitCode'], 137)
                    after = checked('GET', API + '/info', 200)
                    self.assertEqual(after['Containers'], info['Containers'])
                    self.assertEqual(after['ContainersRunning'], info['ContainersRunning'] - 1)
                    self.assertEqual(after['ContainersStopped'], info['ContainersStopped'] + 1)
                    self.assertLess(time.monotonic() - before, 2)
                    self.assertFalse(pending.done(), 'fault window ended before the independent operations')
                    self.assertTrue(2 <= pending.result(timeout=4) < 4.5)
            self.assertEqual(exec_command(self, session, slow, command),
                             (0, b'conjet-owned-daemon-reply\n', b''))
        session.record({'missing_reply_observed_before_deadline': True, 'independent_info_responsive': True,
                        'independent_stop_and_exit_observed': True, 'target_exec_recovers': True})

    def test_disk_full_recovery(self):
        'DC-014: Fill isolated disk during write and pull; reclaim owned data; restart and verify recovery and original checksums.'
        session = self.compatibility
        label = 'conjet-disk-recovery-' + uuid.uuid4().hex[:12]
        repo, tag = 'fixture/disk-recovery', 'target'
        registry_pin = 'sha256:fa647fc1e5d5df7d8d923fb6332aab8e78783f8fca1a1394efb4011f68f5a793'
        volumes = {'data': label + '-data', 'registry': label + '-registry'}
        durable = b'owned persistent disk bytes\n'
        hash_line = hashlib.sha256(durable).hexdigest().encode() + b'\n'
        failure = b'no space left on device'

        def checked(method, path, expected, body=None):
            status, data = session.request(method, path, body)
            self.assertIn(status, (expected,) if type(expected) is int else expected, data[:1024])
            return data

        def mount(volume, path):
            return {'Type': 'volume', 'Source': volumes[volume], 'Target': path}

        def inspect(path):
            return json.loads(checked('GET', path + '/json', 200))

        def port(path):
            (binding,) = inspect(path)['NetworkSettings']['Ports']['5000/tcp']
            self.assertEqual(binding['HostIp'], '127.0.0.1')
            return int(binding['HostPort'])

        def execute(path, line):
            return exec_command(self, session, path, ['/bin/sh', '-ec', line])

        def pull(host_port, manifest):
            source = f'127.0.0.1:{host_port}/{repo}'
            route = API + '/images/create?' + urlencode({'fromImage': source, 'tag': manifest,
                                                        'platform': 'linux/arm64'})
            witness = type(session)(session.connection.peer(timeout=session.remaining_timeout(12)))
            return source + '@' + manifest, witness.request('POST', route)

        def verify_registry(host_port, manifest):
            deadline = time.monotonic() + session.remaining_timeout(12)
            while True:
                try:
                    status, headers, raw = registry_request(
                        session, host_port, 'GET', f'/v2/{repo}/manifests/{manifest}',
                        accept='application/vnd.docker.distribution.manifest.v2+json',
                    )
                    if status == 200:
                        self.assertEqual(headers.get('Docker-Content-Digest'), manifest)
                        self.assertEqual('sha256:' + hashlib.sha256(raw).hexdigest(), manifest)
                        return
                except (OSError, http.client.HTTPException):
                    pass
                remaining = deadline - time.monotonic()
                self.assertGreater(remaining, 0, 'owned registry did not restore its manifest')
                time.sleep(min(0.025, remaining))

        # Both launchers must provision this real, owned filesystem and return
        # an endpoint for the same engine artifact. No host filesystem is filled.
        with session.bounded_disk_fixture(mebibytes=320):
            with alpine(self, session) as base, pinned_image(self, session, 'registry', registry_pin) as registry:
                try:
                    for owned in volumes.values():
                        checked('POST', API + '/volumes/create', 201, {'Name': owned})
                    (_, original, layers), = image_archives.records(self, image_archives.saved(self, session, base))
                    fixture_image = image_archives.variant(original, 'disk-pull-recovered')
                    compressed = [layer if layer.startswith(b'\x1f\x8b') else
                                  gzip.compress(layer, compresslevel=1, mtime=0) for layer in layers]
                    with container(self, session, label + '-registry', {
                            'Image': registry, 'ExposedPorts': {'5000/tcp': {}},
                            'HostConfig': {'NetworkMode': 'bridge',
                                'Mounts': [mount('registry', '/var/lib/registry')],
                                'PortBindings': {'5000/tcp': [{'HostIp': '127.0.0.1', 'HostPort': ''}]}},
                    }) as (registry_path, registry_id):
                        checked('POST', registry_path + '/start', 204)
                        first_port = port(registry_path)
                        manifest = seed_owned_registry(self, session, first_port, repo, tag,
                                                       fixture_image, compressed)
                        initializer = (
                            'umask 077; printf "%s\\n" "owned persistent disk bytes" >/owned/proof; '
                            # Commit the proof before delayed allocation competes with the filler.
                            '/bin/busybox sync /owned/proof; '
                            'if /bin/busybox dd if=/dev/zero of=/owned/fill bs=1048576 count=352; '
                            'then exit 72; fi; printf "%s\\n" full-disk-writer'
                        )
                        settings = {'Image': base, 'HostConfig': {'NetworkMode': 'none',
                                     'Mounts': [mount('data', '/owned')]}}
                        read = '/bin/busybox sha256sum /owned/proof | /bin/busybox cut -d " " -f1'
                        with container(self, session, label + '-filler', {
                                **settings, 'Cmd': ['/bin/sleep', '180'],
                        }) as (writer, _):
                            checked('POST', writer + '/start', 204)
                            failed_pull = None
                            try:
                                # The full filesystem may also back the engine's logs.
                                code, stdout, stderr = execute(writer, initializer)
                                self.assertEqual((code, stdout), (0, b'full-disk-writer\n'))
                                self.assertIn(failure, stderr.lower())
                                self.assertEqual(execute(writer, read), (0, hash_line, b''))
                                attempt, (status, data) = pull(first_port, manifest)
                                failed_pull = attempt
                                if status == 200:
                                    messages = [json.loads(row) for row in data.splitlines()]
                                    self.assertTrue(any(item.get('error') for item in messages), data[:1024])
                                else:
                                    self.assertIn(status, (500, 507), data[:1024])
                                self.assertIn(failure, data.lower())
                                absent, raw = session.request('GET', image_archives.image_path(attempt) + '/json')
                                self.assertEqual(absent, 404, raw[:1024])
                                failed_pull = None
                            finally:
                                self.assertEqual(execute(writer, 'rm -f /owned/fill; /bin/busybox sync'), (0, b'', b''))
                                if failed_pull is not None:
                                    checked('DELETE', image_archives.image_path(failed_pull), (200, 404))
                            self.assertEqual(execute(writer, read), (0, hash_line, b''))
                        checked('POST', registry_path + '/stop?t=1', 204)
                        session.restart_engine()
                        self.assertEqual(inspect(registry_path)['Id'], registry_id)
                        with container(self, session, label + '-recovered', {
                                **settings, 'Cmd': ['/bin/sleep', '60'],
                        }) as (recovered, _):
                            checked('POST', recovered + '/start', 204)
                            self.assertEqual(execute(recovered, read), (0, hash_line, b''))
                        checked('POST', registry_path + '/start', 204)
                        recovered_port = port(registry_path)
                        verify_registry(recovered_port, manifest)
                        target = f'127.0.0.1:{recovered_port}/{repo}@{manifest}'
                        try:
                            recovered_ref, (status, raw) = pull(recovered_port, manifest)
                            self.assertEqual(recovered_ref, target)
                            self.assertEqual(status, 200, raw[:1024])
                            self.assertFalse(any('error' in json.loads(line) for line in raw.splitlines()), raw[:1024])
                            selected = image_archives.inspect(self, session, target)
                            self.assertIn(target, selected['RepoDigests'])
                            image_archives.runnable(self, session, label + '-image', target, 'disk-pull-recovered')
                        finally:
                            checked('DELETE', image_archives.image_path(target), (200, 404))
                finally:
                    for name in volumes.values():
                        checked('DELETE', API + '/volumes/' + name, (204, 404))
        session.record({'write_enospc': True, 'pull_enospc': True, 'volume_restarted_and_retained': True,
                        'registry_manifest_retained': True, 'image_by_digest_after_reclaim': True,
                        'volume_sha256': hash_line.decode().strip()})
